<div align="center">

# KoraFS

**Single-Binary Private File Management, Media Playback, Built-in WebDAV & 4-Engine Offline Download Server Built with Rust and Svelte 5**

<p>
  <a href="README.md"><img src="https://img.shields.io/badge/语言-简体中文-475569?style=for-the-badge" alt="简体中文" /></a>
  <a href="README_EN.md"><img src="https://img.shields.io/badge/Language-English-2563EB?style=for-the-badge" alt="English" /></a>
</p>

<p>
  <img src="https://img.shields.io/badge/Rust-2024_Edition-000000?style=flat-square&logo=rust&logoColor=white" alt="Rust" />
  <img src="https://img.shields.io/badge/Tokio-Multi--Thread-18181B?style=flat-square&logo=rust&logoColor=orange" alt="Tokio" />
  <img src="https://img.shields.io/badge/Axum-0.8-2563EB?style=flat-square&logo=rust&logoColor=white" alt="Axum" />
  <img src="https://img.shields.io/badge/SQLite-WAL-003B57?style=flat-square&logo=sqlite&logoColor=white" alt="SQLite" />
  <img src="https://img.shields.io/badge/Svelte-5-FF3E00?style=flat-square&logo=svelte&logoColor=white" alt="Svelte 5" />
  <img src="https://img.shields.io/badge/Vite-8-646CFF?style=flat-square&logo=vite&logoColor=white" alt="Vite" />
  <img src="https://img.shields.io/badge/Tailwind_CSS-4-06B6D4?style=flat-square&logo=tailwindcss&logoColor=white" alt="Tailwind CSS" />
  <img src="https://img.shields.io/badge/Dual--Stack-IPv4_%2B_IPv6-0284C7?style=flat-square" alt="Dual-Stack IPv4 + IPv6" />
</p>
<p>
  <img src="https://img.shields.io/badge/FFmpeg-NVENC_%7C_QSV_%7C_VAAPI_%7C_RKMPP-007808?style=flat-square&logo=ffmpeg&logoColor=white" alt="FFmpeg" />
  <img src="https://img.shields.io/badge/ArtPlayer-HLS.js-0A84FF?style=flat-square&logo=html5&logoColor=white" alt="ArtPlayer" />
  <img src="https://img.shields.io/badge/7--Zip-Archive_Stream-F59E0B?style=flat-square&logo=files&logoColor=white" alt="7-Zip" />
  <img src="https://img.shields.io/badge/WebDAV-RFC_4918_Dual--Stack-4F46E5?style=flat-square&logo=icloud&logoColor=white" alt="WebDAV" />
  <img src="https://img.shields.io/badge/qBittorrent-v4%2Fv5-2F67BA?style=flat-square&logo=qbittorrent&logoColor=white" alt="qBittorrent" />
  <img src="https://img.shields.io/badge/aria2-JSON--RPC-10B981?style=flat-square&logo=gnu&logoColor=white" alt="aria2" />
  <img src="https://img.shields.io/badge/Transmission-4.x_RPC-B91C1C?style=flat-square" alt="Transmission" />
  <img src="https://img.shields.io/badge/Xunlei-Native_Host-0369A1?style=flat-square" alt="Xunlei Native" />
  <img src="https://img.shields.io/badge/License-MIT-0EA5E9?style=flat-square" alt="MIT License" />
</p>

</div>

KoraFS is a single-binary private file management, media playback, WebDAV, and 4-engine unified offline download server built with Rust (Axum + Tokio + SQLite) and Svelte 5. Frontend assets are embedded into the server binary at compile time via `rust-embed`, requiring no separate web server, with native **IPv4 + IPv6 dual-stack** and **dual-stack DNS** support across the entire stack.

## Core Features

### 1. File Management & Transfer
- **Filesystem Operations**: Directory browsing, search, mkdir, rename, copy, move, delete, and online text/code editing. Batch copy, move, and delete run as tracked background tasks with cancellation and staging rollback.
- **Upload Pipeline**: 1-RTT atomic direct upload for small files; resumable chunked upload for large files using offset-based concurrent writes into a single staging file followed by a zero-copy `rename` on completion. Supports conflict policies (`ask`, `overwrite`, `rename`, `skip`).
- **Archive Handling**: Zero-extract archive listing and single-entry streaming preview via `7z`, plus asynchronous extraction (with password verification and symlink stripping) and compression.
- **Sharing & Direct Downloads**: Streaming directory ZIP downloads (Store mode with HTTP Byte-Range support), HMAC-signed share links (configurable expiration and download limits), and sliding-TTL direct download tickets.

