# Pemberitahuan Komponen Pihak Ketiga / Third-Party Notices

NusaDisk sendiri dilisensikan secara ganda di bawah **`MIT OR Apache-2.0`**. Paket rilis biner Windows juga menggunakan atau menyertakan komponen pihak ketiga berikut:

## 1. FFmpeg (`ffmpeg.exe` — Build LGPL Minimal, Sidecar Terpisah)

- **Penggunaan**: Dipanggil sebagai proses *sidecar* terpisah (`ffmpeg.exe`) untuk mengekstrak 1 frame thumbnail video. NusaDisk **tidak** melakukan *static-linking* terhadap library FFmpeg.
- **Lisensi**: GNU Lesser General Public License v2.1 atau lebih baru (**LGPL-2.1+**). Salinan teks lisensi disertakan sebagai `FFMPEG-LICENSE.txt` dalam paket Installer dan Portable.
- **Sumber Build**: [BtbN/FFmpeg-Builds](https://github.com/BtbN/FFmpeg-Builds) varian **`win64-lgpl`** (tanpa komponen GPL seperti `libx264`/`libx265`).
- **Source Code FFmpeg**: [https://ffmpeg.org/download.html](https://ffmpeg.org/download.html)
- **Penggantian Sidecar**: Anda bebas mengganti file `ffmpeg.exe` di sebelah `nusadisk.exe` dengan build FFmpeg lain yang kompatibel.

## 2. WinFsp (Driver Kernel Windows — Tidak Di-bundle Langsung)

- **Penggunaan**: Driver filesystem user-mode untuk memasang drive virtual `readonly` (`Z:\`) di Windows. NusaDisk menggunakan `winfsp-x64.dll` secara *delay-load*.
- **Lisensi**: GPLv3 dengan pengecualian FLOSS (*FLOSS License Exception*).
- **Sumber Resmi**: [https://winfsp.dev/](https://winfsp.dev/) / [https://github.com/winfsp/winfsp](https://github.com/winfsp/winfsp).
- Installer NusaDisk hanya menawarkan opsi mengunduh dan menjalankan MSI resmi dari rilis GitHub `winfsp/winfsp` atas persetujuan pengguna.

## 3. Dependensi Rust Utama

Daftar lengkap dependensi crate Rust beserta versinya tercatat di `Cargo.lock`:

- `gpui-kit` / `gpui` (Apache-2.0)
- `grammers-*` (MIT / Apache-2.0)
- `winfsp` Rust bindings (GPL-3.0 / MIT — dynamic delay-load ke runtime WinFsp)
- `chacha20poly1305`, `argon2`, `blake2`, `blake3`, `sha2`, `ring`, `zeroize` (MIT / Apache-2.0 / ISC)
- `reqwest`, `rustls`, `tokio`, `serde`, `semver`, `chrono`, `rusqlite`, `zstd`, `image`, `tray-icon`, `rfd` (MIT / Apache-2.0 / BSD)
