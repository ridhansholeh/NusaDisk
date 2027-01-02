# Changelog

Seluruh perubahan penting pada **NusaDisk** didokumentasikan di file ini.

## [Unreleased]

### Ditambahkan

### Diubah

### Diperbaiki

### Keamanan

## [0.3.0] — 2027-01-02

### Ditambahkan
- **Sync Beberapa Perangkat**: Satu vault kini bisa dipakai dan diubah di beberapa komputer dengan akun Telegram yang sama, tanpa server tambahan. Nyalakan di Pengaturan → Keamanan, lalu gabungkan komputer lain dari menu yang sama atau pulihkan vault dari channel-nya. Bila file yang sama diedit di dua komputer, yang terakhir dipakai dan versi satunya masuk ke Sampah. Selama sync aktif, data file yang dihapus permanen baru dihapus dari Telegram setelah 24 jam. **Perbarui NusaDisk di semua komputer sebelum menyalakannya**: versi lama tidak mengenal sync dan bisa menghapus data yang masih dipakai. Sync tidak bisa dimatikan lagi untuk vault itu.
- **Backup Folder Otomatis**: Pilih folder di komputer lewat Pengaturan → Backup. Selama vault terbuka, NusaDisk memeriksanya setiap 15 menit dan mengunggah file yang baru atau berubah ke folder `Backup` di vault, terpisah per komputer. File yang berubah menggantikan salinannya di vault dan isi lamanya masuk ke Riwayat Versi; file yang dihapus di komputer tetap ada di vault. File besar yang terus berubah, misalnya disk VM, diunggah paling cepat setiap beberapa jam supaya tidak menghabiskan kuota. Folder kosong dan file yang hanya ada di cloud, misalnya OneDrive, tidak ikut dicadangkan. Pilihan foldernya hanya tersimpan di komputer itu.
- **Unduh Folder dan Banyak Item Sekaligus**: Folder kini bisa diunduh beserta seluruh isinya lewat tombol atau menu klik kanan, dan beberapa item terpilih bisa diunduh ke satu folder. File yang sudah ada di folder tujuan tidak pernah ditimpa; unduhannya diberi akhiran seperti `foto (2).jpg`.
- **Hapus Banyak Item Sekaligus**: Semua item terpilih bisa dipindahkan ke Sampah atau dihapus permanen dengan satu konfirmasi.
- **Riwayat Versi**: Klik kanan sebuah file untuk melihat sampai 5 versi lamanya, mengunduhnya, atau memulihkannya. Isi sekarang ikut disimpan sebagai versi, jadi pemulihan bisa dibatalkan.
- **Urutkan Daftar File**: Klik judul kolom untuk mengurutkan menurut nama, tanggal diubah, ukuran, atau tipe; klik lagi untuk membalik urutannya. Folder selalu di atas.
- **Galeri per Bulan**: Galeri kini menampilkan yang terbaru lebih dulu dan membaginya per bulan. Urutannya bisa diganti di atas galeri.
- **Kolom Tanggal Diubah**: Tampilan Tabel dan dialog Detail kini menampilkan kapan file terakhir diubah, seperti di Windows Explorer.

### Diubah
- **Paket Windows Jauh Lebih Kecil**: Installer turun dari 58 MB menjadi sekitar 22 MB, versi Portable dari 81 MB menjadi sekitar 30 MB, dan ruang yang dipakai setelah dipasang dari 191 MB menjadi sekitar 73 MB. `ffmpeg.exe` bawaan kini hanya berisi bagian yang dipakai untuk thumbnail dan pemutar.

