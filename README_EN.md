<div align="center">

# KoraFS

**Self-Hosted Single-Binary Private Cloud — File Management, Media Streaming, Document Preview & Editing, WebDAV, and Offline Downloads**

[![Release](https://img.shields.io/github/v/release/88860/korafs?style=flat-square&color=2563eb)](https://github.com/88860/korafs/releases)
[![CI](https://img.shields.io/github/actions/workflow/status/88860/korafs/ci.yml?branch=main&style=flat-square&label=CI)](https://github.com/88860/korafs/actions/workflows/ci.yml)
[![Version](https://img.shields.io/badge/Version-1.0.0-16a34a?style=flat-square)](https://github.com/88860/korafs/releases/tag/v1.0.0)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024-orange?style=flat-square&logo=rust)](https://www.rust-lang.org/)
[![Svelte](https://img.shields.io/badge/Svelte-5-ff3e00?style=flat-square&logo=svelte)](https://svelte.dev/)
[![Platform](https://img.shields.io/badge/Platform-Linux%20amd64-111827?style=flat-square&logo=linux)](https://github.com/88860/korafs/releases)
[![License](https://img.shields.io/github/license/88860/korafs?style=flat-square)](LICENSE)

[简体中文](README.md) · [English](README_EN.md) · [Architecture](ARCHITECTURE.md) · [Boundaries](BOUNDARIES.md)

</div>

KoraFS is a single-binary self-hosted private cloud built with Rust and Svelte 5 for VPS instances, home servers, and NAS setups. Backend and frontend ship in one native executable without Docker or an external database, with **Simplified Chinese / Traditional Chinese / English** localization.

---

## Interface Preview

Includes **6 dark and light translucent glass themes** (*Carbon Dark*, *Porcelain Light*, *Obsidian Ember*, *Slate Mist*, *Graphite Indigo*, *Warm Linen*), custom wallpapers, adjustable glass opacity, and **5 sign-in layouts**.

### Desktop

<table>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/files.png" alt="KoraFS Desktop File Manager (Carbon Dark Translucent Grid)" />
      <br /><sub>Desktop · Carbon Dark</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/files-light.png" alt="KoraFS Desktop File Manager (Porcelain Light Translucent Grid)" />
      <br /><sub>Desktop · Porcelain Light</sub>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/settings.png" alt="KoraFS Desktop Settings Center" />
      <br /><sub>Settings Center (6 themes, glass opacity slider & drawers)</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/downloader.png" alt="KoraFS Desktop Offline Downloader Console" />
      <br /><sub>Offline Downloader (qBittorrent / aria2 / Transmission / Xunlei)</sub>
    </td>
  </tr>
  <tr>
    <td align="center" colspan="2">
      <img src="docs/screenshots/login.png" alt="KoraFS Login Screen" width="68%" />
      <br /><sub>Sign-In</sub>
    </td>
  </tr>
</table>

### Mobile

<table>
  <tr>
    <td align="center" width="25%">
      <img src="docs/screenshots/mobile.png" alt="KoraFS Mobile File Manager (Dark Translucent)" width="210" />
      <br /><sub>Mobile · Carbon Dark</sub>
    </td>
    <td align="center" width="25%">
      <img src="docs/screenshots/mobile-light.png" alt="KoraFS Mobile File Manager (Light Translucent)" width="210" />
      <br /><sub>Mobile · Porcelain Light</sub>
    </td>
    <td align="center" width="25%">
      <img src="docs/screenshots/mobile-settings.png" alt="KoraFS Mobile Settings Center" width="210" />
      <br /><sub>Mobile · Settings</sub>
    </td>
    <td align="center" width="25%">
      <img src="docs/screenshots/mobile-downloader.png" alt="KoraFS Mobile Offline Downloader" width="210" />
      <br /><sub>Mobile · Downloader</sub>
    </td>
  </tr>
</table>

---

## Quick Deployment

### One-Line Installer (Linux x86_64 / amd64)

```bash
curl -fsSL https://raw.githubusercontent.com/88860/korafs/main/deploy/install.sh | sudo bash
```

The installer verifies the official GitHub Release `SHA-256`, installs runtime tools (`ffmpeg` / `7z`), initializes config and SQLite, and registers the `systemd` unit, printing the access URL and an `OsRng`-generated random administrator password.

### Custom Storage, Ports & Native HTTPS

```bash
curl -fsSL https://raw.githubusercontent.com/88860/korafs/main/deploy/install.sh \
  | sudo KORAFS_DATA_DIR=/data KORAFS_PORT=8090 KORAFS_ADMIN=admin bash

curl -fsSL https://raw.githubusercontent.com/88860/korafs/main/deploy/install.sh \
  | sudo KORAFS_TLS_CERT=/etc/letsencrypt/live/example.com/fullchain.pem \
         KORAFS_TLS_KEY=/etc/letsencrypt/live/example.com/privkey.pem \
         KORAFS_HTTPS_PORT=8443 \
         KORAFS_TLS_REDIRECT=1 bash
```

| Environment Variable | Default | Description |
| --- | --- | --- |
| `KORAFS_DATA_DIR` | `/data` | Storage root directory (always preserved during upgrades & uninstalls) |
| `KORAFS_PORT` | `8090` | HTTP listening port |
| `KORAFS_PUBLIC` | `1` | `1` binds all interfaces; `0` binds `127.0.0.1` only (for reverse proxies) |
| `KORAFS_ADMIN` | `admin` | Initial administrator username |
| `KORAFS_PASS` | Auto-generated | Generates a random password if omitted |
| `KORAFS_VERSION` | `latest` | Target release tag (e.g. `v1.0.0`) |
| `KORAFS_TLS_CERT` / `KORAFS_TLS_KEY` | Empty | PEM certificate chain and private key paths (`0600` import) |
| `KORAFS_HTTPS_PORT` | `8443` | Native HTTPS listening port |
| `KORAFS_TLS_REDIRECT` | `0` | `1` redirects HTTP traffic to HTTPS |

### Upgrade & Uninstall

```bash
# Upgrade to the latest release (preserves config, DB & storage data)
curl -fsSL https://raw.githubusercontent.com/88860/korafs/main/deploy/install.sh | sudo bash

# Uninstall KoraFS only (keeps user storage files)
sudo /opt/korafs/korafs --config /opt/korafs/config.yaml --uninstall --yes

# Uninstall KoraFS and all managed downloaders (keeps storage data)
sudo /opt/korafs/korafs --config /opt/korafs/config.yaml --uninstall-all --yes
```

---

## Core Features

1. **File Management**: Sticky frosted toolbar, grid/list views, recursive search, type-isolated properties, resumable chunked uploads, cancelable background Task Center, atomic trash, 7z online browse/extract, HTTP Range, and `X-Accel-Redirect`.
2. **Media Streaming & Subtitle Matching**: `Direct Play → Remux → HW/SW HLS Transcode` (NVENC/QSV/VAAPI/RKMPP/V4L2M2M/VideoToolbox), idle `ffmpeg` reaper, and multi-source fingerprint subtitles (Xunlei CID, Shooter MD5, OpenSubtitles `moviehash`, SubtitleCat).
3. **Browser Document & Code Preview/Editing**: Preview and edit Markdown (GFM), code, DOCX, XLSX, CSV, PPTX, and PDF directly in the browser, with optional OnlyOffice integration.
4. **Offline Download Management**: No downloaders are pre-installed; manage rootless loopback static binaries for qBittorrent / aria2 / Transmission / Xunlei on demand with 600s conflict isolation, tracker caching, private-torrent protection, and zero-seeding defaults.
5. **File Sharing & WebDAV**: HMAC-SHA256 shares with streaming single-ZIP downloads (no temp file on disk) for multi-file/directory shares, plus a standalone-port WebDAV server.
6. **Multi-User Permissions & Transport Security**: Argon2id, `HttpOnly` JWT session fingerprinting, backend path sandboxing with symlink-escape blocking, `CSP: sandbox` active-file preview isolation, and hot-reloadable native `rustls` HTTPS.

---

## Build, Test & Release

CI checks, tests, and release builds are defined with **GitHub Actions**:

- **CI** (`.github/workflows/ci.yml`, `KoraFS CI`): source checks, frontend and Rust tests, single-binary build, and headless browser integration tests.
- **Release** (`.github/workflows/release.yml`, `KoraFS Release`): pushing a `vX.Y.Z` tag builds and publishes `korafs-linux-amd64`, `korafs-linux-amd64.tar.gz`, `SHA256SUMS.txt`, and `BUILD_MANIFEST.json`.
- **Deployment**: download release binaries from GitHub Releases or Actions Artifacts and verify `SHA-256` before deploying.

See [`ARCHITECTURE.md`](ARCHITECTURE.md), [`BOUNDARIES.md`](BOUNDARIES.md), and [`config.example.yaml`](config.example.yaml).

---

## Tech Stack & Acknowledgments

| Category | Projects | Role |
| --- | --- | --- |
| **Rust Backend** | [Axum](https://github.com/tokio-rs/axum) · [Tokio](https://tokio.rs/) · [Tower](https://github.com/tower-rs/tower) · [Hyper](https://hyper.rs/) | Async HTTP server, routing & middleware |
| **Data & Security** | [SQLx](https://github.com/launchbadge/sqlx) · [SQLite](https://www.sqlite.org/) · [rustls](https://github.com/rustls/rustls) · [Argon2](https://github.com/RustCrypto/password-hashes) · [jsonwebtoken](https://github.com/Keats/jsonwebtoken) | Embedded DB, native TLS & authentication |
| **Frontend** | [Svelte 5](https://svelte.dev/) · [Vite](https://vite.dev/) · [Tailwind CSS v4](https://tailwindcss.com/) · [TypeScript](https://www.typescriptlang.org/) | Dual-end responsive UI |
| **Media & Docs** | [hls.js](https://github.com/video-dev/hls.js) · [PDF.js](https://mozilla.github.io/pdf.js/) · [JSZip](https://stuk.github.io/jszip/) · [read-excel-file](https://gitlab.com/catamphetamine/read-excel-file) | HLS playback & browser document parsing |
| **Optional Ecosystem** | [FFmpeg](https://ffmpeg.org/) · [7-Zip](https://www.7-zip.org/) · [qBittorrent](https://www.qbittorrent.org/) · [aria2](https://aria2.github.io/) · [Transmission](https://transmissionbt.com/) · [OnlyOffice](https://www.onlyoffice.com/) | Transcoding, archives, downloads & collab |

## Disclaimer

KoraFS is intended solely for managing your own lawfully obtained data. Third-party subtitle providers, tracker lists, and optional downloader engines are maintained independently. Provided "AS IS" without warranty—always maintain independent backups.

## License

Released under the [MIT License](LICENSE).
