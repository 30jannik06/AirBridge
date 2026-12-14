// File transfer phone -> PC: a tiny HTTP server that only runs while the user switched it on in the "Dateien" tab.
// The phone opens `http://<pc>:<port>/<token>` (QR code) and sends every file as a raw `PUT` body, so there is no
// multipart parser. The body is streamed to a `.part` file and renamed when it arrived completely.
// The connection is plain HTTP (not encrypted): the token keeps strangers out, but not someone who reads the traffic.
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

pub const PORT: u16 = 7200;
/// The server switches itself off after this time without a request.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
pub const MAX_FILE: u64 = 8 << 30; // 8 GiB
const FREE_SPACE_MARGIN: u64 = 512 << 20; // never fill the disk completely
const MAX_HEADER: usize = 16 * 1024;
const MAX_CONNECTIONS: usize = 8;
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const CHUNK: usize = 256 * 1024;
const PART_PREFIX: &str = ".airbridge-";

/// "May the device at this address send files?" (address, name of the first file, its size). May block.
/// `None` means nobody answered: that is not remembered, the next file asks again.
pub type Approve = Box<dyn Fn(IpAddr, &str, u64) -> Option<bool> + Send + Sync>;

pub struct Config {
    pub bind: SocketAddr,
    pub dir: PathBuf,
    pub idle: Duration,
    pub max_file: u64,
    pub approve: Approve,
    /// Called when an upload starts or ends (to repaint the interface), never per chunk.
    pub changed: Box<dyn Fn() + Send + Sync>,
}

#[derive(Clone)]
pub struct Progress {
    pub name: String,
    pub done: u64,
    pub total: u64,
}

struct Current {
    name: String,
    total: u64,
}

struct Inner {
    config: Config,
    token: String,
    stop: AtomicBool,
    stopped: AtomicBool,
    connections: AtomicUsize,
    started: Instant,
    last_activity_ms: AtomicU64,
    done_bytes: AtomicU64,
    current: Mutex<Option<Current>>,
    received: Mutex<Vec<(String, u64)>>,
    /// Decision per address for this session only; the lock also makes sure we never ask twice at the same time.
    approved: Mutex<HashMap<IpAddr, bool>>,
    finish: Mutex<()>, // choosing a free file name and renaming must not overlap
}