### Diperbaiki
- **Tanggal Asli File Tidak Lagi Hilang**: File yang diunggah lewat aplikasi kini menyimpan tanggal ubah aslinya, bukan tanggal unggah, dan tanggal itu dipasang lagi saat file diunduh. Mengganti nama, memindahkan, menghapus, atau memulihkan item juga tidak lagi mengubah tanggalnya. File yang sudah diunggah dengan versi sebelumnya tetap bertanggal unggah.
- **Unduhan Bernama Sama tetapi Beda Ekstensi**: Mengunduh `foto.jpg` dan `foto.png` ke folder yang sama pada waktu bersamaan kini aman. Sebelumnya keduanya memakai satu file sementara, sehingga hasilnya bisa rusak atau gagal.
- **Kegagalan Kini Terlihat**: Tindakan yang gagal saat vault terbuka, misalnya mengunduh ke folder yang tidak bisa ditulisi, kini menampilkan pesan di atas daftar file. Sebelumnya tidak ada pemberitahuan.
- **Tidak Ada Lagi Nama Kembar dalam Satu Folder**: Folder baru, ganti nama, dan unggahan dengan nama yang sudah terpakai kini diberi akhiran seperti `foto (2).jpg`. Nama kembar yang sudah ada dirapikan sekali saat vault dibuka. Sebelumnya, folder yang berisi nama kembar tidak bisa dihapus.
- **Unggah Folder yang Namanya Sama dengan Sebuah File**: Isinya kini masuk ke folder baru dengan akhiran nama. Sebelumnya, isinya tidak terlihat di aplikasi.
- **Satu File Gagal Tidak Lagi Menggagalkan yang Lain**: Bila beberapa file kecil diunggah bersama dan salah satunya terkunci atau sudah tidak ada, hanya file itu yang gagal.
- **File yang Berubah saat Diunggah**: Unggahannya kini gagal dengan pesan yang jelas dan bisa dicoba lagi. Sebelumnya, vault bisa menyimpan campuran isi lama dan baru.
- **Jeda Semua dan Lanjutkan Semua**: Kini berlaku untuk seluruh antrean transfer, bukan hanya 200 pertama.
- **Gambar Video ProRes Kini Tampil di Windows**: Sebelumnya, di sebagian komputer, video ProRes (`.mov`) hanya mengeluarkan suara tanpa gambar.
- **RAM Jauh Lebih Hemat di Tray (Windows)**: Saat jendela ditutup ke tray, NusaDisk kini membuang thumbnail dan cache baca drive dari RAM, lalu mengembalikan RAM yang tidak dipakai ke Windows. Thumbnail dimuat lagi saat jendela dibuka.
- **Galeri Tidak Lagi Menumpuk RAM**: Thumbnail dari folder yang sudah ditinggalkan kini dibuang. Sebelumnya, semuanya tersimpan sampai aplikasi ditutup.

### Keamanan
- **Layar Kunci Selalu Meminta Passphrase**: Sebelumnya, passphrase yang dipakai membuka vault masih terisi setelah vault dikunci, sehingga vault bisa dibuka lagi hanya dengan menekan **Buka Vault**. Kini kolom itu dikosongkan saat vault dikunci, begitu juga passphrase yang sudah diketik di Pengaturan → Keamanan.
- **Thumbnail Dibuang saat Vault Dikunci**: Sebelumnya, thumbnail yang sudah didekripsi tetap berada di RAM setelah vault dikunci.

## [0.2.1] — 2026-12-27

### Diperbaiki
- **Aplikasi Terbuka Lagi Setelah Pembaruan di Windows**: NusaDisk versi Installer kini terbuka sendiri setelah pembaruan otomatis selesai dipasang.
- **Sesi Tetap Tersambung Setelah Keyring Linux Diganti**: NusaDisk kini juga mencari kuncinya di keyring selain yang bawaan, sehingga mengganti keyring bawaan tidak lagi meminta login ulang Telegram dan menambahkan bot lagi. Bila kuncinya tetap tidak ditemukan, spanduk sesi punya tombol **Coba Sambung Ulang**, jadi aplikasi tidak perlu dibuka ulang.

### Keamanan
- **Video yang Diputar Tidak Bisa Dibaca Akun Lain di Linux**: Pemutar video dan audio kini hanya melayani proses milik akun Anda. Sebelumnya, akun lain di komputer yang sama bisa membaca file yang sedang diputar.

## [0.2.0] — 2026-12-26

