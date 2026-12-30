# Pemberitahuan Komponen Pihak Ketiga / Third-Party Notices

NusaDisk sendiri dilisensikan secara ganda di bawah **`MIT OR Apache-2.0`**. Paket rilis biner Windows dan Linux juga menggunakan atau menyertakan komponen pihak ketiga berikut:

## 1. FFmpeg (`ffmpeg.exe` / `ffmpeg` — Build LGPL Minimal, Sidecar Terpisah)

- **Penggunaan**: Dipanggil sebagai proses *sidecar* terpisah untuk mengekstrak 1 frame thumbnail video dan mendekode video/audio saat diputar di pratinjau. NusaDisk **tidak** melakukan *static-linking* terhadap library FFmpeg.
- **Lisensi**: GNU Lesser General Public License v3 atau lebih baru (**LGPL-3.0+**, dibangun dengan `--enable-version3`). Salinan teks lisensi disertakan sebagai `FFMPEG-LICENSE.txt`, beserta GPL-3 yang dirujuknya sebagai `GPL-3.txt`, dalam paket Installer, Portable, dan AppImage (`usr/share/doc/nusadisk`).
- **Build Windows**: Dibangun sendiri dengan [`scripts/build-ffmpeg.sh`](https://github.com/ridhansholeh/NusaDisk/blob/main/scripts/build-ffmpeg.sh), hanya untuk mendekode dan tanpa komponen GPL, dari source code yang tidak diubah: [FFmpeg 9.1](https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz) dan [dav1d 1.6.0](https://downloads.videolan.org/pub/videolan/dav1d/1.6.0/dav1d-1.6.0.tar.xz) (BSD-2-Clause). Teks lisensi dav1d dan runtime mingw-w64 ada di akhir `FFMPEG-LICENSE.txt`.
- **Build Linux**: [BtbN/FFmpeg-Builds](https://github.com/BtbN/FFmpeg-Builds) varian **`linux64-lgpl`** (tanpa komponen GPL seperti `libx264`/`libx265`); source code FFmpeg ada di [https://ffmpeg.org/download.html](https://ffmpeg.org/download.html).
- **Penggantian Sidecar**: Anda bebas mengganti file `ffmpeg.exe` di sebelah `nusadisk.exe` dengan build FFmpeg lain yang kompatibel. Untuk AppImage, ekstrak dengan `--appimage-extract`, ganti `usr/bin/ffmpeg`, lalu jalankan `squashfs-root/AppRun`.

## 2. WinFsp (Driver Kernel Windows — Tidak Di-bundle Langsung)

- **Penggunaan**: Driver filesystem user-mode untuk memasang drive virtual (`Z:\`) di Windows. NusaDisk menggunakan `winfsp-x64.dll` secara *delay-load*.
- **Lisensi**: GPLv3 dengan pengecualian FLOSS (*FLOSS License Exception*).
- **Sumber Resmi**: [https://winfsp.dev/](https://winfsp.dev/) / [https://github.com/winfsp/winfsp](https://github.com/winfsp/winfsp).
- Installer NusaDisk hanya menawarkan opsi mengunduh dan menjalankan MSI resmi dari rilis GitHub `winfsp/winfsp` atas persetujuan pengguna.

## 3. Komponen Khusus Linux

- **Runtime AppImage** ([AppImage/type2-runtime](https://github.com/AppImage/type2-runtime), MIT) berada di awal file AppImage. Runtime ini memuat `libfuse` (LGPL-2.1), `squashfuse` (BSD-2-Clause), `zstd` (BSD-3-Clause), `mimalloc` dan `musl` (MIT), serta `zlib`. Teks lisensinya ada di `usr/share/doc/nusadisk` di dalam AppImage.
- **FUSE** (`fusermount3` dari paket `fuse3`) memakai yang sudah terpasang di sistem pengguna dan tidak ikut dibagikan.

## 4. Dependensi Rust Utama

Daftar lengkap dependensi crate Rust beserta versinya tercatat di `Cargo.lock`:

- `gpui-kit` / `gpui` (Apache-2.0)
- `grammers-*` (MIT / Apache-2.0)
- `winfsp` dan `winfsp-sys` (LGPL-3.0, teksnya di `FFMPEG-LICENSE.txt` dan `GPL-3.txt`) — khusus Windows, *delay-load* ke runtime WinFsp
- `chacha20poly1305`, `argon2`, `blake2`, `blake3`, `sha2`, `ring`, `zeroize` (MIT / Apache-2.0 / ISC)
- `reqwest`, `rustls`, `tokio`, `serde`, `semver`, `chrono`, `rusqlite`, `zstd`, `image`, `tray-icon`, `rfd` (MIT / Apache-2.0 / BSD)
- `hyper`, `hyper-util`, `http-body-util`, `bytes`, `rand` (MIT / Apache-2.0) — server lokal `127.0.0.1` untuk pemutar
- `cpal` (Apache-2.0) — keluaran suara
- `hayro` dan crate `hayro-*`, `vello_cpu` (MIT / Apache-2.0) — perender PDF murni Rust, tanpa DLL tambahan
- Khusus Linux: `fuser`, `oo7`, `ashpd`, `wayland-client`, `wayland-protocols` (MIT), `ksni` (Unlicense), `x11rb`, `rustix`, `async-io` (MIT / Apache-2.0)

## 5. Font dan Tabel Karakter untuk Pratinjau PDF

Data berikut tertanam di dalam program NusaDisk melalui `hayro`:

### Font Foxit dari PDFium

Dipakai sebagai pengganti saat PDF tidak menyertakan font standarnya sendiri.

```text
Copyright 2014 PDFium Authors. All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

   * Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.
   * Redistributions in binary form must reproduce the above
copyright notice, this list of conditions and the following disclaimer
in the documentation and/or other materials provided with the
distribution.
   * Neither the name of Google Inc. nor the names of its
contributors may be used to endorse or promote products derived from
this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

### Adobe CMap Resources

Dipakai untuk membaca teks Tionghoa, Jepang, dan Korea.

```text
Copyright 1990-2023 Adobe. All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

Redistributions of source code must retain the above copyright notice,
this list of conditions and the following disclaimer.

Redistributions in binary form must reproduce the above copyright
notice, this list of conditions and the following disclaimer in the
documentation and/or other materials provided with the distribution.

Neither the name of Adobe nor the names of its contributors may be
used to endorse or promote products derived from this software without
specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```