pub struct Server {
    inner: Arc<Inner>,
    addr: SocketAddr,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Inner {
    fn touch(&self) {
        self.last_activity_ms
            .store(self.started.elapsed().as_millis() as u64, Ordering::Relaxed);
    }

    fn idle_for(&self) -> Duration {
        let last = Duration::from_millis(self.last_activity_ms.load(Ordering::Relaxed));
        self.started.elapsed().saturating_sub(last)
    }
}

impl Server {
    pub fn start(config: Config) -> Result<Self> {
        fs::create_dir_all(&config.dir)
            .with_context(|| format!("Ordner {} nicht anlegbar", config.dir.display()))?;
        remove_leftovers(&config.dir);
        let listener = TcpListener::bind(config.bind)
            .with_context(|| format!("Port {} ist nicht verfügbar", config.bind.port()))?;
        // Non-blocking accept, so the loop can notice "stop" and the idle timeout.
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;

        let mut random = [0u8; 12];
        getrandom::fill(&mut random).map_err(|e| anyhow::anyhow!("no random numbers: {e}"))?;
        let token = random.iter().map(|b| format!("{b:02x}")).collect();

        let inner = Arc::new(Inner {
            config,
            token,
            stop: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            connections: AtomicUsize::new(0),
            started: Instant::now(),
            last_activity_ms: AtomicU64::new(0),
            done_bytes: AtomicU64::new(0),
            current: Mutex::new(None),
            received: Mutex::new(Vec::new()),
            approved: Mutex::new(HashMap::new()),
            finish: Mutex::new(()),
        });
        let accept = Arc::clone(&inner);
        thread::spawn(move || accept_loop(listener, accept));
        Ok(Self { inner, addr })
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    pub fn token(&self) -> &str {
        &self.inner.token
    }

    pub fn dir(&self) -> &Path {
        &self.inner.config.dir
    }

    /// `false` after the idle timeout; the owner then drops the server.
    pub fn is_running(&self) -> bool {
        !self.inner.stopped.load(Ordering::Relaxed)
    }

    pub fn progress(&self) -> Option<Progress> {
        lock(&self.inner.current).as_ref().map(|c| Progress {
            name: c.name.clone(),
            done: self.inner.done_bytes.load(Ordering::Relaxed),
            total: c.total,
        })
    }

    /// Files received since the server was switched on (name, size).
    pub fn received(&self) -> Vec<(String, u64)> {
        lock(&self.inner.received).clone()
    }
}

impl Drop for Server {
    // Stops accepting; running uploads notice the flag and delete their partial file.
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::Relaxed);
        // Wait until the port is free again, so switching on again right away works.
        for _ in 0..100 {
            if self.inner.stopped.load(Ordering::Relaxed) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

fn accept_loop(listener: TcpListener, inner: Arc<Inner>) {
    while !inner.stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, peer)) => {
                if inner.connections.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                    inner.connections.fetch_sub(1, Ordering::SeqCst);
                    continue; // dropping the stream closes it
                }
                let inner = Arc::clone(&inner);
                thread::spawn(move || {
                    if let Err(e) = serve(&inner, stream, peer.ip()) {
                        log!("[Dateien] {}: {e:#}", peer.ip());
                    }
                    inner.connections.fetch_sub(1, Ordering::SeqCst);
                });
            }
            Err(_) => {
                // Only requests with the right token count as activity; open connections alone do not.
                if inner.idle_for() >= inner.config.idle {
                    log!("[Dateien] Empfang nach Inaktivität ausgeschaltet");
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
    drop(listener);
    inner.stopped.store(true, Ordering::Relaxed);
    (inner.config.changed)();
}

struct Request {
    method: String,
    path: String,
    length: Option<u64>,
    chunked: bool,
    expect_continue: bool,
    /// Bytes of the body that arrived together with the header.
    body_start: Vec<u8>,
}

fn read_request(stream: &mut TcpStream) -> Result<Request> {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    let end = loop {
        if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        anyhow::ensure!(data.len() < MAX_HEADER, "request header too large");
        let n = stream.read(&mut buf)?;
        anyhow::ensure!(n > 0, "connection closed before the request was complete");
        data.extend_from_slice(&buf[..n]);
    };
    let head = std::str::from_utf8(&data[..end]).context("request header is not text")?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let method = first.next().unwrap_or_default().to_string();
    let path = first.next().unwrap_or_default().to_string();
    let mut request = Request {
        method,
        path,
        length: None,
        chunked: false,
        expect_continue: false,
        body_start: data[end + 4..].to_vec(),
    };
    for line in lines {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if key.eq_ignore_ascii_case("content-length") {
            request.length = Some(value.parse().context("bad Content-Length")?);
        } else if key.eq_ignore_ascii_case("transfer-encoding") {
            request.chunked = true;
        } else if key.eq_ignore_ascii_case("expect") {
            request.expect_continue = value.eq_ignore_ascii_case("100-continue");
        }
    }
    Ok(request)
}

fn respond(stream: &mut TcpStream, status: &str, content_type: &str, body: &str) -> Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\
         Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()?;
    Ok(())
}

/// Answers with an error while the client may still be sending: read and throw away a little, otherwise the
/// browser only sees "connection reset" instead of our message.
fn reject(stream: &mut TcpStream, status: &str, text: &str) -> Result<()> {
    respond(stream, status, "text/plain; charset=utf-8", text)?;
    let _ = stream.shutdown(Shutdown::Write);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut buf = [0u8; 16 * 1024];
    while Instant::now() < deadline && matches!(stream.read(&mut buf), Ok(n) if n > 0) {}
    Ok(())
}

/// Compares without stopping at the first difference, so the time does not reveal how much was right.
fn same_token(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

fn serve(inner: &Inner, mut stream: TcpStream, peer: IpAddr) -> Result<()> {
    // Accepted sockets inherit "non-blocking" on Windows.
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(READ_TIMEOUT))?;
    stream.set_write_timeout(Some(READ_TIMEOUT))?;
    let request = read_request(&mut stream)?;

    match request.method.as_str() {
        "GET" => {
            let token = request.path.strip_prefix('/').unwrap_or_default();
            if !same_token(token, &inner.token) {
                return reject(&mut stream, "404 Not Found", "Nicht gefunden");
            }
            inner.touch();
            let page = PAGE.replace("{TOKEN}", &inner.token);
            respond(&mut stream, "200 OK", "text/html; charset=utf-8", &page)
        }
        "PUT" => {
            let target = request
                .path
                .strip_prefix("/up/")
                .and_then(|p| p.split_once('/'));
            let Some((token, raw_name)) = target else {
                return reject(&mut stream, "404 Not Found", "Nicht gefunden");
            };
            if !same_token(token, &inner.token) {
                return reject(
                    &mut stream,
                    "403 Forbidden",
                    "Link ungültig, bitte QR-Code neu scannen",
                );
            }
            inner.touch();
            let name = safe_name(raw_name);
            let Some(size) = request.length.filter(|_| !request.chunked) else {
                return reject(&mut stream, "411 Length Required", "Dateigröße fehlt");
            };
            if size > inner.config.max_file {
                return reject(&mut stream, "413 Content Too Large", "Datei ist zu groß");
            }
            if free_space(&inner.config.dir).is_some_and(|free| free < size + FREE_SPACE_MARGIN) {
                return reject(
                    &mut stream,
                    "507 Insufficient Storage",
                    "Nicht genug Speicherplatz am PC",
                );
            }
            let answer = {
                let mut approved = lock(&inner.approved);
                match approved.get(&peer) {
                    Some(&earlier) => Some(earlier),
                    None => {
                        let answer = (inner.config.approve)(peer, &name, size);
                        if let Some(clicked) = answer {
                            approved.insert(peer, clicked);
                        }
                        answer
                    }
                }
            };
            inner.touch();
            if inner.stop.load(Ordering::Relaxed) {
                return reject(&mut stream, "403 Forbidden", "Empfang wurde ausgeschaltet");
            }
            match answer {
                Some(true) => {}
                Some(false) => return reject(&mut stream, "403 Forbidden", "Am PC abgelehnt"),
                None => {
                    return reject(
                        &mut stream,
                        "403 Forbidden",
                        "Am PC nicht bestätigt, bitte noch einmal senden",
                    );
                }
            }
            if request.expect_continue {
                stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
            }
            match receive(inner, &mut stream, &name, size, &request.body_start) {
                Ok(saved) => respond(&mut stream, "200 OK", "text/plain; charset=utf-8", &saved),
                Err(e) => {
                    let _ = reject(
                        &mut stream,
                        "500 Internal Server Error",
                        "Übertragung abgebrochen",
                    );
                    Err(e)
                }
            }
        }
        _ => reject(&mut stream, "405 Method Not Allowed", "Nicht erlaubt"),
    }
}

/// Streams the body into a partial file and renames it at the end. Returns the final file name.
fn receive(
    inner: &Inner,
    stream: &mut TcpStream,
    name: &str,
    size: u64,
    start: &[u8],
) -> Result<String> {
    let mut random = [0u8; 8];
    getrandom::fill(&mut random).map_err(|e| anyhow::anyhow!("no random numbers: {e}"))?;
    let part = inner.config.dir.join(format!(
        "{PART_PREFIX}{:016x}.part",
        u64::from_le_bytes(random)
    ));

    *lock(&inner.current) = Some(Current {
        name: name.to_string(),
        total: size,
    });
    inner.done_bytes.store(0, Ordering::Relaxed);
    (inner.config.changed)();

    let started = Instant::now();
    let result = write_body(inner, stream, &part, size, start).and_then(|()| {
        let _guard = lock(&inner.finish);
        let (path, final_name) = free_name(&inner.config.dir, name);
        fs::rename(&part, &path).context("cannot rename the finished file")?;
        mark_from_network(&path);
        Ok(final_name)
    });

    *lock(&inner.current) = None;
    match &result {
        Ok(final_name) => {
            lock(&inner.received).push((final_name.clone(), size));
            let seconds = started.elapsed().as_secs_f64().max(0.001);
            log!(
                "[Dateien] {final_name} empfangen: {} in {seconds:.1} s ({:.1} MB/s)",
                human_size(size),
                size as f64 / 1_048_576.0 / seconds
            );
        }
        Err(_) => {
            let _ = fs::remove_file(&part);
            log!("[Dateien] Übertragung von {name} abgebrochen");
        }
    }
    (inner.config.changed)();
    result
}

fn write_body(
    inner: &Inner,
    stream: &mut TcpStream,
    part: &Path,
    size: u64,
    start: &[u8],
) -> Result<()> {
    let mut file: File = OpenOptions::new().write(true).create_new(true).open(part)?;
    let start = &start[..start.len().min(size as usize)];
    file.write_all(start)?;
    let mut done = start.len() as u64;
    let mut buf = vec![0u8; CHUNK];
    while done < size {
        anyhow::ensure!(
            !inner.stop.load(Ordering::Relaxed),
            "receiving was switched off"
        );
        let want = (size - done).min(CHUNK as u64) as usize;
        let n = stream.read(&mut buf[..want])?;
        anyhow::ensure!(n > 0, "connection closed after {done} of {size} bytes");
        file.write_all(&buf[..n])?;
        done += n as u64;
        inner.done_bytes.store(done, Ordering::Relaxed);
        inner.touch();
    }
    file.flush()?;
    Ok(())
}

/// Partial files stay behind if AirBridge was closed during a transfer.
fn remove_leftovers(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(PART_PREFIX) && name.ends_with(".part") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%')
            .then(|| bytes.get(i + 1..i + 3))
            .flatten()
            .filter(|h| h.iter().all(u8::is_ascii_hexdigit))
            .and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        match hex {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Turns the name sent by the phone into a harmless Windows file name (never a path).
pub fn safe_name(raw: &str) -> String {
    let decoded = percent_decode(raw);
    let base = decoded.rsplit(['/', '\\']).next().unwrap_or_default();
    let cleaned: String = base
        .chars()
        // characters that reverse the reading direction can disguise "exe.jpg"
        .filter(|c| !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .map(|c| {
            if c.is_control() || "<>:\"|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches([' ', '.']);
    let (stem, ext) = match trimmed.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && ext.chars().count() <= 16 => {
            (stem, format!(".{ext}"))
        }
        _ => (trimmed, String::new()),
    };
    let mut stem: String = stem.chars().take(120).collect();
    if stem.trim_matches([' ', '.']).is_empty() {
        stem = "datei".to_string();
    }
    // Device names are reserved by Windows, with or without extension ("con.txt").
    let first = stem
        .split('.')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase();
    let numbered = first.len() == 4
        && (first.starts_with("COM") || first.starts_with("LPT"))
        && first.ends_with(|c: char| c.is_ascii_digit());
    if numbered || ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&first.as_str()) {
        stem.insert(0, '_');
    }
    format!("{stem}{ext}")
}

/// Never overwrites: "photo.jpg", "photo (2).jpg", …
fn free_name(dir: &Path, name: &str) -> (PathBuf, String) {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) => (stem, format!(".{ext}")),
        None => (name, String::new()),
    };
    let mut candidate = name.to_string();
    let mut n = 1;
    while dir.join(&candidate).exists() {
        n += 1;
        candidate = format!("{stem} ({n}){ext}");
    }
    (dir.join(&candidate), candidate)
}

/// Marks the file as "from the network" (like a browser download), so Windows warns before running programs.
fn mark_from_network(path: &Path) {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    let _ = fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n");
}

fn free_space(dir: &Path) -> Option<u64> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows::core::HSTRING;
    let mut free = 0u64;
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(dir), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

/// `Downloads\AirBridge` of the current user (the known-folder API also follows a redirected Downloads folder).
pub fn default_dir() -> Result<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Downloads, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    let path = unsafe {
        let raw = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None)
            .context("Downloads-Ordner nicht gefunden")?;
        let path = raw.to_string();
        CoTaskMemFree(Some(raw.0 as *const _));
        path?
    };
    Ok(PathBuf::from(path).join("AirBridge"))
}