### 2. Fast Media Playback & Subtitles
- **Instant Local/Completed Video Playback**: Focused on fast startup and broad codec compatibility for completed video files—browser-native containers (`MP4`, `WebM`, `MOV`) start direct playback immediately while `ffprobe` resolves audio/subtitle tracks and bitrate metadata in parallel; incompatible containers or codecs seamlessly fall back to HLS remuxing or transcoding.
- **Hardware-Accelerated Transcoding**: `hwaccel: auto` probes host `NVENC`, `QSV`, `VAAPI`, `RKMPP`, and `VideoToolbox`, automatically falling back to multi-core software encoding if hardware initialization fails. Idle HLS sessions are reaped automatically.
- **Lazy-Loaded & Visually Unified Player**: `ArtPlayer` and `hls.js` are code-split and loaded on demand; player overlays and progress controls automatically inherit the active theme accent and rounded glassmorphism styling.
- **Subtitle Support**: On-demand embedded subtitle extraction, automatic local sidecar subtitle discovery with UTF-8 normalization and real-time time-shift, and multi-provider online subtitle search (`SubtitleCat`, `Shooter`, `OpenSubtitles`, `Xunlei`, plus optional `SubDL` and `Assrt`).

### 3. 4-Engine Offline Downloads & One-Click Auto-Provisioning
- **Four Supported Downloaders & Direct Updates**: Unified management for **qBittorrent** (v4.x / v5.x), **aria2** (1.37+ JSON-RPC), **Transmission** (4.x+ RPC), and **Native Host Xunlei** (bare-metal Linux `xlp`, no Docker required). Downloader Settings displays each engine's installed version, checks upstream releases, and supports zero-residue in-place updates (no leftover backups) and full clean uninstallation (purges binaries, configs, and caches while preserving downloaded user files).
- **Zero Pre-Installed Defaults & Toggle-to-Install**:
  - Default deployments do **not** pre-install or enable any downloader. Attempting to add an offline task while all engines are disabled prompts the user and links directly to Downloader Settings.
  - Toggling any engine on in **Settings → Downloaders** immediately shows **Installing...**, provisions and configures the host binary natively, displays **Installed** for 2 seconds, and settles into **Enabled** (persisting cleanly as **Enabled** on page reload), automatically:
    1. Setting each downloader's default save directory to KoraFS's managed root directory;
    2. Binding all WebUI/RPC endpoints strictly to **loopback** (`127.0.0.1` / `::1`) without exposing external web ports;
    3. Enabling **native dual-stack (IPv4 + IPv6)** and **dual-stack DNS** across all four engines;
    4. Enabling automatic public Tracker list syncing for **qBittorrent**, **aria2**, and **Transmission** (not applicable to Xunlei).
- **Native Xunlei Account Config & Multi-Method Login**: Configure your Xunlei account directly in Downloader Settings and sign in via **QR Code**, **SMS Verification Code**, **Account + Password**, or the admin-authenticated loopback **Native Login Window** (no external port 2345 exposure).
- **Smart Protocol Auto-Routing & Cross-Downloader Auto-Rename**: Pasting links automatically selects the optimal enabled engine by protocol (`thunder://`/`ed2k://`/`flashget://`/`qqdl://` → Xunlei; `magnet:`/`.torrent` → qBittorrent / Transmission / aria2 / Xunlei; `http(s)://`/`ftp://`/`sftp://` → aria2 / Xunlei / qBittorrent / Transmission). If multiple downloaders download the same task or a file with the same name already exists in the save directory, KoraFS automatically appends the engine suffix (`_qb`, `_aria2`, `_tr`, `_xl`) before the file extension to avoid collisions.
- **Per-File Progress & Reliable Batch Downloads**:
  - Multi-file magnets/torrents support selective file commit and display live **per-file progress** and **per-file download speed** in the file drawer; the **Open** button appears **only after a file completes**.
  - Batch HTTP downloads apply browser UA, retry/timeout policies, and per-server concurrency limits. The task list includes `All` / `Downloading` / `Completed` / `Failed` filters with per-task and multi-select batch retry, and strict selection-only batch deletion.