### Ditambahkan
- **NusaDisk untuk Linux**: Tersedia sebagai satu file AppImage x86_64 (glibc 2.35 ke atas) dengan kemampuan yang sama seperti di Windows, termasuk drive virtual yang bisa ditulis di `~/NusaDisk`, ikon tray, mulai otomatis, dan pembaruan otomatis yang terverifikasi. Sesi Telegram dan token bot dienkripsi dengan kunci di Secret Service (GNOME Keyring, KWallet, atau KeePassXC). Kebutuhan sistem dan perbedaannya dari Windows ada di README.
- **Menu Sampah & Hapus Permanen (Telegram GC)**: Menambahkan menu **Sampah** di sidebar (dengan counter jumlah item), opsi *Pulihkan* (beserta resolusi bentrok nama & fallback ke root Vault), *Hapus Permanen* (baik dari Sampah maupun checkbox opsi sekunder di dialog hapus Explorer), *Kosongkan Sampah*, antrean persisten `pending_telegram_deletes` untuk penghapusan pesan Telegram saat kembali online, serta eviction cache lokal VFS untuk blob orphan.
- **Estimasi Waktu (ETA) & Countdown `FLOOD_WAIT` di Antrean Transfer**: Menambahkan kolom estimasi sisa waktu per item aktif (`~3m 12d` / `~1j 25m`), total ETA antrean di header panel Transfer Queue, serta hitung mundur *live* per detik untuk job berstatus `FLOOD_WAIT`.
- **Statistik Vault**: Menambahkan kartu **Ringkasan Vault** di sidebar (file & folder aktif, ukuran tersimpan di Telegram, penghematan deduplikasi, dan isi Sampah) serta ringkasan jumlah dan ukuran item yang sedang tampil di Explorer.
- **Drop Zone Upload**: File dan folder bisa ditarik dari Windows Explorer langsung ke NusaDisk, termasuk tepat ke baris/kartu folder atau breadcrumb. Drop ditolak saat Telegram offline, di menu Sampah, dan untuk file dari drive virtual NusaDisk sendiri.
- **Pindah File & Folder**: File dan folder di vault bisa dipindahkan dengan menariknya ke folder atau breadcrumb, atau lewat tombol **Pindahkan ke…** yang membuka daftar folder dengan pencarian. Pemindahan tidak mengunggah ulang apa pun ke Telegram. Nama yang bentrok otomatis diberi akhiran seperti `foto (2).jpg`, dan folder tidak bisa dipindahkan ke dalam subfoldernya sendiri.
- **Pilih Banyak Item**: Beberapa file dan folder bisa dipilih sekaligus di Tabel maupun Galeri dengan kotak centang, **Ctrl+Klik**, **Shift+Klik**, atau **Ctrl+A**, lalu dipindahkan bersama dengan menariknya atau lewat **Pindahkan ke…**. **Esc** membatalkan pilihan. Judul kolom Tabel kini tetap terlihat saat daftar digulir.
- **Pratinjau File di Dalam Aplikasi**: Klik pada file kini langsung menampilkan isinya tanpa perlu memasang drive virtual. Gambar (JPG, PNG, WebP, GIF, BMP, ICO; maks. 50 MiB) bisa diperbesar, diputar, dan dijelajahi dengan tombol **←/→**; teks dan kode (maks. 4 MiB) bisa dicari dan disalin. PDF (maks. 100 MiB) tampil per halaman dengan tombol **←/→**, lompat ke nomor halaman, perbesar, dan putar. Video dan audio diputar langsung di jendela NusaDisk dengan jeda, geser waktu, volume, serta tombol **Spasi** dan **←/→** (5 detik); video bisa ditonton selayar penuh lewat tombolnya, klik ganda, atau **F**, dan **Esc** untuk keluar, dan layar komputer tidak mati sendiri selama video diputar; isinya diunduh sambil diputar, dan video 4K ditampilkan pada 1080p. Format lain, termasuk PDF yang dikunci kata sandi, menampilkan kartu info. File besar diunduh beberapa blok sekaligus agar cepat tampil, dan pratinjau menunggu sendiri saat Telegram membatasi laju sebentar. Isi file hanya berada di RAM dan dibuang saat pratinjau ditutup atau vault dikunci.
- **Menu Klik Kanan**: File dan folder di Tabel, Galeri, dan Sampah kini punya menu klik kanan berisi aksi yang tersedia untuk item tersebut.
- **Kelola Folder & File lewat Drive Virtual**: Folder bisa dibuat, dan file maupun folder bisa diganti nama, dipindahkan, serta dihapus langsung dari Windows Explorer. Item yang dihapus masuk ke **Sampah** NusaDisk, dan folder yang dihapus bersama isinya bisa dipulihkan utuh. Aplikasi menyegarkan daftarnya sendiri setelah ada perubahan.
- **Salin File Baru ke Drive Virtual**: File dan folder bisa disalin, dipindahkan, atau disimpan langsung ke drive, lalu diunggah otomatis dan terlihat di Antrean Transfer. Sebelum terunggah, isinya disimpan terenkripsi di komputer, sudah bisa dibuka dari drive, dan unggahan yang terputus dilanjutkan saat aplikasi dibuka lagi. File yang lebih besar dari sisa disk tetap bisa disalin: bagian yang selesai langsung diunggah dan dihapus dari komputer, sehingga penyalinan berjalan mengikuti kecepatan unggah. Membatalkan unggahan file seperti ini hanya menjedanya agar isinya tidak hilang. Video yang masuk lewat drive belum punya thumbnail.
- **Edit File Langsung di Drive Virtual**: File yang sudah diunggah bisa dibuka, diubah, dan disimpan dari aplikasi apa pun, termasuk Word dan Excel, atau ditimpa lewat Windows Explorer. Hanya bagian yang berubah yang diunggah ulang (per 64 MiB), dan isi lama tetap dipakai sampai versi barunya selesai diunggah. Isi lama disimpan di **Sampah**, paling banyak 5 versi terakhir per file, dan bisa dipulihkan. Bila aplikasi atau penyalinan terhenti di tengah jalan, isi lamanya tidak hilang.
- **Peringatan File Belum Terunggah**: Melepas drive, mengunci vault, atau keluar dari NusaDisk kini meminta persetujuan bila masih ada file dari drive yang sedang ditulis aplikasi lain atau belum selesai diunggah. Kartu Drive Virtual menampilkan jumlah file yang belum terunggah, dengan tombol **Coba Lagi** untuk semua yang gagal.
- **Mode Hanya Baca untuk Drive Virtual**: Sakelar baru di Pengaturan → Drive & Cache mencegah semua perubahan lewat drive, berlaku setelah drive dipasang ulang. Mode yang sedang dipakai terlihat di kartu Drive Virtual.

