<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/brand/nusadisk-banner-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="assets/brand/nusadisk-banner-light.svg">
  <img alt="NusaDisk — Virtual Disk Terenkripsi Berbasis Telegram" src="assets/brand/nusadisk-banner-dark.svg" width="100%">
</picture>

<p align="center">
  <a href="README.md">English</a> · <strong>Bahasa Indonesia</strong>
</p>

# NusaDisk — Penyimpanan Cloud Telegram Terenkripsi untuk Windows dan Linux

NusaDisk adalah aplikasi desktop native dan open source untuk Windows dan Linux yang mengubah **1 Private Channel Telegram** menjadi penyimpanan cloud terenkripsi untuk foto, video, file ISO, dan arsip berukuran besar. File dienkripsi di PC Anda sebelum diunggah, lalu bisa dibuka lewat aplikasi atau sebagai drive virtual di Windows Explorer atau pengelola file Linux. Dibuat dengan Rust dan `gpui-kit`, tanpa Electron atau WebView.

[**Unduh**](https://github.com/ridhansholeh/NusaDisk/releases/latest) · [Panduan singkat](#panduan-setup-singkat) · [Keamanan](SECURITY.md)

| Mode gelap, galeri | Mode terang, daftar file |
| :--- | :--- |
| ![Galeri foto NusaDisk dengan thumbnail terenkripsi, mode gelap](docs/images/gallery-dark.png) | ![Daftar file NusaDisk dengan ukuran dan aksi, mode terang](docs/images/files-light.png) |

<sub>Vault demo offline. Aplikasi tersedia dalam bahasa Indonesia dan Inggris.</sub>

> **Peringatan Penting**: Penggunaan Telegram sebagai penyimpanan arsip berada di area abu-abu terhadap Terms of Service (ToS) Telegram. Trafik yang terlalu agresif berisiko memicu pembatasan atau pemblokiran akun. **Jangan gunakan akun Telegram utama**, dan selalu terapkan prinsip backup **3-2-1** (jangan jadikan Telegram satu-satunya salinan data penting).

---

## Fitur Utama

- **Enkripsi Client-Side Wajib (`NDKB` v1)**: XChaCha20-Poly1305 dengan blok seekable tepat **1 MiB** (sejajar dengan MTProto `upload.getFile`), Argon2id KDF (64 MiB), *per-blob DEK* berbasis BLAKE3, serta Recovery Key Base32 dengan checksum.
- **Zero-Plaintext & Tanpa Enkripsi Ulang saat Ganti Passphrase**: Root Key dibungkus KEK sehingga penggantian Master Passphrase cukup me-*rewrap* kunci dalam milidetik.
- **Drive Virtual**: Berbasis [WinFsp](https://winfsp.dev/) di Windows dan FUSE di Linux. Buat folder serta edit, ganti nama, pindahkan, atau hapus file langsung dari pengelola file dan aplikasi Anda, atau nyalakan mode hanya baca. Item yang dihapus dan 5 versi lama terakhir dari file yang diedit masuk ke Sampah NusaDisk. File baru yang disalin ke drive dienkripsi di komputer lalu diunggah otomatis, juga bila ukurannya melebihi sisa disk; mengedit file yang sudah diunggah hanya mengunggah ulang bagian yang berubah. Browse folder instan dari SQLite lokal tanpa request jaringan, dilengkapi **LRU Disk Cache terenkripsi** (default `5 GiB`) dan *sequential read-ahead prefetcher*.
- **Dual Storage Layout**: File `> 32 MiB` dipecah per chunk (maks `1 GiB`), sementara ribuan foto/file kecil `≤ 32 MiB` digabung otomatis ke **Packfile** (`256–512 MiB`) agar aman dari `FLOOD_WAIT`.
- **Galeri Thumbnail WebP Terenkripsi**: Thumbnail foto dibuat langsung di Rust; thumbnail video menggunakan sidecar **`ffmpeg` (build LGPL minimal)** yang sudah di-bundle otomatis di setiap paket rilis.
- **Upload Paralel Multi-Koneksi Zero-Gzip**: Pool koneksi MTProto paralel (default `4`, bisa diatur `1–6`) tanpa overhead Gzip pada payload terenkripsi, plus *resumable part-level* dan telemetri kecepatan live (`MiB/s`).
- **Bot Worker Pool (Opsional, 1–8 Bot)**: Tambahkan bot admin *readonly* via MTProto untuk mempercepat unduhan paralel dan merotasi beban `FLOOD_WAIT`.
- **Pemulihan Penuh (Disaster Recovery)**: Snapshot SQLite (`zstd` + terenkripsi) di-pin sebagai `NUSADISK_INDEX_v1` (`NUSADISK_INDEX_v2` bila sync aktif) di Private Channel agar seluruh struktur folder & thumbnail bisa dipulihkan di PC baru.
- **Sync Beberapa Perangkat (Opsional)**: Mulai `v0.3.0`, satu vault bisa dipakai di beberapa komputer dengan akun Telegram yang sama. Perubahan dikirim terenkripsi lewat Private Channel yang sama, tanpa server tambahan. Bila file yang sama diedit di dua komputer, yang terakhir dipakai dan versi satunya masuk ke Sampah. Perbarui NusaDisk di semua komputer sebelum menyalakannya di **Pengaturan → Keamanan**; sync tidak bisa dimatikan lagi untuk vault itu.
- **Backup Folder Otomatis**: Mulai `v0.3.0`, pilih folder di **Pengaturan → Backup**. Selama vault terbuka, NusaDisk memeriksanya setiap 15 menit dan mengunggah file yang baru atau berubah; file besar yang terus berubah, misalnya disk VM, diunggah paling cepat setiap beberapa jam. File yang berubah menggantikan salinannya di vault, hingga 5 versi lamanya tersimpan di Riwayat Versi, dan file yang dihapus di komputer tetap ada di vault.
- **Pembaruan Otomatis Terverifikasi**: Cek pembaruan via GitHub Releases dengan verifikasi kriptografis **Minisign (Ed25519) + SHA-256**, mendukung paket **Installer**, **Portable**, dan **AppImage** dengan guard pause transfer & pelepasan drive.
- **Tema Warm Amber / Gold & System Tray**: Mendukung mode Gelap/Terang, i18n **`id` / `en`**, serta minimize ke system tray.

---

## Instalasi Windows

Unduh rilis terbaru dari halaman [Releases](https://github.com/ridhansholeh/NusaDisk/releases/latest) (`<versi>` adalah nomor rilis, misalnya `v0.2.0`):

### Opsi 1 — Installer (Direkomendasikan)
1. Unduh `NusaDisk-<versi>-windows-x64-setup.exe`.
2. Jalankan installer (default **per-user** di `%LOCALAPPDATA%\Programs\NusaDisk` — bebas UAC saat auto-update).
3. `ffmpeg.exe` (LGPL) otomatis terpasang bersama NusaDisk untuk thumbnail video dan pemutar di dalam aplikasi.
4. Jika driver **WinFsp** belum terdeteksi di PC Anda atau versinya di bawah 2.2, installer akan menawarkan opsi untuk mengunduh & memasang MSI resmi WinFsp secara opsional.

### Opsi 2 — Portable ZIP
1. Unduh `NusaDisk-<versi>-windows-x64-portable.zip`.
2. Ekstrak ke folder pilihan Anda (sudah mencakup `nusadisk.exe`, `ffmpeg.exe` LGPL, dan file lisensi).
3. Jalankan `nusadisk.exe`. Untuk mengaktifkan drive virtual `Z:\`, pasang driver [WinFsp](https://winfsp.dev/rel/) versi 2.2 atau lebih baru; versi sebelumnya punya celah keamanan.

## Instalasi Linux

Versi Linux dibagikan sebagai satu AppImage, mulai `v0.2.0`.

1. Unduh `NusaDisk-<versi>-linux-x64.AppImage` ke folder milik Anda, misalnya `~/Applications`.
2. Beri izin jalan, lalu jalankan:

   ```bash
   chmod +x NusaDisk-*-linux-x64.AppImage
   ./NusaDisk-*-linux-x64.AppImage
   ```

3. Untuk menambahkan NusaDisk ke menu aplikasi, pakai tombolnya di **Pengaturan**. Pembaruan mengganti file itu di tempatnya dan mempertahankan namanya.

Yang dibutuhkan:

- x86_64 dengan glibc 2.35 atau lebih baru (Ubuntu 22.04, Debian 12, Fedora 36, atau sesudahnya)
- Driver Vulkan, serta `libxkbcommon-x11` yang sudah ada di GNOME dan KDE
- Paket `fuse3`, untuk AppImage itu sendiri dan drive virtual
- Layanan Secret Service yang aktif, seperti GNOME Keyring, KWallet, atau KeePassXC. NusaDisk tidak pernah menyimpan sesi Telegram tanpa enkripsi, jadi login ditolak bila layanan ini tidak ada
- Di GNOME, [ekstensi AppIndicator](https://extensions.gnome.org/extension/615/appindicator-support/) untuk ikon tray. Tanpa tray, menutup jendela berarti keluar dari NusaDisk

Perbedaan dari Windows:

- Drive muncul di `~/NusaDisk`, bukan sebagai huruf drive, dan hanya bisa dibuka oleh pengguna Anda. Selama drive tidak terpasang, folder itu dikunci supaya tidak ada file yang tersimpan di sana tanpa enkripsi.
- Pengelola file menampilkan ikon biasa untuk file di drive. Membuat thumbnail berarti mengunduh seluruh file dan menyimpan gambar kecilnya di PC tanpa enkripsi. Thumbnail di dalam NusaDisk tetap tampil.
- Nama file tampil apa adanya, termasuk `:` dan `?`. Dua nama yang hanya berbeda huruf besar-kecil tidak bisa berada di folder yang sama.
- `chmod` dan `chown` diterima tetapi tidak disimpan. Symlink, hard link, dan atribut tambahan tidak didukung.
- Bila ada tray, menutup jendela meminimalkannya, bukan menyembunyikannya.

---

## Verifikasi Checksum & Tanda Tangan Minisign (Opsional)

Unduh dulu `SHA256SUMS.txt` dan `SHA256SUMS.txt.minisig` ke folder yang sama.

```powershell
# Verifikasi tanda tangan Minisign pada daftar checksum
minisign -Vm SHA256SUMS.txt -P RWRFP++Y4LcPbMnhOnKK6XIm87kTspjh8DF4mopbqmbLcnuHtJIN3NuQ

# Cocokkan hash SHA-256 installer/zip
Get-FileHash NusaDisk-v*-windows-x64-setup.exe -Algorithm SHA256
```

Di Linux, jalankan perintah `minisign` yang sama, lalu:

```bash
sha256sum --check --ignore-missing SHA256SUMS.txt
```

---

## Panduan Setup Singkat

1. **Dapatkan `api_id` & `api_hash`**: Masuk ke [my.telegram.org](https://my.telegram.org) memakai akun Telegram sekunder, lalu buat aplikasi baru di menu *API development tools*.
2. **Onboarding NusaDisk**: Pilih bahasa → login Telegram (**Kode QR** atau **Nomor HP** + OTP/2FA) → buat/pilih **1 Private Channel** → buat **Master Passphrase** (min. 8 karakter) → **simpan Recovery Key** di tempat aman offline.
3. **Bot Worker Pool (Opsional)**: Buat 1–8 bot di `@BotFather`, masukkan ke Private Channel yang sama sebagai **admin hanya-baca**, lalu tambahkan tokennya di **Pengaturan → Bot Pool**.
4. **Mount Drive Virtual**: Klik tombol **Pasang Drive** di sidebar kiri untuk mengakses arsip di `Z:\` (atau huruf drive pilihan Anda), atau di `~/NusaDisk` pada Linux.

---

## Arsitektur Workspace (7 Crates)

| Crate | Package | Peran |
| :--- | :--- | :--- |
| `crates/core` | `nusadisk-core` | Tokio runtime terisolasi, MTProto (`grammers`), kripto `NDKB` v1, packfile, SQLite WAL, thumbnail WebP, DPAPI / Secret Service, auto-updater Minisign |
| `crates/vfs` | `nusadisk-vfs` | Mount drive virtual berbasis `winfsp` (Windows) dan FUSE (Linux), LRU disk cache terenkripsi, sequential read-ahead prefetcher |
| `crates/shared` | `nusadisk-shared` | Tema **Warm Amber / Gold** (Dark & Light), i18n (`id` default, `en`), format helper |
| `crates/explorer` | `nusadisk-explorer` | Folder Tree, DataTable / Galeri Thumbnail, Breadcrumb, native picker |
| `crates/transfers` | `nusadisk-transfers` | Antrean transfer resumable, kontrol jeda/lanjut/batal, telemetri kecepatan & `FLOOD_WAIT` |
| `crates/settings` | `nusadisk-settings` | Onboarding Wizard, Unlock Screen, Pengaturan bertab, Bot Pool, Keamanan & Pembaruan |
| `crates/app` | `nusadisk` | Shell desktop GPUI, `Root` tunggal, System Tray, bridge Tokio ↔ GPUI |

---

## Build dari Source (Windows)

Prasyarat:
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

## Build dari Source (Linux)

Pasang Rust stable toolchain dan paket berikut (nama paket Ubuntu dan Debian):

```bash
sudo apt install gcc g++ clang pkg-config libfontconfig-dev libwayland-dev \
  libxkbcommon-x11-dev libx11-xcb-dev libasound2-dev libvulkan1 fuse3
cargo build --release -p nusadisk
```

`scripts/build-appimage.sh` membungkus hasilnya menjadi AppImage.

> Untuk mengaktifkan verifikasi auto-updater saat build rilis sendiri, set env `NUSADISK_UPDATE_PUBKEY` ke public key Minisign Anda. Lihat `scripts/generate-signing-key.ps1` untuk membuat keypair lokal.

---

## Keamanan & Pelaporan Kerentanan

Silakan baca [SECURITY.md](SECURITY.md) sebelum melaporkan celah keamanan. Kontribusi sangat diterima — lihat [CONTRIBUTING.md](CONTRIBUTING.md).

## Lisensi & Pihak Ketiga

Dual-licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. Pemberitahuan lisensi komponen pihak ketiga (termasuk **`ffmpeg` LGPL** dan **WinFsp**) tersedia di [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