### 4. Document Preview & Built-in WebDAV
- **Online Office**: Built-in browser preview and editing for PDF, spreadsheets, Office documents, Markdown, and source code, with optional `OnlyOffice DocumentServer` integration.
- **Built-in WebDAV**: Dedicated dual-stack WebDAV listener with Basic Auth, configurable root directory, read-only mode, and startup `OPTIONS` health verification.

### 5. Multi-Account Isolation & Security Model
- **Directory Sandboxing & Roles**: Supports `admin`, read-write `user`, and `readonly` accounts with per-user `root_dir` confinement. Non-admin users are strictly scoped to their assigned directory across filesystem APIs, search, archives, offline downloads, HLS sessions, and OnlyOffice callbacks, with symlink escape filtering and host path redaction.
- **Read-Only Enforcement**: Read-only accounts are blocked from write operations and offline downloads across both UI (all offline download controls hidden) and API (`403` on all `/api/v1/downloads/*` endpoints).
- **Authentication & Request Hardening**:
  - `Argon2id` password hashing; `HS256` JWT stored in `HttpOnly` + `SameSite=Lax` cookies with password-hash fingerprint binding so changing a password immediately revokes prior sessions.
  - Domain-separated HMAC-SHA256 signatures with constant-time verification for share links and direct download tickets.
  - Public IP/DNS validation and safe validated redirects on external subtitle fetches (blocking loopback, private, and metadata SSRF targets); OnlyOffice callback download URLs pinned to the configured `office.server_url` origin.
  - Security middleware blocking double-encoded traversal and sensitive path probes, attaching `X-Content-Type-Options`, `X-Frame-Options`, `Referrer-Policy`, and `Permissions-Policy` headers.

### 6. Interface & Theming
- Responsive layouts for desktop, tablet, and mobile viewports; UI localization in `zh-cn`, `zh-tw`, and `en`.
- Four built-in theme presets (`liquid_glass`, `sky_bloom`, `obsidian_pulse`, `mist_veil`) with matching dynamic SVG web icons; fixed role-based avatars distinguishing admins from standard users.

## Architecture

```text
korafs/
├── crates/
│   ├── korafs-core        # Config, SQLite migrations, path sandbox, HTTP Range streaming
│   ├── korafs-auth        # Argon2id, HS256 JWT auth, user management, HMAC signing
│   ├── korafs-fs          # File ops, search, direct/chunked upload, 7z archives, streaming ZIP, WebDAV
│   ├── korafs-media       # ffprobe, playback decision, HW-accelerated HLS, thumbnails, subtitles
│   ├── korafs-office      # Optional OnlyOffice integration & signed callbacks
│   ├── korafs-downloader  # qBittorrent / aria2 / Transmission / Native Xunlei hub & auto-provisioning
│   └── korafs-server      # Axum dual-stack router, security middleware, Xunlei loopback proxy, embedded SPA, CLI
├── web/                   # Svelte 5 + Vite frontend source
├── deploy/                # Dockerfile, docker-compose.yml, systemd unit, dual-stack Nginx sample
├── docs/                  # Production security deployment checklist (SECURITY_DEPLOYMENT.md)
└── config.example.yaml    # Full configuration reference
```

## Quick Start

### Prerequisites
- Build toolchain: Rust (Edition 2024), Node.js 20+
- Optional runtime binaries: `ffmpeg`, `ffprobe` (media probing, thumbnails, HLS transcoding), `7z` (archive listing/extract/compress)
- Optional host downloaders (not installed by default; install on demand): `qbittorrent-nox`, `aria2c`, `transmission-daemon`, Native Xunlei (`xlp`)

### Build from Source

```bash
# 1. Build frontend assets (embedded into the backend binary via rust-embed)
cd web
npm install
npm run build
cd ..

# 2. Build release binary
cargo build --release -p korafs-server
```

The compiled single binary is output to `target/release/korafs`.