pub fn human_size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.0} KB", bytes as f64 / 1024.0),
        1_048_576..1_073_741_824 => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
        _ => format!("{:.2} GB", bytes as f64 / 1_073_741_824.0),
    }
}

/// The page the phone sees. `{TOKEN}` is replaced by the token of this session.
const PAGE: &str = r#"<!doctype html>
<html lang="de"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>AirBridge</title>
<style>
body{font-family:-apple-system,sans-serif;background:#111;color:#eee;margin:0;padding:24px}
h1{font-size:24px}
label,button{display:block;width:100%;box-sizing:border-box;padding:16px;border-radius:12px;font-size:18px;text-align:center}
label{background:#409cff;color:#fff}
input{display:none}
progress{width:100%;height:14px}
li{margin:8px 0;word-break:break-all}
small{color:#999}
</style></head><body>
<h1>Dateien an den PC senden</h1>
<label for="f">Fotos oder Dateien wählen</label><input type="file" id="f" multiple>
<p><small>Bildschirm anlassen und Safari offen halten, bis alles übertragen ist.</small></p>
<p id="s"></p><progress id="p" max="1" value="0" hidden></progress><ul id="l"></ul>
<script>
const f=document.getElementById('f'),s=document.getElementById('s'),p=document.getElementById('p'),l=document.getElementById('l');
function send(file,i,n){return new Promise(done=>{
  const x=new XMLHttpRequest(),t=Date.now();
  x.open('PUT','/up/{TOKEN}/'+encodeURIComponent(file.name));
  x.upload.onprogress=e=>{p.value=e.loaded/e.total;
    const sec=Math.max((Date.now()-t)/1000,0.1);
    s.textContent=i+' von '+n+': '+(e.loaded/1048576).toFixed(0)+' / '+(e.total/1048576).toFixed(0)+' MB ('+(e.loaded/1048576/sec).toFixed(1)+' MB/s)'};
  const add=text=>{const li=document.createElement('li');li.textContent=text;l.appendChild(li);done()};
  x.onload=()=>add((x.status===200?'✓ ':'✗ ')+file.name+(x.status===200?'':': '+x.responseText));
  x.onerror=()=>add('✗ '+file.name+': Verbindung verloren');
  x.send(file);
})}
f.onchange=async()=>{
  const files=[...f.files];f.disabled=true;p.hidden=false;
  for(let i=0;i<files.length;i++)await send(files[i],i+1,files.length);
  s.textContent='Fertig.';p.hidden=true;f.disabled=false;f.value='';
};
</script></body></html>
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("airbridge-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn server(tag: &str, allow: bool, max_file: u64) -> (Server, PathBuf, Arc<AtomicUsize>) {
        let dir = temp_dir(tag);
        let asked = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&asked);
        let server = Server::start(Config {
            bind: "127.0.0.1:0".parse().unwrap(),
            dir: dir.clone(),
            idle: Duration::from_secs(60),
            max_file,
            approve: Box::new(move |_, _, _| {
                count.fetch_add(1, Ordering::SeqCst);
                Some(allow)
            }),
            changed: Box::new(|| {}),
        })
        .unwrap();
        (server, dir, asked)
    }

    /// Sends raw bytes and returns the whole answer.
    fn talk(server: &Server, request: &[u8]) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
        stream.write_all(request).unwrap();
        stream.shutdown(Shutdown::Write).unwrap();
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer);
        answer
    }

    fn put(server: &Server, token: &str, name: &str, body: &[u8]) -> String {
        let mut request = format!(
            "PUT /up/{token}/{name} HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        request.extend_from_slice(body);
        talk(server, &request)
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn upload_arrives_unchanged_and_never_overwrites() {
        let (server, dir, asked) = server("ok", true, MAX_FILE);
        let body: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
        let token = server.token().to_string();
        assert!(put(&server, &token, "Foto%201.jpg", &body).starts_with("HTTP/1.1 200"));
        assert!(put(&server, &token, "Foto%201.jpg", b"zwei").starts_with("HTTP/1.1 200"));
        assert_eq!(files(&dir), ["Foto 1 (2).jpg", "Foto 1.jpg"]);
        assert_eq!(fs::read(dir.join("Foto 1.jpg")).unwrap(), body);
        assert_eq!(fs::read(dir.join("Foto 1 (2).jpg")).unwrap(), b"zwei");
        // asked only once per device and session
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        assert_eq!(server.received().len(), 2);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn page_and_token() {
        let (server, dir, asked) = server("token", true, MAX_FILE);
        let page = talk(
            &server,
            format!("GET /{} HTTP/1.1\r\n\r\n", server.token()).as_bytes(),
        );
        assert!(page.starts_with("HTTP/1.1 200"));
        assert!(page.contains(&format!("/up/{}/", server.token())));
        assert!(talk(&server, b"GET / HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 404"));
        assert!(talk(&server, b"GET /falsch HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 404"));
        assert!(put(&server, "falsch", "a.txt", b"x").starts_with("HTTP/1.1 403"));
        assert!(files(&dir).is_empty());
        assert_eq!(asked.load(Ordering::SeqCst), 0); // a wrong token never reaches the user
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn denied_oversize_and_missing_length() {
        let (denied, dir, asked) = server("deny", false, MAX_FILE);
        let token = denied.token().to_string();
        assert!(put(&denied, &token, "a.txt", b"x").starts_with("HTTP/1.1 403"));
        assert!(put(&denied, &token, "b.txt", b"x").starts_with("HTTP/1.1 403"));
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        assert!(files(&dir).is_empty());
        let _ = fs::remove_dir_all(dir);

        let (small, dir, _) = server("small", true, 10);
        let token = small.token().to_string();
        assert!(put(&small, &token, "a.bin", &[0; 11]).starts_with("HTTP/1.1 413"));
        let request = format!("PUT /up/{token}/a.bin HTTP/1.1\r\n\r\n");
        assert!(talk(&small, request.as_bytes()).starts_with("HTTP/1.1 411"));
        assert!(files(&dir).is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn unanswered_request_is_not_remembered() {
        let dir = temp_dir("unanswered");
        let asked = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&asked);
        let server = Server::start(Config {
            bind: "127.0.0.1:0".parse().unwrap(),
            dir: dir.clone(),
            idle: Duration::from_secs(60),
            max_file: MAX_FILE,
            // first time nobody answers, then "accept"
            approve: Box::new(move |_, _, _| {
                (count.fetch_add(1, Ordering::SeqCst) > 0).then_some(true)
            }),
            changed: Box::new(|| {}),
        })
        .unwrap();
        let token = server.token().to_string();
        assert!(put(&server, &token, "a.txt", b"x").starts_with("HTTP/1.1 403"));
        assert!(put(&server, &token, "a.txt", b"x").starts_with("HTTP/1.1 200"));
        assert_eq!(asked.load(Ordering::SeqCst), 2);
        let _ = fs::remove_dir_all(dir);
    }

    /// A big file that is refused: the phone must still get the reason, not just a lost connection.
    #[test]
    fn refusal_reaches_a_client_that_is_still_sending() {
        let (server, dir, _) = server("bigdeny", false, MAX_FILE);
        let block = vec![7u8; 1 << 20];
        let mut stream = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
        write!(
            stream,
            "PUT /up/{}/a.bin HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
            server.token(),
            block.len() * 500
        )
        .unwrap();
        let mut sender = stream.try_clone().unwrap();
        let sending = thread::spawn(move || {
            for _ in 0..500 {
                if sender.write_all(&block).is_err() {
                    break;
                }
            }
        });
        let mut answer = [0u8; 12];
        stream.read_exact(&mut answer).unwrap();
        assert_eq!(&answer, b"HTTP/1.1 403");
        let _ = stream.shutdown(Shutdown::Both);
        sending.join().unwrap();
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn aborted_upload_leaves_nothing() {
        let (server, dir, _) = server("abort", true, MAX_FILE);
        let request = format!(
            "PUT /up/{}/big.mov HTTP/1.1\r\nContent-Length: 1000\r\n\r\nnur ein Teil",
            server.token()
        );
        let answer = talk(&server, request.as_bytes());
        assert!(answer.starts_with("HTTP/1.1 500"), "{answer}");
        assert!(files(&dir).is_empty());
        assert!(server.received().is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn hostile_names_stay_inside_the_folder() {
        assert_eq!(safe_name("..%2F..%2Fwindows%2Fevil.dll"), "evil.dll");
        assert_eq!(safe_name("..%5C..%5Cevil.exe"), "evil.exe");
        assert_eq!(safe_name("C%3Aboot.ini"), "C_boot.ini");
        assert_eq!(safe_name(".."), "datei");
        assert_eq!(safe_name(""), "datei");
        assert_eq!(safe_name("a%00b%3F.txt"), "a_b_.txt");
        assert_eq!(safe_name("CON"), "_CON");
        assert_eq!(safe_name("com1.txt"), "_com1.txt");
        assert_eq!(safe_name("nul.tar.gz"), "_nul.tar.gz");
        assert_eq!(safe_name("name.%20.%20."), "name");
        assert_eq!(safe_name("Urlaub%20%C3%A4.HEIC"), "Urlaub ä.HEIC");
        assert_eq!(safe_name("bild%E2%80%AEgpj.exe"), "bildgpj.exe");
        assert_eq!(safe_name("100%25.pdf"), "100%.pdf");
        assert!(safe_name(&"x".repeat(400)).len() <= 120);
    }

    #[test]
    fn switches_off_when_idle_and_frees_the_port() {
        let dir = temp_dir("idle");
        let server = Server::start(Config {
            bind: "127.0.0.1:0".parse().unwrap(),
            dir: dir.clone(),
            idle: Duration::from_millis(200),
            max_file: MAX_FILE,
            approve: Box::new(|_, _, _| Some(true)),
            changed: Box::new(|| {}),
        })
        .unwrap();
        thread::sleep(Duration::from_millis(700));
        assert!(!server.is_running());
        assert!(TcpStream::connect(("127.0.0.1", server.port())).is_err());
        let _ = fs::remove_dir_all(dir);
    }

    /// 2 GiB over loopback, content checked byte by byte (run with `cargo test --release -- --ignored throughput`).
    #[test]
    #[ignore]
    fn throughput_two_gigabytes() {
        const BLOCK: usize = 1 << 20;
        const BLOCKS: usize = 2048;
        let (server, dir, _) = server("big", true, MAX_FILE);
        let block = |i: usize| -> Vec<u8> { (0..BLOCK).map(|j| (i * 7 + j % 253) as u8).collect() };
        let mut stream = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
        let started = Instant::now();
        write!(
            stream,
            "PUT /up/{}/big.bin HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
            server.token(),
            BLOCK * BLOCKS
        )
        .unwrap();
        for i in 0..BLOCKS {
            stream.write_all(&block(i)).unwrap();
        }
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        println!("2 GiB in {:.1} s", started.elapsed().as_secs_f64());
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        let mut file = File::open(dir.join("big.bin")).unwrap();
        let mut read = vec![0u8; BLOCK];
        for i in 0..BLOCKS {
            file.read_exact(&mut read).unwrap();
            assert!(read == block(i), "block {i} differs");
        }
        assert_eq!(file.read(&mut read).unwrap(), 0);
        drop(file);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_silent_connection_does_not_keep_it_switched_on() {
        let dir = temp_dir("silent");
        let server = Server::start(Config {
            bind: "127.0.0.1:0".parse().unwrap(),
            dir: dir.clone(),
            idle: Duration::from_millis(200),
            max_file: MAX_FILE,
            approve: Box::new(|_, _, _| Some(true)),
            changed: Box::new(|| {}),
        })
        .unwrap();
        let _silent = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
        thread::sleep(Duration::from_millis(700));
        assert!(!server.is_running());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn downloads_folder_is_found() {
        assert!(default_dir().unwrap().ends_with("AirBridge"));
    }
}
