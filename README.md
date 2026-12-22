<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/brand/nusadisk-banner-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="assets/brand/nusadisk-banner-light.svg">
  <img alt="NusaDisk — Virtual Disk Terenkripsi Berbasis Telegram" src="assets/brand/nusadisk-banner-dark.svg" width="100%">
</picture>

# NusaDisk

**Virtual Disk Terenkripsi Berbasis Telegram**  
*Encrypted Virtual Disk Backed by Telegram*

NusaDisk adalah aplikasi desktop native Windows (100% Pure Rust + `gpui-kit`) yang mengubah **1 Private Channel Telegram** menjadi drive arsip dingin (*cold archive*) terenkripsi untuk foto, video, dan file ISO.

> **Peringatan Penting / Disclaimer**: Penggunaan Telegram sebagai penyimpanan arsip berada di area abu-abu terhadap Terms of Service (ToS) Telegram. Trafik yang terlalu agresif berisiko memicu pembatasan atau pemblokiran akun. **Jangan gunakan akun Telegram utama**, dan selalu terapkan prinsip backup **3-2-1** (jangan jadikan Telegram satu-satunya salinan data penting).

## Arsitektur Workspace (7 Crates)

| Crate | Package | Peran |
| :--- | :--- | :--- |
| `crates/core` | `nusadisk-core` | Tokio runtime terisolasi, MTProto (`grammers`), kripto `NDKB` v1, packfile, SQLite WAL, thumbnail WebP, DPAPI |
| `crates/vfs` | `nusadisk-vfs` | Mount drive Windows `readonly` berbasis `winfsp`, LRU disk cache, sequential read-ahead prefetcher |
| `crates/shared` | `nusadisk-shared` | Tema **Warm Amber / Gold** (Dark & Light), i18n (`id` default, `en` siap), format helper |
| `crates/explorer` | `nusadisk-explorer` | Folder Tree, DataTable / Galeri Thumbnail, Breadcrumb, native picker |
| `crates/transfers` | `nusadisk-transfers` | Antrean transfer resumable, kontrol jeda/lanjut/batal, indikator `FLOOD_WAIT` |
| `crates/settings` | `nusadisk-settings` | Onboarding Wizard, Unlock Screen, Pengaturan, Bot Worker Pool |
| `crates/app` | `nusadisk` | Shell desktop GPUI, `Root` tunggal, System Tray, bridge Tokio ↔ GPUI |

## Prasyarat Pengembangan (Windows)

- Rust toolchain (`rustc` & `cargo` dengan dukungan edition 2024)
- Driver [WinFsp](https://winfsp.dev/) (untuk fitur Virtual Drive pada Fase 3)
- *(Opsional untuk rilis/video thumbnail)* Sidecar `ffmpeg.exe` (build **LGPL minimal**, bukan GPL) di folder `sidecars/`

## Menjalankan & Memverifikasi

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run -p nusadisk
```

## Aset Brand (`assets/brand/`)

Identitas visual **Origami Vault** (*Nusantara Geometric Monogram* — cincin platter + celah kunci *keyway* + monogram `N` lipatan diagonal) beraksen **Warm Amber / Gold**:

- `nusadisk-icon.svg` / `nusadisk-icon-16.svg` — Master App Icon (squircle) & versi *optical* `16×16`
- `nusadisk.ico` / `nusadisk-256.png` — Ikon Windows multi-ukuran (`16, 24, 32, 48, 64, 256 px`), tertanam di `nusadisk.exe`
- `nusadisk-mark-dark.svg` / `nusadisk-mark-light.svg` / `nusadisk-mark-mono.svg` — Logo mark tanpa latar untuk UI & dokumentasi
- `nusadisk-tray-default.svg` / `mounted` / `syncing` / `light` — Ikon System Tray `16×16`
- `nusadisk-banner-dark.svg` / `nusadisk-banner-light.svg` — Header README & social preview

## Lisensi

Dual-licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
