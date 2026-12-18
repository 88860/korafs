<div align="center">

# KoraFS

**Lightweight Self-Hosted Private Cloud — Single-Binary File Manager, Cinema Media Center, Document Workspace, WebDAV & Offline Downloader**

[![Release](https://img.shields.io/github/v/release/88860/korafs?style=flat-square&color=2563eb)](https://github.com/88860/korafs/releases)
[![CI](https://img.shields.io/github/actions/workflow/status/88860/korafs/ci.yml?branch=main&style=flat-square&label=CI)](https://github.com/88860/korafs/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024-orange?style=flat-square&logo=rust)](https://www.rust-lang.org/)
[![Svelte](https://img.shields.io/badge/Svelte-5-ff3e00?style=flat-square&logo=svelte)](https://svelte.dev/)
[![Platform](https://img.shields.io/badge/Platform-Linux%20amd64-111827?style=flat-square&logo=linux)](https://github.com/88860/korafs/releases)
[![License](https://img.shields.io/github/license/88860/korafs?style=flat-square)](LICENSE)

[简体中文](README.md) · [English](README_EN.md)

</div>

KoraFS is a **single-binary self-hosted private cloud** built with Rust and Svelte 5 for VPS instances, home servers, and NAS setups. Both the backend and web interface ship in one native executable—no Docker, no external database, minimal memory footprint, instant startup, and full **Simplified Chinese / Traditional Chinese / English** localization across desktop and mobile.

---

## Interface Preview

Crafted with a refined minimalist frosted-glass visual system where all **6 built-in dark & light enterprise themes** (*Carbon Dark*, *Porcelain Light*, *Obsidian Ember*, *Slate Mist*, *Graphite Indigo*, *Warm Linen*) feature **native frosted-glass translucency and soft ambient backdrops out of the box**, paired with custom wallpapers, a live global glass opacity slider, and **5 login page styles**.

### Desktop

<table>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/files.png" alt="KoraFS Desktop File Manager (Carbon Dark Translucent Grid)" />
      <br /><sub>Desktop · Carbon Dark (borderless grid over ambient glow, frosted chrome, live photo/video thumbnails with centered play medallions)</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/files-light.png" alt="KoraFS Desktop File Manager (Porcelain Light Translucent Grid)" />
      <br /><sub>Desktop · Porcelain Light (airy frosted glass over soft ambient gradients, live search, multi-format thumbnails & disk pill)</sub>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/settings.png" alt="KoraFS Desktop Settings Center" />
      <br /><sub>Settings Center (6 translucent theme presets, real-time glass opacity slider, scroll-spy sidebar & 2nd-level drawers)</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/downloader.png" alt="KoraFS Desktop Offline Downloader Console" />
      <br /><sub>Offline Downloader (frosted task cards & zero-CLS filter rail; on-demand qBittorrent / aria2 / Transmission / Xunlei)</sub>
    </td>
  </tr>
  <tr>
    <td align="center" colspan="2">
      <img src="docs/screenshots/login.png" alt="KoraFS Login Screen" width="68%" />
      <br /><sub>Sign-In (frosted-glass card over ambient backdrop; 5 selectable styles & custom brand icon support)</sub>
    </td>
  </tr>
</table>

### Mobile

<table>
  <tr>
    <td align="center" width="25%">
      <img src="docs/screenshots/mobile.png" alt="KoraFS Mobile File Manager (Dark Translucent)" width="210" />
      <br /><sub>Mobile · Carbon Dark<br />(multi-file thumbnails & video badges)</sub>
    </td>
    <td align="center" width="25%">
      <img src="docs/screenshots/mobile-light.png" alt="KoraFS Mobile File Manager (Light Translucent)" width="210" />
      <br /><sub>Mobile · Porcelain Light<br />(light frosted glass & sticky search)</sub>
    </td>
    <td align="center" width="25%">
      <img src="docs/screenshots/mobile-settings.png" alt="KoraFS Mobile Settings Center" width="210" />
      <br /><sub>Mobile · Settings<br />(6 translucent themes & opacity slider)</sub>
    </td>
    <td align="center" width="25%">
      <img src="docs/screenshots/mobile-downloader.png" alt="KoraFS Mobile Offline Downloader" width="210" />
      <br /><sub>Mobile · Downloader<br />(multi-engine pills & frosted cards)</sub>
    </td>
  </tr>
</table>

---

## Quick Deployment

### One-Line Installer (Linux x86_64 / amd64)

Run the command below to download the prebuilt binary, install basic multimedia utilities (`ffmpeg` / `7z`), initialize the configuration, and register a `systemd` service:

```bash
curl -fsSL https://raw.githubusercontent.com/88860/korafs/main/deploy/install.sh | sudo bash
```

Upon completion, the installer prints the **access URL** and a **randomly generated high-entropy admin password**. Day-to-day administration (storage root, user accounts, WebDAV, native HTTPS, themes, and downloaders) can all be managed visually in the Web UI.

### Custom Storage, Ports & Deployment-Time Native HTTPS

Native `rustls` HTTPS can be configured directly at deployment time (or terminated upstream by Nginx / Caddy / Traefik):

```bash
# Custom storage root and port
curl -fsSL https://raw.githubusercontent.com/88860/korafs/main/deploy/install.sh \
  | sudo KORAFS_DATA_DIR=/data KORAFS_PORT=8090 KORAFS_ADMIN=admin bash

# Enable native rustls HTTPS during installation (certificates imported with 0600 permissions)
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
| `KORAFS_PUBLIC` | `1` | `1` binds all interfaces; `0` binds `127.0.0.1` only (for Nginx/Caddy reverse proxies) |
| `KORAFS_ADMIN` | `admin` | Initial administrator username |
| `KORAFS_PASS` | Auto-generated | Generates a high-entropy random password if omitted |
| `KORAFS_VERSION` | `latest` | Target release tag (e.g. `v1.1.0`) |
| `KORAFS_TLS_CERT` | Empty | PEM certificate chain path for native HTTPS |
| `KORAFS_TLS_KEY` | Empty | PEM private key path for native HTTPS |
| `KORAFS_HTTPS_PORT` | `8443` | Native HTTPS listening port (supports `443`) |
| `KORAFS_TLS_REDIRECT` | `0` | `1` redirects HTTP traffic to HTTPS; `0` keeps both active |

### Upgrade & Zero-Residue Uninstall

```bash
# Seamless in-place upgrade (preserves config, SQLite DB & storage data)
curl -fsSL https://raw.githubusercontent.com/88860/korafs/main/deploy/install.sh | sudo bash

# Uninstall KoraFS only (keeps user storage files)
sudo /opt/korafs/korafs --config /opt/korafs/config.yaml --uninstall --yes

# Uninstall KoraFS and all managed downloaders with zero residue (always keeps user storage files)
sudo /opt/korafs/korafs --config /opt/korafs/config.yaml --uninstall-all --yes
```

> See [`config.example.yaml`](config.example.yaml) and [`BOUNDARIES.md`](BOUNDARIES.md) for full configuration details and system engineering invariants.

---

## Core Features

### 1. Dual-End Native Polish & Fast File Management
- **Purpose-Built Desktop & Mobile Experience**: Desktop features a sticky frosted-glass toolbar, context menus, grid/list views, and a disk usage pill; mobile adds an always-accessible search bar, safe-area awareness, and soft-keyboard protection (prevents custom wallpapers from shifting and auto-hides fixed bottom overlays when typing).
- **Fluid Motion & Zero Layout Shift (Zero CLS)**: Unified spring-curve GPU transitions across views, directory navigation, secondary settings drawers, image viewer, and media player; async data sections lock container heights to prevent downward layout jumps.
- **Rich Properties & Background Async Jobs**: Folders display live item counts and total sizes; context-menu Properties adapt strictly per file category (image, video, audio, archive, document, folder). Copy, move, batch delete, compress, and extract run asynchronously with a unified cancelable Task Center; browse `.zip` / `.7z` / `.rar` / `.tar.*` structures online, extract with Zip Slip protection, and upload via adaptive 4–16MB parallel resumable chunks.
- **High-Throughput Delivery**: Full HTTP Range support plus optional Nginx `X-Accel-Redirect` zero-copy offloading.

### 2. Cinema-Grade Media Center & Fingerprint Subtitles
- **Custom Dark Cinema Player & 3-Tier Playback**: High-contrast cinema red (`#E50914`) controls with automatic **Direct Play → Lossless Remux → Hardware/Software live HLS transcoding**; auto-detects **NVENC / QSV / VAAPI / RKMPP / VideoToolbox** acceleration and automatically reclaims idle transcode processes and temporary segments.
- **Multi-Source Fingerprint Subtitles**: Combines Xunlei 3×20KB SHA-1 CID, Shooter 4-part MD5, OpenSubtitles 64-bit `moviehash` / IMDb / Stremio v3, SubtitleCat, and optional SubDL / Assrt / SubHD, ranked by `ffprobe` duration and episode metadata with one-click attach or save.

### 3. Zero-Dependency Document & Code Workspace
- **Built-In Browser Viewers & Editors**: Preview and edit **Markdown** (full GFM tables, task lists & code blocks), **source code & configs**, **Word (`.docx`)**, **Excel (`.xlsx` / `.csv`)**, **PowerPoint (`.pptx`)**, and **PDF** directly in the browser.
- **Optional Collaboration**: Connect an external **OnlyOffice DocumentServer** in Settings when needed.

### 4. Four-Engine Unified Offline Downloader
- **Zero Pre-Installed Bloat**: No downloaders are installed and no extra ports are opened by default. Administrators can install, update, or remove **qBittorrent**, **aria2**, **Transmission**, and **native Xunlei** on demand as rootless loopback-only static binaries.
- **Resilient & User-Isolated**: 25-second per-engine snapshot cache prevents task flickering during RPC stalls; includes 120-second cross-engine duplicate path isolation, drop-safe magnet metadata cleanup, torrent ad-file filtering, automatic public tracker sync, zero-seeding defaults, and strict per-user directory visibility filtering.

### 5. Streaming Signed Sharing & Built-In WebDAV
- **HMAC-SHA256 Shares & Real-Time Streaming ZIP**: Create password-protected, time-limited share links for single files, multi-file selections, or entire folders—multi-file and folder downloads stream on the fly as a single ZIP with zero temporary disk archive.
- **Standalone WebDAV Server**: Toggle a built-in WebDAV server in one click (supporting file/directory read, write, recursive copy, move, and locking) for Finder, Windows Explorer, mobile file managers, Infuse, VidHub, or PotPlayer.

### 6. Enterprise Security & Multi-User Isolation
- **Role-Based Access & Directory Sandboxes**: Supports Admin, Read-Write, and Read-Only accounts, each scoped to its own root directory and hidden-file visibility policy, enforced at the backend sandbox layer with symlink-escape blocking.
- **Defense in Depth**: **Argon2** password hashing, **HttpOnly Cookie + JWT session fingerprinting** (password changes immediately invalidate old sessions), inline active web MIME XSS sandboxing (`nosniff` + `Content-Security-Policy: sandbox`), and hot-reloadable native **rustls HTTPS** (supporting Web certificate upload and self-signed generation).

---

## Tech Stack & Acknowledgments

| Category | Projects | Role |
| --- | --- | --- |
| **Rust Backend** | [Axum](https://github.com/tokio-rs/axum) · [Tokio](https://tokio.rs/) · [Tower](https://github.com/tower-rs/tower) · [Hyper](https://hyper.rs/) | Async HTTP server, routing & middleware |
| **Data & Security** | [SQLx](https://github.com/launchbadge/sqlx) · [SQLite](https://www.sqlite.org/) · [rustls](https://github.com/rustls/rustls) · [Argon2](https://github.com/RustCrypto/password-hashes) · [jsonwebtoken](https://github.com/Keats/jsonwebtoken) | Embedded DB, native TLS & authentication |
| **Packaging & Ops** | [clap](https://github.com/clap-rs/clap) · [rust-embed](https://github.com/pyrossh/rust-embed) · [reqwest](https://github.com/seanmonstar/reqwest) · [tracing](https://github.com/tokio-rs/tracing) | Single-binary asset embedding, CLI & structured logging |
| **Frontend** | [Svelte 5](https://svelte.dev/) · [Vite](https://vite.dev/) · [Tailwind CSS v4](https://tailwindcss.com/) · [TypeScript](https://www.typescriptlang.org/) | Dual-end responsive UI, 3-language i18n & theme system |
| **Media & Docs** | [hls.js](https://github.com/video-dev/hls.js) · [PDF.js](https://mozilla.github.io/pdf.js/) · [JSZip](https://stuk.github.io/jszip/) · [read-excel-file](https://gitlab.com/catamphetamine/read-excel-file) | Custom cinema HLS playback & in-browser document parsing |
| **Optional Ecosystem** | [FFmpeg](https://ffmpeg.org/) · [7-Zip](https://www.7-zip.org/) · [qBittorrent](https://www.qbittorrent.org/) · [aria2](https://aria2.github.io/) · [Transmission](https://transmissionbt.com/) · [OnlyOffice](https://www.onlyoffice.com/) | Transcoding, archives, offline downloads & office collab |

---

## Disclaimer

1. **Lawful Use**: KoraFS is an open-source self-hosted file and media management tool intended solely for managing your own lawfully obtained data. Users must comply with all applicable local laws and **must not use this software to store, share, or download infringing or illegal content**.
2. **Third-Party Integrations**: Third-party subtitle providers, public tracker lists, and optional on-demand downloader engines (qBittorrent, aria2, Transmission, Xunlei) are maintained independently by their respective authors. KoraFS provides no warranty regarding their availability or content.
3. **Limitation of Liability**: This software is provided "AS IS", without warranty of any kind. Always maintain independent backups of important data before deploying or performing destructive file operations.

---

## License

Released under the [MIT License](LICENSE).