### Diubah
- **README**: `README.md` kini berbahasa Inggris dan versi Indonesia pindah ke `README.id.md`, termasuk di paket Installer dan Portable.
- **Klik pada File**: Membuka pratinjau, bukan lagi dialog Detail. Detail tetap tersedia lewat tombol di baris Tabel, menu klik kanan, dan di dalam pratinjau.
- **Kunci Vault**: Mengunci vault kini juga menutup semua dialog yang masih terbuka.
- **Drive Virtual Bisa Diubah**: Drive kini dipasang dalam mode **Baca & Tulis**, bukan lagi hanya baca. Di Windows Explorer, drive tidak lagi tampak penuh: kapasitasnya tampil 1 PB karena Telegram tidak punya kuota tetap, dan ruang kosongnya berkurang sesuai isi vault.
- **Status Bar**: Mengganti `(N item)` dengan jumlah file, jumlah folder, dan total ukuran vault.

### Diperbaiki
- **Soft-Delete Folder Rekursif**: Memperbaiki `soft_delete_node` agar menandai seluruh subtree aktif secara konsisten tanpa menimpa timestamp anak yang lebih dulu ada di Sampah.
- **Retensi & Pinning Snapshot `.ndidx`**: Menambahkan debounce 12 detik untuk mutasi biasa, urutan *delete-before-unpin* agar hanya 1 snapshot terbaru yang ter-pin (retensi 3 generasi normal, atau 0 snapshot lama pasca hapus permanen), serta retry otomatis bila `pin_message` terkena `FLOOD_WAIT`.
- **Auto-Resume `FLOOD_PREMIUM_WAIT` / `FLOOD_WAIT`**: Mengenali `FLOOD_PREMIUM_WAIT` (kode 420) dan varian flood wait lainnya saat upload/download agar otomatis menunggu dan melanjutkan dari checkpoint tanpa gagal manual.
- **Restore/Hide System Tray Tanpa Error `RefCell already borrowed`**: Memindahkan panggilan Win32 `show_window_hwnd` keluar dari borrow aktif GPUI `App` pada `tray_task` dan mengganti `ShowWindow(..., SW_HIDE)` menjadi `ShowWindowAsync` pada `hide_window_hwnd` agar dispatch `WndProc` sinkron tidak lagi memicu konflik borrow saat menampilkan atau menyembunyikan jendela dari tray.
- **Placeholder Ikut Bahasa**: Teks petunjuk di kolom input (pencarian Explorer, dialog **Buat Folder** dan **Pindahkan ke…**, Bot Pool, serta passphrase di Pengaturan) kini langsung berganti saat bahasa diubah, tanpa menghapus teks yang sudah diketik.
- **Dialog Pilih File Tidak Lagi Tertutup Jendela Aplikasi**: Dialog Windows untuk mengunggah file, mengunggah folder, dan memilih lokasi unduhan kini selalu berada di depan NusaDisk, dan jendela aplikasi tidak bisa diklik sampai dialog ditutup.
- **Drive Tidak Lagi Macet Saat Isi File Tidak Lengkap**: Membuka file yang catatan isinya hilang atau kurang dari ukurannya kini langsung memberi pesan galat. Sebelumnya Windows mengulang pembacaannya tanpa henti sehingga aplikasi yang membukanya ikut macet.
- **Pembaruan Aplikasi yang Gagal Bisa Dicoba Lagi**: Unduhan pembaruan yang gagal kini tampil di banner dan di Pengaturan dengan tombol **Coba Lagi**. Penyebabnya dijelaskan dalam bahasa aplikasi, dan pembaruan tidak bisa lagi diunduh dua kali bersamaan.
- **Pesan Galat Bot dan Drive Ikut Bahasa**: Galat pengelola kata sandi di Bot Pool dan galat saat memasang drive kini mengikuti bahasa aplikasi.
- **Teks Lisensi GPL-3 di Paket Windows**: Installer dan Portable kini menyertakan `GPL-3.txt`, yang dirujuk oleh lisensi `ffmpeg`.

