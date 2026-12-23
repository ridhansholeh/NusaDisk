# Changelog

Seluruh perubahan penting pada **NusaDisk** didokumentasikan di file ini.

## [0.1.0] — 2026-12-23

Rilis publik perdana NusaDisk untuk Windows (64-bit).

### Ditambahkan
- Workspace 7 crate Pure Rust (`gpui-kit`, `grammers`, `winfsp`, SQLite WAL).
- Enkripsi client-side seekable **`NDKB` v1** (XChaCha20-Poly1305 blok 1 MiB, Argon2id 64 MiB, BLAKE3 KDF, Recovery Key Base32).
- Onboarding Wizard lengkap (login Telegram via **Kode QR** / **Nomor HP** + OTP/2FA, pemilihan/pembuatan Private Channel dengan avatar **Origami Vault**, Master Passphrase, Recovery Key).
- Explorer & Galeri Thumbnail WebP terenkripsi, Packfile container (`≤ 32 MiB`), deduplikasi BLAKE3, dan Disaster Recovery snapshot ter-*pin* (`NUSADISK_INDEX_v1`).
- Virtual Drive Windows `readonly` berbasis **WinFsp**, **LRU Disk Cache terenkripsi** (default `5 GiB`), dan *sequential read-ahead prefetcher*.
- **Bot Worker Pool** (1–8 bot admin *readonly* via MTProto + Windows DPAPI).
- Upload paralel multi-koneksi zero-gzip (default `4`, configurable `1–6`), streaming packfile, resume part-level, dan telemetri kecepatan live (`MiB/s`).
- System Tray Windows (`tray-icon`) dengan dukungan minimize-to-tray dan auto-start opsional.
- Tab **Keamanan**: fitur **Ganti Master Passphrase** (*re-wrap* Root Key tanpa enkripsi ulang), **Lihat / Ekspor Recovery Key** dengan verifikasi passphrase, dan pemformatan waktu lokal ramah pengguna.
- **Auto-Updater Terverifikasi**: cek rilis GitHub Releases, verifikasi tanda tangan **Minisign (Ed25519) + SHA-256**, mendukung mode **Installer (Inno Setup per-user)** dan **Portable ZIP**, dengan guard pause transfer & unmount WinFsp.
- Tampilan versi aplikasi di pojok kanan bawah StatusBar dan pembersihan tombol uji internal (`Uji Engine`).
- Sidecar `ffmpeg.exe` (build LGPL minimal) otomatis di-bundle pada paket rilis Installer & Portable.
- CI/CD GitHub Actions (`ci.yml` & `release.yml`), dokumentasi bilingual (`README.md` ID & `README.en.md` EN), `CONTRIBUTING.md`, `SECURITY.md`, dan `THIRD_PARTY_NOTICES.md`.
