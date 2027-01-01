<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/brand/nusadisk-banner-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="assets/brand/nusadisk-banner-light.svg">
  <img alt="NusaDisk — Encrypted Virtual Disk Backed by Telegram" src="assets/brand/nusadisk-banner-dark.svg" width="100%">
</picture>

<p align="center">
  <strong>English</strong> · <a href="README.id.md">Bahasa Indonesia</a>
</p>

# NusaDisk — Encrypted Telegram Cloud Storage for Windows and Linux

NusaDisk is a native, open-source desktop app for Windows and Linux that turns **one private Telegram channel** into encrypted cloud storage for photos, videos, ISO images, and large archives. Files are encrypted on your PC before upload, and you can browse them in the app or as a virtual drive in Windows Explorer or your Linux file manager. It is written in Rust with `gpui-kit`, without Electron or a WebView.

[**Download**](https://github.com/ridhansholeh/NusaDisk/releases/latest) · [Quick setup](#quick-setup) · [Security](SECURITY.md)

| Dark mode, gallery | Light mode, file list |
| :--- | :--- |
| ![NusaDisk photo gallery with encrypted thumbnails, dark mode](docs/images/gallery-dark.png) | ![NusaDisk file list with sizes and actions, light mode](docs/images/files-light.png) |

<sub>Offline demo vault.</sub>

> **Important Disclaimer**: Using Telegram as cold archive storage operates in a grey area of Telegram's Terms of Service (ToS). Aggressive traffic may trigger account limits or bans. **Do not use your primary Telegram account**, and always follow the **3-2-1 backup rule** (never rely on Telegram as the sole copy of important data).

---

## Key Features

- **Mandatory Client-Side Encryption (`NDKB` v1)**: XChaCha20-Poly1305 with exact **1 MiB** seekable ciphertext blocks (aligned with MTProto `upload.getFile`), Argon2id KDF (64 MiB), BLAKE3 per-blob DEKs, and a checksummed Base32 Recovery Key.
- **Zero-Plaintext & Instant Passphrase Rotation**: A random Root Key is wrapped by your KEK, so changing your Master Passphrase only re-wraps the key without re-encrypting uploaded archives.
- **Virtual Drive**: Native integration through [WinFsp](https://winfsp.dev/) on Windows and FUSE on Linux. Create folders and edit, rename, move, or delete files straight from your file manager and apps, or switch on read-only mode. Deleted items and the last 5 old versions of an edited file go to the NusaDisk Trash. New files copied to the drive are encrypted locally and upload automatically, even when they are larger than the free space on your PC; editing an uploaded file re-uploads only the parts that changed. Directory metadata is served 100% from local SQLite (no network calls while browsing), backed by an **encrypted LRU disk cache** (default `5 GiB`) and sequential read-ahead prefetching.
- **Dual Storage Layout**: Files `> 32 MiB` are chunked (up to `1 GiB` per blob), while small files `≤ 32 MiB` are packed into **Packfiles** (`256–512 MiB`) to prevent `FLOOD_WAIT` throttling.
- **Encrypted WebP Thumbnail Gallery**: Photo thumbnails are generated in pure Rust; video thumbnails use a bundled **`ffmpeg` (minimal LGPL build)** sidecar included automatically in every release package.
- **Zero-Gzip Multi-Connection Parallel Uploads**: Configurable MTProto upload pool (default `4`, range `1–6`) with zero wasted gzip compression on encrypted payloads, part-level resume checkpoints, and live speed telemetry (`MiB/s`).
- **Optional Bot Worker Pool (1–8 Bots)**: Add read-only admin bots via MTProto to parallelize downloads and rotate around `FLOOD_WAIT`.
- **Full Disaster Recovery**: Compressed, encrypted SQLite index snapshots are pinned as `NUSADISK_INDEX_v1` (`NUSADISK_INDEX_v2` when sync is on) in your private channel so you can restore your vault on a fresh PC.
- **Sync Between Devices (Optional)**: Starting with `v0.3.0`, use one vault on several computers with the same Telegram account. Encrypted changes travel through the same private channel, with no extra server. If a file is edited on two computers, the last edit wins and the other version goes to Trash. Update NusaDisk on every computer before you turn it on in **Settings → Security**; it cannot be turned off again for that vault.
- **Automatic Folder Backup**: Starting with `v0.3.0`, choose folders in **Settings → Backup**. While the vault is unlocked, NusaDisk checks them every 15 minutes and uploads new or changed files; a large file that keeps changing, such as a VM disk, is uploaded at most once every few hours. A changed file replaces its copy in the vault, up to 5 earlier versions stay in Version History, and files deleted on the computer stay in the vault.
- **Cryptographically Verified Auto-Updater**: Checks GitHub Releases with **Minisign (Ed25519) + SHA-256** verification, supporting the **Installer**, **Portable**, and **AppImage** packages with safe transfer-pause and drive unmount guards.
- **Warm Amber / Gold Theme & System Tray**: Dark & Light themes, full **`id` / `en`** localization, and system tray background operation.

---

## Windows Installation

Download the latest release from the [Releases](https://github.com/ridhansholeh/NusaDisk/releases/latest) page (`<version>` is the release number, such as `v0.2.0`):

### Option 1 — Installer (Recommended)
1. Download `NusaDisk-<version>-windows-x64-setup.exe`.
2. Run the installer (defaults to **per-user** at `%LOCALAPPDATA%\Programs\NusaDisk` — no UAC prompt on auto-update).
3. LGPL `ffmpeg.exe` is bundled automatically for video thumbnails and in-app playback.
4. If the **WinFsp** driver is missing or older than 2.2, the installer offers an optional checkbox to download and launch the official WinFsp MSI.

### Option 2 — Portable ZIP
1. Download `NusaDisk-<version>-windows-x64-portable.zip`.
2. Extract to any folder (includes `nusadisk.exe`, LGPL `ffmpeg.exe`, and license notices).
3. Launch `nusadisk.exe`. Install [WinFsp](https://winfsp.dev/rel/) 2.2 or newer to enable mounting `Z:\`; older versions have known security vulnerabilities.

## Linux Installation

The Linux build ships as one AppImage, starting with `v0.2.0`.

1. Download `NusaDisk-<version>-linux-x64.AppImage` to a folder you own, such as `~/Applications`.
2. Make it executable and run it:

   ```bash
   chmod +x NusaDisk-*-linux-x64.AppImage
   ./NusaDisk-*-linux-x64.AppImage
   ```

3. To add NusaDisk to your app menu, use the button in **Settings**. Updates replace the file in place and keep its name.

Requirements:

- x86_64 with glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36, or later)
- A Vulkan driver, plus `libxkbcommon-x11`, which GNOME and KDE already include
- The `fuse3` package, for the AppImage itself and the virtual drive
- A running Secret Service, such as GNOME Keyring, KWallet, or KeePassXC. NusaDisk never stores your Telegram session unencrypted, so it refuses to sign in without one
- On GNOME, the [AppIndicator extension](https://extensions.gnome.org/extension/615/appindicator-support/) for the tray icon. Without a tray, closing the window quits NusaDisk

Differences from Windows:

- The drive appears at `~/NusaDisk` instead of a drive letter, and only your user can open it. While it is not mounted, that folder is locked, so nothing can be saved there unencrypted by mistake.
- File managers show plain icons for files on the drive. Making a thumbnail would download the whole file and keep an unencrypted copy of the picture on your PC. Thumbnails inside NusaDisk still work.
- File names show as they are, including `:` and `?`. Two names that differ only in upper and lower case cannot exist in the same folder.
- `chmod` and `chown` are accepted but not saved. Symlinks, hard links, and extended attributes are not supported.
- With a tray, closing the window minimizes it instead of hiding it.

---

## Verify Checksums & Minisign Signature (Optional)

Download `SHA256SUMS.txt` and `SHA256SUMS.txt.minisig` into the same folder first.

```powershell
# Verify Minisign signature on SHA256SUMS.txt
minisign -Vm SHA256SUMS.txt -P RWRFP++Y4LcPbMnhOnKK6XIm87kTspjh8DF4mopbqmbLcnuHtJIN3NuQ

# Verify installer/archive SHA-256 hash
Get-FileHash NusaDisk-v*-windows-x64-setup.exe -Algorithm SHA256
```

On Linux, run the same `minisign` command, then:

```bash
sha256sum --check --ignore-missing SHA256SUMS.txt
```

---

## Quick Setup

1. **Get `api_id` & `api_hash`**: Sign in at [my.telegram.org](https://my.telegram.org) using a secondary Telegram account and create an app under *API development tools*.
2. **Complete Onboarding**: Pick language → sign in via **QR Code** or **Phone Number** (+ OTP/2FA) → create or select **1 Private Channel** → set a **Master Passphrase** (min. 8 characters) → store your **Recovery Key** safely offline.
3. **Bot Worker Pool (Optional)**: Create 1–8 bots with `@BotFather`, add them as read-only admins to the same Private Channel, and register their tokens in **Settings → Bot Pool**.
4. **Mount Virtual Drive**: Click **Mount Drive** in the sidebar to browse and stream your archive from `Z:\` (`~/NusaDisk` on Linux).

---

## Workspace Architecture (7 Crates)

| Crate | Package | Role |
| :--- | :--- | :--- |
| `crates/core` | `nusadisk-core` | Isolated Tokio runtime, MTProto (`grammers`), `NDKB` v1 crypto, packfiles, SQLite WAL, WebP thumbnails, DPAPI / Secret Service, Minisign auto-updater |
| `crates/vfs` | `nusadisk-vfs` | Native virtual drive via `winfsp` (Windows) and FUSE (Linux), encrypted LRU disk cache, sequential read-ahead prefetcher |
| `crates/shared` | `nusadisk-shared` | **Warm Amber / Gold** theme (Dark & Light), i18n (`id` default, `en`), formatting helpers |
| `crates/explorer` | `nusadisk-explorer` | Folder Tree, DataTable / Thumbnail Gallery, Breadcrumb, native picker |
| `crates/transfers` | `nusadisk-transfers` | Resumable transfer queue, pause/resume/cancel controls, speed & `FLOOD_WAIT` telemetry |
| `crates/settings` | `nusadisk-settings` | Onboarding Wizard, Unlock Screen, tabbed Settings, Bot Pool, Security & Updates |
| `crates/app` | `nusadisk` | GPUI desktop shell, single `Root`, System Tray, Tokio ↔ GPUI bridge |

---

## Build from Source (Windows)

Prerequisites:
- Rust stable toolchain (edition 2024)
- Visual Studio Build Tools (C++ workload)
- [WinFsp](https://winfsp.dev/) (driver + SDK)
- LLVM (`LIBCLANG_PATH=C:\Program Files\LLVM\bin`)

```powershell
$env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin"
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release -p nusadisk
```

## Build from Source (Linux)

Install the Rust stable toolchain and these packages (Ubuntu and Debian names):

```bash
sudo apt install gcc g++ clang pkg-config libfontconfig-dev libwayland-dev \
  libxkbcommon-x11-dev libx11-xcb-dev libasound2-dev libvulkan1 fuse3
cargo build --release -p nusadisk
```

`scripts/build-appimage.sh` packages the result as an AppImage.

> To enable signed auto-updates on your own release builds, set `NUSADISK_UPDATE_PUBKEY` to your Minisign public key. See `scripts/generate-signing-key.ps1` to generate a local keypair.

---

## Security & Contributing

Please read [SECURITY.md](SECURITY.md) to report vulnerabilities responsibly and [CONTRIBUTING.md](CONTRIBUTING.md) to contribute.

## License & Third-Party Notices

Dual-licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. Third-party notices (including **LGPL `ffmpeg`** and **WinFsp**) are listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