### Keamanan
- **WinFsp 2.2**: Installer kini memasang WinFsp 2.2, yang menutup celah pada driver kernelnya (termasuk CVE-2026-3006 dan CVE-2026-7162), dan memeriksa SHA-256 unduhannya. Bila versi yang terpasang lebih lama, installer dan pembaruan otomatis menawarkan pembaruannya. Pengguna versi portabel perlu memperbarui WinFsp sendiri.
- **Drive Virtual Hanya untuk Pemiliknya**: Di Windows, akun lain di komputer yang sama tidak bisa lagi membuka isi drive selama drive terpasang.
- **Pratinjau Gambar Dibatasi Memorinya**: Gambar yang butuh lebih dari 512 MiB memori ditolak dengan pesan galat, bukan menghentikan aplikasi.
- **Cadangan Lama Dihapus Setelah Ganti Passphrase**: Cadangan indeks yang masih bisa dibuka dengan passphrase lama kini dihapus dari channel begitu cadangan baru terunggah.

## [0.1.1] — 2026-12-23

Perbaikan kualitas pengalaman pengguna pasca-rilis `v0.1.0` dan penguatan alur rilis publik.

### Diperbaiki
- **Installer Bilingual (Bahasa Indonesia & English)**: Menambahkan `installer/Languages/Indonesian.isl` dan memindahkan teks halaman driver WinFsp ke `[CustomMessages]` sehingga dialog pilihan bahasa tidak lagi menampilkan "English" dua kali.
- **Nama Proses di Task Manager**: Menyematkan resource Windows `VERSIONINFO` (`FileDescription = "NusaDisk"`, `ProductName = "NusaDisk"`, dan versi sinkron otomatis dengan `Cargo.toml`) pada executable Windows agar tampil rapi sebagai `NusaDisk` di *Apps* maupun *Background processes*.
- **Restore dari System Tray**: Memperbaiki logika Win32 `show_window_hwnd` agar tidak memanggil `SW_RESTORE` pada jendela *maximized* yang disembunyikan ke tray, sehingga ukuran *full screen / maximized* tetap terjaga.
- **Urutan Antrean Transfer Stabil**: Mengurutkan job transfer aktif secara deterministik (`id ASC` berbasis UUIDv7) pada `VaultDb::list_transfer_jobs` agar posisi baris tidak melompat-lompat saat beberapa file diunggah bersamaan.
- **Versi Dinamis di Pengaturan**: Menghapus teks versi `v0.1.0` statis dari `TextKey::SettingsRepoNote` dan menampilkannya langsung dari `APP_VERSION`.
- **UX & Loading Indicator Bot Pool**: Mendesain ulang tab **Bot Pool** menjadi dua kartu rapi (*Bot Terdaftar* dan *Tambah Bot Baru*) tanpa *nested scrollbar* yang memotong baris, mengganti tombol status duplikat dengan `Switch`, menampilkan indikator titik status dan label bahasa ramah pengguna (`Terhubung · Siap`), menyertakan tombol `mask_toggle` untuk token/API Hash, mempertahankan `API Hash` setelah bot berhasil ditambahkan, serta menambahkan *loading spinner*, validasi form, dan banner umpan balik sukses/peringatan/error untuk aksi **Tambah Bot** maupun **Uji Koneksi**.

### Peningkatan CI/CD & Rilis
- **Release Notes Otomatis dari `CHANGELOG.md`**: Workflow `release.yml` mengekstrak bagian `## [<versi>]` dari `CHANGELOG.md` ke `dist/RELEASE_NOTES.md` beserta ringkasan paket Installer/Portable dan verifikasi Minisign.
- **Validasi Versi Tag vs `Cargo.toml`**: Release tag `v*` divalidasi harus cocok dengan `[workspace.package].version` di `Cargo.toml` sebelum build.
- **Dukungan Pre-release Otomatis**: Tag yang mengandung `-` (mis. `v0.2.0-rc.1`) otomatis ditandai sebagai `prerelease: true` di GitHub Releases.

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