### Run

If the specified config file does not exist on first start, KoraFS initializes a default configuration bound to `127.0.0.1:8080` with all downloaders disabled by default, randomly generated secrets, and an initial admin password:

```bash
# Loopback-only (recommended behind an HTTPS dual-stack reverse proxy such as Nginx or Caddy)
./target/release/korafs --config config.yaml

# Public native dual-stack (IPv4 + IPv6) listener on a custom port and root directory
./target/release/korafs --config config.yaml --public -p 9999 -d /mnt/data

# Set or reset admin credentials on startup
./target/release/korafs --config config.yaml -u admin -P 'YourStrongPassword123'
```

CLI flags:

| Flag | Description |
| --- | --- |
| `-c, --config <PATH>` | Path to YAML config file (default `config.yaml`) |
| `--public` | Bind native dual-stack on all interfaces (`[::]` + `IPV6_V6ONLY=0`); defaults to loopback `127.0.0.1` |
| `-p, --port <PORT>` | Override listening port |
| `-l, --listen <ADDR>` | Override full listen address (e.g. `[::]:9999` or `127.0.0.1:8080`) |
| `-d, --dir <PATH>` | Override default root mount directory |
| `-u, --username <USER>` | Set administrator username and start |
| `-P, --password <PASS>` | Set administrator password |
| `--init-admin <USER:PASS>` | Initialize administrator account and exit |
| `--uninstall` | Cleanly uninstall KoraFS only (preserves installed downloaders & user storage files) |
| `--uninstall-all` | Cleanly uninstall KoraFS and all 4 downloaders with zero residue (preserves user storage files) |
| `--with-downloaders` | Combine with `--uninstall` to also uninstall all 4 downloaders |
| `-y, --yes` | Skip interactive confirmation prompt when uninstalling |

### Docker & systemd
- Container templates are provided in `deploy/Dockerfile` and `deploy/docker-compose.yml` (no downloaders pre-installed in the default image).
- Linux service and dual-stack reverse proxy templates are provided in `deploy/korafs.service` and `deploy/nginx.conf`.
- Review [docs/SECURITY_DEPLOYMENT.md](./docs/SECURITY_DEPLOYMENT.md) before deploying to production.

## Verification & Testing

```bash
# Strict static analysis (zero warnings)
cargo clippy --workspace --all-targets -- -D warnings

# Run workspace unit tests (sandbox, JWT/HMAC, SSRF, downloader scope, security middleware)
cargo test --workspace
```

## Open Source Acknowledgments

KoraFS is built on and integrates with the following open-source projects:

- **Backend & Runtime**: [Rust](https://www.rust-lang.org/), [Tokio](https://tokio.rs/), [Axum](https://github.com/tokio-rs/axum), [Tower-HTTP](https://github.com/tower-rs/tower-http), [SQLx](https://github.com/launchbadge/sqlx), [SQLite](https://www.sqlite.org/), [Argon2 (RustCrypto)](https://github.com/RustCrypto/password-hashes), [jsonwebtoken](https://github.com/Keats/jsonwebtoken), [rust-embed](https://github.com/pyrossh/rust-embed), [reqwest](https://github.com/seanmonstar/reqwest), [DashMap](https://github.com/xacrimon/dashmap)
- **Frontend & Media/Document Rendering**: [Svelte](https://svelte.dev/), [Vite](https://vite.dev/), [Tailwind CSS](https://tailwindcss.com/), [ArtPlayer](https://github.com/zhw2590582/ArtPlayer), [hls.js](https://github.com/video-dev/hls.js), [PDF.js](https://mozilla.github.io/pdf.js/), [JSZip](https://stuk.github.io/jszip/), [read-excel-file](https://gitlab.com/catamphetamine/read-excel-file)
- **External Tools & Ecosystem Integrations**: [FFmpeg / FFprobe](https://ffmpeg.org/), [7-Zip](https://www.7-zip.org/), [qBittorrent](https://www.qbittorrent.org/), [aria2](https://aria2.github.io/), [Transmission](https://transmissionbt.com/), [ONLYOFFICE DocumentServer](https://www.onlyoffice.com/)

## License

Licensed under the [MIT License](./LICENSE).
