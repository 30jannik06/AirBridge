# Security policy

## Reporting a vulnerability

Please do **not** open a public issue for security problems. Use GitHub's
[private vulnerability reporting](https://github.com/30jannik06/AirBridge/security/advisories/new) for this repository.
Include steps to reproduce and the affected version. You can expect a first reply within about a week.

## Scope and known design limits

- AirBridge accepts connections from **any device on the local network**; there is no PIN or password. This is by design
  (like many AirPlay receivers). Run it only on networks you trust.
- **File transfer** (tab "Dateien", off by default, TCP 7200) accepts files over **unencrypted HTTP**. A random token in
  the link and a confirmation on the PC (per device address, until receiving is switched off) keep strangers out, but
  anyone who can read or manipulate the network traffic can see the files, take over the token or act under an accepted
  address. Files are only written to `Downloads\AirBridge` and marked as coming from the network; they are never opened.
- The private key file `airbridge_key.bin` identifies the receiver. Anyone with it can impersonate your receiver.
- The network parsers (RTSP, plist, video/audio framing) handle untrusted input. Reports of crashes, hangs or memory
  safety problems (`unsafe` code, the C code in `vendor/`) are especially welcome.
- AirBridge does not connect to the internet, except for the optional update check (off by default): one HTTPS request to
  `api.github.com`. It only reads the latest version number and a link to our own release page; it never downloads or runs anything.
