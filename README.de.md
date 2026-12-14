# AirBridge

[![CI](https://github.com/30jannik06/AirBridge/actions/workflows/ci.yml/badge.svg)](https://github.com/30jannik06/AirBridge/actions/workflows/ci.yml)
[![License: GPL-3.0](https://img.shields.io/badge/license-GPL--3.0-blue.svg)](LICENSE)

**Ein schlanker, nativer AirPlay-Screen-Mirroring-Receiver für Windows, geschrieben in Rust.**
Du spiegelst dein iPhone über Kontrollzentrum → Bildschirmsynchronisierung auf den PC. Keine App auf dem iPhone, keine Apple-Software auf dem PC.

🇬🇧 [English version](README.md)

- **Eine kleine Datei** (ca. 7 MB), keine Laufzeit-Abhängigkeiten.
- **Schöne Oberfläche:** Status, Einstellungen, Live-Log, Tray-Symbol, optionale Bestätigung neuer Geräte.
- **Wenig Verzögerung:** H.264 über den in Windows eingebauten Decoder (Media Foundation), Fenster mit Vollbild.
- **Musik:** AirPlay-Audio (ALAC) mit „Läuft gerade“-Ansicht: Cover, Titel, Fortschritt, Spektrum und Play/Pause/Weiter-Tasten.
- **Ton beim Spiegeln** (optional, beim Bauen wählbar): AAC-ELD über FDK-AAC, siehe Hinweis unten.
- **Setup oder portabel:** beides gibt es auf der Releases-Seite.

## Screenshots

| Wartend | Einstellungen |
|---|---|
| ![AirBridge wartet auf ein iPhone](docs/img/status.png) | ![AirBridge Einstellungen](docs/img/settings.png) |

## Status

Getestet mit einem iPhone unter Windows 11. Funktioniert: Erkennung, Pairing, Bild, Musik, Drehen, Vollbild, Einstellungen, Tray, Dateien vom iPhone empfangen. Ton beim Spiegeln gibt es in selbst gebauten Versionen.

Bekannte Einschränkungen:

- Nur Windows, nur ein iPhone gleichzeitig.
- Kein DRM-Inhalt (Netflix, Disney+, …): das blockiert iOS selbst beim Spiegeln.
- Ton und Bild sind nicht exakt synchronisiert.
- Ton beim Bildschirmspiegeln gibt es nur in selbst gebauten Versionen (siehe Hinweis unten). Musik geht auch in den Downloads.
- Nicht geprüft: iPad, Mac, mehrere gleichzeitige Verbindungen, sehr alte iOS-Versionen.

## Installation

Download auf der [Releases](https://github.com/30jannik06/AirBridge/releases)-Seite:

| Variante | Für wen | So geht's |
|---|---|---|
| **Setup** (`AirBridge-Setup-x.y.z.exe`) | Normale Nutzung | Ausführen: installiert nach Programme, legt Startmenü-Eintrag und Firewall-Regel an. |
| **Portabel** (`AirBridge-x.y.z-portable.zip`) | USB-Stick, keine Adminrechte | Irgendwohin entpacken, `airbridge.exe` starten. Einstellungen bleiben neben der Exe (`portable.txt`). |

> **Zum Ton in den Downloads.** Musik vom iPhone (AirPlay-Audio) funktioniert direkt. Der Ton zum **Bildschirmspiegeln**
> nutzt den AAC-ELD-Codec (FDK-AAC), dessen Lizenz nicht mit der GPL vereinbar ist; die fertigen Programme lassen ihn
> darum weg. Wer auch diesen Ton will, baut selbst mit `--features nonfree-audio`, siehe
> [docs/BUILDING.md](docs/BUILDING.md). Details: [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

## Benutzung

1. PC und iPhone müssen im **selben Netzwerk** sein (kein Gast-WLAN mit Geräteisolation, kein VPN dazwischen).
2. AirBridge starten. Es öffnet sich ein Fenster „AirBridge – warte auf iPhone …“.
3. Auf dem iPhone: **Kontrollzentrum → Bildschirmsynchronisierung → AirBridge**.

| Eingabe | Wirkung |
|---|---|
| `F11` oder Doppelklick | Vollbild an/aus |
| `Esc` | Vollbild verlassen |
| Fenster schließen | Beenden |

### Dateien vom iPhone senden

Reiter **Dateien** öffnen, *Empfang einschalten* klicken, den QR-Code mit der iPhone-Kamera scannen und in Safari Fotos
oder Dateien wählen. Das Gerät einmal am PC annehmen. Die Dateien landen in `Downloads\AirBridge`. Beim Senden den
iPhone-Bildschirm anlassen und Safari offen halten. Nur im eigenen Netzwerk benutzen: Die Übertragung ist
**nicht verschlüsselt** (einfaches HTTP auf Port 7200).

### Updates

AirBridge kann dir melden, wenn eine neue Version erschienen ist (standardmäßig aus, siehe *Sicherheit und Datenschutz*).
Es weist nur auf die Release-Seite hin, es wird nichts automatisch installiert. **Installiert:** das neue Setup ausführen,
es schließt AirBridge bei Bedarf und ersetzt die alte Version; deine Einstellungen bleiben. **Portabel:** das neue ZIP
über den alten Ordner entpacken; Schlüssel und Einstellungen bleiben.

### Musik

Spiele auf dem iPhone Musik (oder ein Video) ab und wähle mit dem AirPlay-Symbol **AirBridge**. Das Fenster zeigt Cover,
Titel, Interpret, Fortschritt und ein Live-Spektrum. Die Lautstärketasten am iPhone steuern die Lautstärke von AirBridge.
Erlaubt das iPhone Fernsteuerung, funktionieren auch Play/Pause/Zurück/Weiter; sonst steuerst du die Musik am Handy.

### Einstellungen

Das linke Panel hat vier Reiter: **Status** (Verbindung, Adresse, Auflösung, Verzögerung), **Dateien** (Dateiübertragung), **Einstellungen** und **Log**.
In den *Einstellungen* änderst du den Gerätenamen auf dem iPhone, hältst das Fenster im Vordergrund, startest
automatisch im Vollbild, startest mit Windows (im Tray), lässt AirBridge beim Schließen im Tray weiterlaufen und
verlangst eine Bestätigung, bevor sich ein neues Gerät verbinden darf („Zulassen / Immer / Ablehnen“). Die Werte liegen in
`settings.json` neben dem Schlüssel. Mit `--minimized` startet AirBridge nur im Tray.

### Firewall-Regel

Das Setup legt sie an. Bei der portablen Version (oder nach dem Verschieben der Exe):

```powershell
.\airbridge.exe --install-firewall   # fragt per UAC nach Administratorrechten
.\airbridge.exe --remove-firewall
```

Die Regel erlaubt **eingehende** Verbindungen nur in privaten und Domänen-Netzwerken.

### Ports

| Port | Protokoll | Zweck |
|---|---|---|
| 5353 | UDP | mDNS/Bonjour: macht AirBridge sichtbar |
| 7000 | TCP | RTSP/HTTP: Pairing, FairPlay, Verbindungsaufbau |
| 7200 | TCP | Dateiübertragung (nur solange eingeschaltet) |
| 7100 | TCP | Video-Datenstrom |
| dynamisch | UDP | Zeitabgleich (NTP) und Ton |

## Selbst bauen

```powershell
cargo build --release                           # so bauen die Releases (Musik, kein Ton beim Spiegeln)
cargo build --release --features nonfree-audio  # plus Ton beim Spiegeln, nur für den eigenen Gebrauch (nicht weitergeben)
```

Voraussetzungen und Hinweise zu Virenscanner/EDR: [docs/BUILDING.md](docs/BUILDING.md).

## Dokumentation

- [Architektur](docs/ARCHITECTURE.md): Module und Datenfluss
- [Protokoll-Notizen](docs/PROTOCOL.md): wie der AirPlay-Mirroring-Handshake funktioniert
- [Bauen](docs/BUILDING.md)
- [Fehlersuche](docs/TROUBLESHOOTING.md)
- [Roadmap](docs/ROADMAP.md) (u. a. Linux)
- [Mitmachen](CONTRIBUTING.md), [Sicherheit](SECURITY.md), [Änderungen](CHANGELOG.md)

## Sicherheit und Datenschutz

- AirBridge hört im lokalen Netzwerk und hat **keine PIN/kein Passwort**: Jedes Gerät im selben Netzwerk kann sich verbinden. Nur in vertrauenswürdigen Netzwerken betreiben.
- Die Dateiübertragung (aus, bis du sie einschaltest) nutzt **unverschlüsseltes HTTP**: Wer den Netzwerkverkehr mitlesen kann, sieht Dateien und Link. Jedes Gerät muss am PC angenommen werden.
- Standardmäßig verbindet sich AirBridge nie mit dem Internet. Einzige Ausnahme ist der optionale Update-Check („Beim Start nach Updates suchen“, standardmäßig aus, oder der Knopf „Jetzt nach Updates suchen“): Er schickt eine normale HTTPS-Anfrage an die GitHub-API und überträgt keine Daten über dich.
- Der private Schlüssel (`airbridge_key.bin`) liegt in `%APPDATA%\AirBridge` (installiert) bzw. neben der Exe (portabel). Nicht weitergeben.

## Lizenz

GPL-3.0-only, siehe [LICENSE](LICENSE). Enthalten ist der GPL-Code `playfair` aus UxPlay, darum steht das ganze Programm unter der GPL.
Drittanbieter: [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

AirPlay, FairPlay und iPhone sind Marken von Apple Inc. AirBridge ist ein unabhängiges Projekt ohne Verbindung zu Apple.

## Danksagung

Dank an die Open-Source-AirPlay-Community: **UxPlay**, **shairplay** und alle, die das Protokoll dokumentiert haben.
