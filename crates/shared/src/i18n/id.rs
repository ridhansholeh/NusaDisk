//! Teks Bahasa Indonesia.

use super::*;

pub(super) fn translate_id(key: TextKey) -> &'static str {
    match key {
        TextKey::AppTitle => "NusaDisk",
        TextKey::AppTagline => "Virtual Disk Terenkripsi Berbasis Telegram",
        TextKey::NavSectionTitle => "Kategori Arsip",
        TextKey::NavAllFiles => "Semua File",
        TextKey::NavPhotos => "Foto",
        TextKey::NavVideos => "Video",
        TextKey::NavIsoArchives => "ISO & Arsip",
        TextKey::NavTrash => "Sampah",
        TextKey::DrivePanelTitle => "Drive Virtual",
        TextKey::DriveLetterLabel => "Huruf Drive",
        TextKey::DriveStatusUnmounted => "Belum terpasang",
        TextKey::DriveStatusReady => "WinFsp terdeteksi",
        TextKey::DriveStatusDriverMissing => "Driver WinFsp belum terpasang",
        TextKey::DriveCacheSummary => "Batas cache default",
        TextKey::DriveMountScheduledNote => "Mount readonly WinFsp akan diaktifkan pada Fase 3.",
        TextKey::ActionUploadFiles => "Unggah File",
        TextKey::ActionUploadFolder => "Unggah Folder",
        TextKey::ActionSettings => "Pengaturan",
        TextKey::ActionSwitchLanguage => "Ganti Bahasa",
        TextKey::ActionToggleTheme => "Ubah Tema",
        TextKey::ActionClose => "Tutup",
        TextKey::ActionUnmountDisabled => "Pasang Drive",
        TextKey::ExplorerEmptyTitle => "Vault belum terhubung ke Telegram",
        TextKey::ExplorerEmptyBody => {
            "Pada Fase 0, kerangka UI dan bridge Tokio sudah aktif. Login MTProto, enkripsi blok 1 MiB, dan unggahan ke Private Channel masuk pada Fase 1."
        }
        TextKey::ExplorerFilterAllDesc => "Menampilkan seluruh folder dan file terenkripsi.",
        TextKey::ExplorerFilterPhotosDesc => {
            "Koleksi foto (packfile & thumbnail WebP pada Fase 2)."
        }
        TextKey::ExplorerFilterVideosDesc => {
            "Koleksi video (seekable 1 MiB & thumbnail sidecar FFmpeg LGPL)."
        }
        TextKey::ExplorerFilterIsoDesc => "Image ISO dan arsip berukuran besar (chunk maks 1 GiB).",
        TextKey::ExplorerFilterTrashDesc => {
            "Item yang dihapus sementara. Pulihkan atau hapus permanen hingga ke Telegram."
        }
        TextKey::ExplorerPhaseNote => "Mode fondasi Fase 0",
        TextKey::TransferQueueTitle => "Antrean Transfer",
        TextKey::TransferQueueEmpty => "Belum ada unggahan atau unduhan yang berjalan.",
        TextKey::StatusChannelDisconnected => "Channel: Belum terhubung",
        TextKey::StatusBotPoolCount => "Bot Pool",
        TextKey::StatusIndexPending => "Indeks: Menunggu onboarding",
        TextKey::StatusEngineReady => "Engine Tokio: Siap",
        TextKey::StatusEngineStarting => "Engine Tokio: Memulai…",
        TextKey::SettingsDialogTitle => "Pengaturan NusaDisk",
        TextKey::SettingsDescription => {
            "Konfigurasi dasar antarmuka, bahasa, tema Warm Amber/Gold, dan status driver Windows."
        }
        TextKey::SettingsLanguageLabel => "Bahasa Antarmuka",
        TextKey::SettingsThemeLabel => "Tema Tampilan",
        TextKey::SettingsThemeDark => "Gelap",
        TextKey::SettingsThemeLight => "Terang",
        TextKey::SettingsDriverLabel => "Status Driver WinFsp",
        TextKey::SettingsLicenseLabel => "Lisensi Open-Source",
        TextKey::SettingsRepoNote => "Enkripsi NDKB v1, WinFsp, Bot Pool & Auto-Updater",
        TextKey::SettingsWarningNote => {
            "Gunakan akun Telegram sekunder dan terapkan prinsip backup 3-2-1."
        }
        TextKey::NotificationPhaseOneTitle => "Segera hadir pada Fase 1",
        TextKey::NotificationPhaseOneBody => {
            "Login MTProto, Master Passphrase, dan unggahan terenkripsi akan dihubungkan pada Fase 1."
        }
        TextKey::ActionLockVault => "Kunci Vault",
        TextKey::ActionCopyRecoveryKey => "Salin Recovery Key",
        TextKey::ActionCopied => "Tersalin",
        TextKey::ActionUnlockVault => "Buka Vault",
        TextKey::ActionNext => "Lanjut",
        TextKey::ActionBack => "Kembali",
        TextKey::ActionEnterWorkspace => "Masuk ke NusaDisk",
        TextKey::OnboardingTitle => "Siapkan NusaDisk",
        TextKey::OnboardingSubtitle => {
            "Konfigurasi awal vault arsip dingin terenkripsi berbasis Telegram."
        }
        TextKey::OnboardingStepLanguage => "Bahasa",
        TextKey::OnboardingStepTelegram => "Telegram",
        TextKey::OnboardingStepChannel => "Channel",
        TextKey::OnboardingStepSecurity => "Keamanan",
        TextKey::OnboardingDisclaimerTitle => "Peringatan Risiko Telegram & Backup 3-2-1",
        TextKey::OnboardingDisclaimerBody => {
            "Penggunaan Telegram sebagai arsip berada di area abu-abu terhadap ToS. Jangan gunakan akun Telegram utama, dan selalu simpan salinan cadangan mengikuti prinsip 3-2-1."
        }
        TextKey::OnboardingTelegramHint => {
            "Masukkan kredensial dari my.telegram.org. Sesi MTProto disimpan terenkripsi dengan Windows DPAPI."
        }
        TextKey::OnboardingApiIdLabel => "API ID",
        TextKey::OnboardingApiHashLabel => "API Hash",
        TextKey::OnboardingLoginMethodQr => "Kode QR",
        TextKey::OnboardingLoginMethodPhone => "Nomor HP",
        TextKey::OnboardingShowQr => "Tampilkan Kode QR",
        TextKey::OnboardingQrInstructions => {
            "Buka Telegram di HP → Pengaturan → Perangkat → Tautkan Perangkat Desktop, lalu pindai kode QR ini."
        }
        TextKey::OnboardingQrWaiting => "Menunggu pemindaian kode QR… (diperbarui otomatis)",
        TextKey::OnboardingCancelQr => "Batalkan",
        TextKey::OnboardingSwitchToPhone => "Gunakan Nomor HP",
        TextKey::OnboardingPhoneLabel => "Nomor HP (format +62…)",
        TextKey::OnboardingCodeLabel => "Kode OTP Telegram",
        TextKey::OnboardingPassword2faLabel => "Password 2FA (bila aktif)",
        TextKey::OnboardingSendCode => "Kirim Kode OTP",
        TextKey::OnboardingVerifyCode => "Verifikasi Kode",
        TextKey::OnboardingVerify2fa => "Verifikasi 2FA",
        TextKey::OnboardingSkipTelegram => "Siapkan Vault Lokal Dulu",
        TextKey::OnboardingChannelHint => {
            "Pilih satu Private Channel kosong atau buat channel baru untuk menyimpan seluruh arsip terenkripsi."
        }
        TextKey::OnboardingChannelAvatarNote => {
            "Channel baru otomatis menggunakan ikon NusaDisk sebagai foto profil."
        }
        TextKey::OnboardingChannelTitleLabel => "Nama Private Channel Baru",
        TextKey::OnboardingCreateChannel => "Buat Channel",
        TextKey::OnboardingRefreshChannels => "Muat Ulang Daftar",
        TextKey::OnboardingNoChannelsYet => "Belum ada Private Channel yang dimuat.",
        TextKey::OnboardingChannelSelected => "Channel terpilih",
        TextKey::OnboardingPassphraseLabel => "Master Passphrase",
        TextKey::OnboardingPassphraseConfirmLabel => "Konfirmasi Master Passphrase",
        TextKey::OnboardingPassphraseHint => {
            "Minimal 8 karakter. Diproses dengan Argon2id (64 MiB) untuk melindungi Root Key."
        }
        TextKey::OnboardingCreateVault => "Buat Vault Terenkripsi",
        TextKey::OnboardingRecoveryTitle => "Simpan Recovery Key Ini Sekali",
        TextKey::OnboardingRecoveryBody => {
            "Jika Anda lupa Master Passphrase, hanya Recovery Key ini yang dapat memulihkan arsip Anda. NusaDisk tidak pernah menyimpannya di server mana pun."
        }
        TextKey::OnboardingRecoveryConfirm => "Saya sudah menyimpan Recovery Key di tempat aman",
        TextKey::UnlockTitle => "Buka Kunci NusaDisk",
        TextKey::UnlockSubtitle => {
            "Masukkan Master Passphrase atau Recovery Key untuk mengakses vault."
        }
        TextKey::UnlockPassphraseLabel => "Master Passphrase",
        TextKey::UnlockRecoveryLabel => "Recovery Key (Base32)",
        TextKey::UnlockUseRecoveryKey => "Gunakan Recovery Key",
        TextKey::UnlockUsePassphrase => "Gunakan Master Passphrase",
        TextKey::UnlockChannelLabel => "Channel Vault",
        TextKey::UnlockSessionRevokedNote => {
            "Sesi Telegram telah diakhiri dari perangkat lain atau belum terhubung. Buka vault untuk login ulang Telegram tanpa kehilangan data."
        }
        TextKey::BannerSessionRevokedTitle => "Sesi Telegram terputus atau telah diakhiri",
        TextKey::BannerSessionRevokedBody => {
            "Sesi di perangkat ini sudah tidak aktif di Telegram. Hubungkan ulang akun Telegram Anda (QR / Nomor HP) — vault lokal Anda tetap aman."
        }
        TextKey::BannerSessionOfflineBody => {
            "Tidak dapat menghubungi Telegram saat ini. Periksa koneksi internet Anda lalu coba sambung ulang."
        }
        TextKey::ActionReconnectTelegram => "Hubungkan Ulang Telegram",
        TextKey::ActionRetryConnect => "Coba Sambung Ulang",
        TextKey::ReconnectTitle => "Hubungkan Ulang Telegram",
        TextKey::ReconnectSubtitle => {
            "Masuk kembali dengan Kode QR atau Nomor HP. Vault lokal dan Master Passphrase Anda tidak berubah."
        }
        TextKey::StatusTelegramConnecting => "Telegram: Menyambung…",
        TextKey::StatusTelegramRevoked => "Telegram: Sesi berakhir",
        TextKey::StatusTelegramOffline => "Telegram: Terputus",
        TextKey::ErrorInvalidApiId => "API ID harus berupa angka positif.",
        TextKey::ErrorPassphraseTooShort => "Master Passphrase minimal 8 karakter.",
        TextKey::ErrorPassphraseMismatch => "Konfirmasi Master Passphrase tidak cocok.",
        TextKey::ErrorEmptyField => "Mohon lengkapi kolom yang diperlukan terlebih dahulu.",
        TextKey::LoadingStartingQr => "Menghubungi Telegram dan membuat kode QR…",
        TextKey::LoadingSendingCode => "Menghubungi Telegram dan mengirim kode OTP…",
        TextKey::LoadingVerifyingCode => "Memverifikasi kode OTP…",
        TextKey::LoadingVerifying2fa => "Memverifikasi password 2FA…",
        TextKey::LoadingListingChannels => "Memuat daftar Private Channel…",
        TextKey::LoadingCreatingChannel => "Membuat Private Channel baru…",
        TextKey::LoadingCreatingVault => "Menurunkan kunci Argon2id (64 MiB) dan membuat vault…",
        TextKey::LoadingUnlockingVault => "Membuka kunci vault…",
        TextKey::StatusChannelLocalOnly => "Channel: Mode lokal",
        TextKey::StatusChannelConnectedPrefix => "Channel",
        TextKey::StatusIndexReady => "Indeks: Siap",
        TextKey::StatusIndexSynced => "Indeks: Tercadangkan",
        TextKey::ActionNewFolder => "Folder Baru",
        TextKey::ExplorerSearchPlaceholder => "Cari file atau folder…",
        TextKey::ExplorerViewTable => "Tabel",
        TextKey::ExplorerViewGallery => "Galeri",
        TextKey::ExplorerEmptyVaultTitle => "Vault masih kosong",
        TextKey::ExplorerEmptyVaultBody => {
            "Unggah file atau folder pertama Anda. Seluruh data dienkripsi client-side (NDKB v1) sebelum dikirim ke Private Channel Telegram."
        }
        TextKey::ExplorerColName => "Nama",
        TextKey::ExplorerColSize => "Ukuran",
        TextKey::ExplorerColModified => "Tanggal Diubah",
        TextKey::ExplorerColType => "Tipe",
        TextKey::ExplorerColActions => "Aksi",
        TextKey::ActionDownload => "Unduh",
        TextKey::ActionRename => "Ganti Nama",
        TextKey::ActionDetails => "Detail",
        TextKey::ActionVersions => "Riwayat Versi",
        TextKey::VersionsCurrent => "Versi sekarang",
        TextKey::VersionsEmpty => {
            "Belum ada versi lama. NusaDisk menyimpan 5 versi terakhir setiap kali isi file berubah."
        }
        TextKey::VersionsNote => {
            "Memulihkan versi lama tidak membuang isi sekarang: isi itu ikut disimpan sebagai versi."
        }
        TextKey::ActionDelete => "Hapus",
        TextKey::DialogNewFolderTitle => "Buat Folder Baru",
        TextKey::DialogNewFolderPlaceholder => "Nama folder…",
        TextKey::DialogRenameTitle => "Ganti Nama Item",
        TextKey::DialogDetailsTitle => "Detail Enkripsi & File",
        TextKey::DialogDetailsEncryption => "Enkripsi",
        TextKey::DialogDeleteConfirmTitle => "Hapus item ini?",
        TextKey::DialogDeleteConfirmBody => {
            "Item akan dipindahkan ke menu Sampah dan dapat dipulihkan kapan saja. Blob terenkripsi di Telegram tetap aman sampai Anda menghapusnya secara permanen."
        }
        TextKey::ActionMoveToTrash => "Pindahkan ke Sampah",
        TextKey::ActionRestore => "Pulihkan",
        TextKey::ActionDeletePermanently => "Hapus Permanen",
        TextKey::ActionEmptyTrash => "Kosongkan Sampah",
        TextKey::DialogDeletePermanentCheckbox => {
            "Hapus permanen (juga hapus dari Telegram, tidak bisa dipulihkan)"
        }
        TextKey::DialogDeletePermanentWarning => {
            "Item akan dihapus permanen dari indeks lokal dan snapshot lama akan dibersihkan. Pesan di Telegram dihapus bila tidak dipakai file lain atau packfile; jika sedang offline, penghapusan otomatis diantrekan. Bila sync aktif, data di Telegram baru dihapus setelah 24 jam."
        }
        TextKey::DialogPurgeConfirmTitle => "Hapus permanen item ini?",
        TextKey::DialogEmptyTrashTitle => "Kosongkan seluruh Sampah?",
        TextKey::DialogEmptyTrashBody => {
            "Seluruh item di Sampah akan dihapus permanen beserta blob orphan di Telegram dan snapshot indeks lama. Tindakan ini tidak bisa dibatalkan. Bila sync aktif, data di Telegram baru dihapus setelah 24 jam."
        }
        TextKey::TrashInfoBanner => {
            "Item di Sampah disimpan sampai Anda menghapusnya secara permanen."
        }
        TextKey::TrashEmptyTitle => "Sampah kosong",
        TextKey::TrashEmptyBody => {
            "Tidak ada item yang menunggu untuk dipulihkan atau dihapus permanen."
        }
        TextKey::TrashColOriginalLocation => "Lokasi Asal",
        TextKey::TrashColDeletedAt => "Dihapus",
        TextKey::TrashFolderSummaryItems => "item",
        TextKey::ActionCreate => "Buat",
        TextKey::ActionSave => "Simpan",
        TextKey::ActionCancel => "Batal",
        TextKey::ExplorerTypeFolder => "Folder",
        TextKey::ExplorerTypeFile => "File",
        TextKey::ExplorerRootBreadcrumb => "Vault",
        TextKey::ExplorerEncryptedBadge => "NDKB v1 · XChaCha20-Poly1305",
        TextKey::ActionPause => "Jeda",
        TextKey::ActionResume => "Lanjut",
        TextKey::ActionCancelTransfer => "Batal",
        TextKey::ActionClearFinished => "Bersihkan Selesai",
        TextKey::TransferStatusQueued => "Menunggu",
        TextKey::TransferStatusRunning => "Berjalan",
        TextKey::TransferStatusPaused => "Dijeda",
        TextKey::TransferStatusFloodWait => "FLOOD_WAIT",
        TextKey::TransferStatusCompleted => "Selesai",
        TextKey::TransferStatusFailed => "Gagal",
        TextKey::TransferStatusCancelled => "Dibatalkan",
        TextKey::TransferSummaryActive => "aktif",
        TextKey::StatusSyncActive => "Sync: Aktif",
        TextKey::StatusSyncDelayed => "Sync: Tertunda",
        TextKey::StatusSyncNotJoined => "Sync: Belum digabungkan",
        TextKey::SyncTitle => "Sync Beberapa Perangkat",
        TextKey::SyncIntro => {
            "Pakai vault ini di beberapa komputer dengan akun Telegram yang sama. Perubahan di satu komputer muncul di komputer lain."
        }
        TextKey::SyncActive => "Aktif",
        TextKey::SyncAvailableBody => {
            "Sync sudah aktif di perangkat lain. Sampai digabungkan, perangkat ini berhenti mengunggah cadangan indeks dan tidak menghapus data di Telegram."
        }
        TextKey::ActionEnableSync => "Aktifkan Sync",
        TextKey::ActionJoinSync => "Gabungkan Perangkat Ini",
        TextKey::SyncEnableConfirm => {
            "Perbarui NusaDisk di semua komputer lebih dulu: versi lama tidak mengenal sync dan bisa menghapus data yang masih dipakai. Isi vault di komputer ini menjadi dasar. Sync tidak bisa dimatikan lagi untuk vault ini."
        }
        TextKey::SyncJoinConfirm => {
            "Isi vault mengikuti perangkat lain. File yang hanya ada di sini ditambahkan, dan versi file yang berbeda dipindahkan ke Sampah."
        }
        TextKey::SyncEnabled => {
            "Sync aktif. Di komputer lain, buka Pengaturan lalu gabungkan perangkatnya, atau pulihkan vault dari channel ini."
        }
        TextKey::SyncJoined => "Perangkat ini sudah bergabung.",
        TextKey::SyncUnavailableFiles => {
            "File yang tidak bisa ditambahkan karena datanya sudah tidak ada di Telegram"
        }
        TextKey::SyncOldVersionSeen => {
            "Ada komputer yang masih memakai NusaDisk versi lama. Perbarui komputer itu; penghapusan permanen di sana bisa menghapus data yang masih dipakai di sini."
        }
        TextKey::SyncNotConnected => "Sambungkan Telegram lebih dulu.",
        TextKey::SyncNeedsUpdate => {
            "Vault ini sudah diubah oleh NusaDisk versi lebih baru. Perbarui aplikasi untuk melanjutkan sync dan transfer."
        }
        TextKey::SyncOtherVault => "Channel ini berisi sync milik vault lain.",
        TextKey::SyncDelayed => "Sync tertunda, dicoba lagi otomatis",
        TextKey::SettingsBackupLabel => "Cadangan Indeks Telegram",
        TextKey::SettingsBackupNever => "Belum pernah dicadangkan",
        TextKey::ActionBackupIndexNow => "Cadangkan Indeks Sekarang",
        TextKey::SettingsBackupInProgress => "Mencadangkan…",
        TextKey::OnboardingSnapshotFoundTitle => "Snapshot vault ditemukan di channel ini",
        TextKey::OnboardingSnapshotFoundBody => {
            "Pulihkan seluruh struktur folder, file, dan thumbnail memakai Master Passphrase atau Recovery Key Anda."
        }
        TextKey::OnboardingRestoreVault => "Pulihkan Vault Ini",
        TextKey::OnboardingRestoreSubmit => "Pulihkan Sekarang",
        TextKey::LoadingRestoringVault => "Mengunduh dan memulihkan snapshot indeks…",
        TextKey::LoadingBackingUpIndex => "Mencadangkan indeks ke Telegram…",
        TextKey::DriveStatusMounted => "Terpasang",
        TextKey::DriveStatusMounting => "Memasang…",
        TextKey::ActionMountDrive => "Pasang Drive",
        TextKey::ActionUnmountDrive => "Lepas Drive",
        TextKey::ActionOpenDrive => "Buka Drive",
        TextKey::ActionClearCache => "Bersihkan Cache",
        TextKey::DriveCacheUsed => "Cache",
        TextKey::DriveReadonlyBadge => "Hanya Baca",
        TextKey::DriveReadWriteBadge => "Baca & Tulis",
        TextKey::DriveNeedsUnlockNote => "Buka vault dan pilih channel untuk memasang drive.",
        TextKey::DriveDriverInstallHint => {
            "Pasang WinFsp dari winfsp.dev untuk mengaktifkan drive."
        }
        TextKey::SettingsTabGeneral => "Umum",
        TextKey::SettingsTabDrive => "Drive & Cache",
        TextKey::SettingsTabBots => "Bot Pool",
        TextKey::SettingsTabBackup => "Backup",
        TextKey::BackupTitle => "Folder yang dicadangkan",
        TextKey::BackupIntro => {
            "Pilih folder di komputer ini. NusaDisk memeriksanya setiap 15 menit selama vault terbuka dan mengunggah file yang baru atau berubah ke folder Backup di vault."
        }
        TextKey::BackupRules => {
            "File yang berubah menggantikan salinannya di vault, dan hingga 5 isi lamanya tersimpan di Riwayat Versi. File yang dihapus di komputer tetap ada di vault. File besar yang terus berubah diunggah paling cepat setiap beberapa jam."
        }
        TextKey::BackupEmpty => "Belum ada folder yang dicadangkan.",
        TextKey::ActionAddBackupFolder => "Tambah Folder",
        TextKey::ActionBackUpNow => "Periksa Sekarang",
        TextKey::ActionStopBackup => "Berhenti",
        TextKey::BackupStopConfirm => {
            "Berhenti mencadangkan folder ini? File yang sudah ada di vault tidak dihapus."
        }
        TextKey::BackupChecking => "Memeriksa…",
        TextKey::BackupNotCheckedYet => {
            "Belum diperiksa. Pemeriksaan dimulai saat vault terbuka dan Telegram tersambung."
        }
        TextKey::BackupLastChecked => "Diperiksa",
        TextKey::BackupFilesStored => "file tercadang",
        TextKey::BackupFilesWaiting => "menunggu diunggah",
        TextKey::BackupFilesFailed => "gagal dan akan dicoba lagi. Sebabnya ada di panel Transfer.",
        TextKey::BackupFilesSkipped => {
            "item dilewati karena tidak bisa dibaca atau hanya ada di cloud, misalnya OneDrive."
        }
        TextKey::BackupPaused => "Dijeda, karena ada unggahannya yang dijeda di panel Transfer.",
        TextKey::BackupFolderMissing => {
            "Folder tidak ditemukan. Pencadangan berlanjut saat foldernya ada lagi."
        }
        TextKey::BackupRejectedNotAFolder => "Folder itu tidak bisa dibaca.",
        TextKey::BackupRejectedOverlaps => {
            "Folder itu sudah tercakup, atau berisi folder yang sudah dicadangkan."
        }
        TextKey::BackupRejectedDrive => {
            "Drive NusaDisk tidak bisa dicadangkan ke vault-nya sendiri."
        }
        TextKey::BackupRejectedOwnData => "Folder data NusaDisk sendiri tidak bisa dicadangkan.",
        TextKey::SettingsTabSecurity => "Keamanan",
        TextKey::SettingsTabAbout => "Tentang",
        TextKey::SettingsGroupAppearance => "Tampilan",
        TextKey::SettingsGroupSystem => "Sistem & Koneksi",
        TextKey::SettingsGroupAboutInfo => "Informasi & Lisensi",
        TextKey::SettingsDriveLetterLabel => "Huruf Drive",
        TextKey::SettingsVolumeLabel => "Label Volume",
        TextKey::SettingsCacheLimitLabel => "Batas Cache LRU Terenkripsi",
        TextKey::SettingsAutoMountLabel => "Pasang otomatis saat vault dibuka",
        TextKey::SettingsReadOnlyMountLabel => "Mode hanya baca",
        TextKey::SettingsReadOnlyMountHint => {
            "Bila mati, file di drive bisa ditambah, diedit, diganti nama, dan dihapus, lalu diunggah otomatis. Item yang dihapus dan 5 versi lama terakhir dari file yang diedit masuk ke Sampah. Berlaku setelah drive dipasang ulang."
        }
        TextKey::SettingsMinimizeToTrayLabel => "Sembunyikan ke System Tray saat ditutup",
        TextKey::SettingsLaunchAtStartupLabel => "Jalankan bersama Windows",
        TextKey::SettingsAppMenuLabel => "Menu aplikasi",
        TextKey::ActionAddToAppMenu => "Tambahkan ke menu aplikasi",
        TextKey::SettingsAppMenuAdded => "Sudah ditambahkan",
        TextKey::SettingsAppMenuFailed => "Gagal menambahkan ke menu aplikasi:",
        TextKey::ErrorSecretStoreUnavailable => {
            "Tidak ada pengelola sandi yang bisa dipakai. Pasang dan buka GNOME Keyring, KWallet, atau KeePassXC."
        }
        TextKey::DriveErrorNotEmpty => "folder ini sudah ada dan tidak kosong",
        TextKey::DriveErrorBusy => "sudah dipakai NusaDisk atau drive lain",
        TextKey::DriveErrorMountFailed => "Drive gagal dipasang:",
        TextKey::SettingsBotsHint => {
            "Tambahkan 1–8 bot dari @BotFather sebagai admin hanya-baca di Private Channel yang sama untuk mempercepat unduhan paralel."
        }
        TextKey::SettingsBotNamePlaceholder => "Nama bot (opsional)…",
        TextKey::SettingsBotTokenPlaceholder => "Bot token dari @BotFather…",
        TextKey::SettingsBotApiHashPlaceholder => "API Hash…",
        TextKey::ActionAddBot => "Tambah Bot",
        TextKey::ActionRemoveBot => "Hapus",
        TextKey::ActionTestBot => "Uji",
        TextKey::SettingsBotsEmpty => "Belum ada bot worker. Unduhan memakai User Session.",
        TextKey::SettingsBotStatusActive => "Aktif",
        TextKey::SettingsBotStatusFloodWait => "FLOOD_WAIT",
        TextKey::SettingsBotStatusDisabled => "Nonaktif",
        TextKey::SettingsBotStatusError => "Gagal",
        TextKey::SettingsBotLimitReached => "Batas maksimum 8 bot tercapai.",
        TextKey::SettingsBotsRegisteredTitle => "Bot Terdaftar",
        TextKey::SettingsBotAddCardTitle => "Tambah Bot Baru",
        TextKey::SettingsBotNameLabel => "Nama Bot (opsional)",
        TextKey::SettingsBotTokenLabel => "Bot Token (@BotFather)",
        TextKey::SettingsBotApiHashLabel => "API Hash",
        TextKey::SettingsBotAddAdminNote => "Pastikan bot sudah menjadi admin di Private Channel.",
        TextKey::SettingsBotAddingStatus => "Menghubungkan…",
        TextKey::SettingsBotAddingHint => "Menghubungkan & memverifikasi bot di Telegram…",
        TextKey::SettingsBotTestingStatus => "Menguji koneksi…",
        TextKey::SettingsBotStatusConnected => "Terhubung · Siap",
        TextKey::SettingsBotStatusDisconnected => "Terputus",
        TextKey::SettingsBotActiveDownloads => "unduhan aktif",
        TextKey::SettingsBotTokenRequired => "Bot token dari @BotFather wajib diisi.",
        TextKey::SettingsBotApiHashRequired => "API Hash Telegram wajib diisi.",
        TextKey::SettingsBotAddedSuccess => "Bot berhasil ditambahkan dan terhubung",
        TextKey::SettingsBotAddedChannelWarning => "Bot tersimpan, tetapi verifikasi channel gagal",
        TextKey::SettingsBotTestSuccess => "Koneksi bot sehat",
        TextKey::SettingsSaveDrive => "Simpan Pengaturan Drive",
        TextKey::ActionOpenInDrive => "Buka di Drive",
        TextKey::TrayOpenApp => "Buka NusaDisk",
        TextKey::TrayMountDrive => "Pasang Drive",
        TextKey::TrayUnmountDrive => "Lepas Drive",
        TextKey::TrayPauseTransfers => "Jeda Antrean",
        TextKey::TrayResumeTransfers => "Lanjut Antrean",
        TextKey::TrayQuit => "Keluar",
        TextKey::LeaveTitle => "Masih ada file yang belum terunggah",
        TextKey::LeaveWriting => {
            "file di drive masih ditulis aplikasi lain. Simpan dan tutup dulu file itu, karena perubahan yang belum selesai bisa hilang."
        }
        TextKey::LeaveWaitingUnmount => {
            "file belum selesai diunggah. Isinya aman di komputer ini dan tetap diunggah selama NusaDisk terbuka."
        }
        TextKey::LeaveWaitingLock => {
            "file belum selesai diunggah. Isinya aman di komputer ini dan dilanjutkan setelah vault dibuka lagi."
        }
        TextKey::LeaveWaitingQuit => {
            "file belum selesai diunggah. Isinya aman di komputer ini dan dilanjutkan saat NusaDisk dibuka lagi."
        }
        TextKey::DriveUploadsWaiting => "file belum terunggah",
        TextKey::DriveUploadsFailed => "gagal diunggah",
        TextKey::ActionRetryUploads => "Coba Lagi",
        TextKey::SettingsEnabled => "Aktif",
        TextKey::SettingsDisabled => "Mati",
        TextKey::SettingsUploadConnectionsLabel => "Koneksi Upload Paralel",
        TextKey::SettingsUploadConnectionsHint => {
            "Jumlah koneksi MTProto paralel untuk unggahan (default 4; lebih tinggi lebih cepat tetapi lebih berisiko FLOOD_WAIT)."
        }
        TextKey::AppWindowTitle => "NusaDisk — Virtual Disk Terenkripsi Berbasis Telegram",
        TextKey::VaultSummaryTitle => "Ringkasan Vault",
        TextKey::VaultStatActiveFiles => "File Aktif",
        TextKey::VaultStatFolders => "Folder",
        TextKey::VaultStatTelegramStored => "Di Telegram",
        TextKey::VaultStatDedupSaved => "Hemat",
        TextKey::VaultStatTrash => "Sampah",
        TextKey::VaultStatCloudNote => "Telegram Cloud — tanpa kuota tetap",
        TextKey::StatusFileUnit => "file",
        TextKey::StatusFolderUnit => "folder",
        TextKey::ExplorerViewSummaryItems => "item",
        TextKey::ActionMoveTo => "Pindahkan ke…",
        TextKey::ActionOpenPreview => "Pratinjau",
        TextKey::ActionOpenFolder => "Buka Folder",
        TextKey::ActionCopyText => "Salin Teks",
        TextKey::ViewerLoading => "Mengunduh dan mendekripsi…",
        TextKey::ViewerZoomIn => "Perbesar",
        TextKey::ViewerZoomOut => "Perkecil",
        TextKey::ViewerZoomFit => "Pas Layar",
        TextKey::ViewerRotate => "Putar 90°",
        TextKey::ViewerPrev => "Gambar Sebelumnya",
        TextKey::ViewerNext => "Gambar Berikutnya",
        TextKey::ViewerPrevPage => "Halaman Sebelumnya",
        TextKey::ViewerNextPage => "Halaman Berikutnya",
        TextKey::ViewerPage => "Nomor Halaman",
        TextKey::ViewerPlay => "Putar",
        TextKey::ViewerPause => "Jeda",
        TextKey::ViewerMute => "Bisukan",
        TextKey::ViewerUnmute => "Bunyikan",
        TextKey::ViewerSeek => "Posisi Pemutaran",
        TextKey::ViewerVolume => "Volume",
        TextKey::ViewerFullscreen => "Layar Penuh (F)",
        TextKey::ViewerExitFullscreen => "Keluar dari Layar Penuh (Esc)",
        TextKey::ViewerPlayerMissing => {
            "Pemutar video dan audio membutuhkan ffmpeg, yang tidak ditemukan di sebelah NusaDisk."
        }
        TextKey::ViewerPdfLocked => {
            "PDF ini dilindungi kata sandi dan belum bisa ditampilkan di dalam NusaDisk."
        }
        TextKey::ViewerNotUtf8 => {
            "File ini bukan teks UTF-8 sepenuhnya; sebagian karakter mungkin tampil keliru."
        }
        TextKey::ViewerUnsupportedHint => "Format ini belum bisa ditampilkan di dalam NusaDisk.",
        TextKey::ViewerTooLargeHint => {
            "File ini terlalu besar untuk dipratinjau di dalam NusaDisk."
        }
        TextKey::ViewerLoadError => "File tidak bisa ditampilkan:",
        TextKey::DialogMoveSearchPlaceholder => "Cari folder…",
        TextKey::DialogMoveConfirm => "Pindahkan",
        TextKey::DialogMoveNoMatch => "Tidak ada folder yang cocok",
        TextKey::DialogMoveCurrentLocation => "Lokasi saat ini",
        TextKey::ExplorerMoveRenamed => {
            "Nama yang sama sudah ada di folder itu. Disimpan dengan nama baru:"
        }
        TextKey::ExplorerMoveErrorCycle => {
            "Folder tidak bisa dipindahkan ke dirinya sendiri atau ke subfoldernya"
        }
        TextKey::ExplorerMoveError => "Gagal memindahkan:",
        TextKey::ExplorerActionError => "Tindakan gagal:",
        TextKey::ExplorerSelectedCount => "item dipilih",
        TextKey::ActionSelectAll => "Pilih semua",
        TextKey::ActionClearSelection => "Batal pilih",
        TextKey::ExplorerDropZoneUploadTo => "Lepas untuk unggah ke",
        TextKey::ExplorerDropZoneEmptyHint => {
            "Atau tarik & lepas file/folder dari Explorer ke sini"
        }
        TextKey::ExplorerDropZoneOfflineBlocked => {
            "Hubungkan Telegram terlebih dahulu untuk mengunggah"
        }
        TextKey::ExplorerDropZoneTrashBlocked => "Tidak dapat mengunggah ke Sampah",
        TextKey::ExplorerDropZoneSelfDriveBlocked => {
            "File dari drive virtual NusaDisk sendiri tidak dapat diunggah ulang"
        }
        TextKey::SecurityChangePassphraseTitle => "Ganti Master Passphrase",
        TextKey::SecurityOldPassphraseLabel => "Passphrase saat ini",
        TextKey::SecurityNewPassphraseLabel => "Passphrase baru (min. 8 karakter)",
        TextKey::SecurityConfirmPassphraseLabel => "Konfirmasi passphrase baru",
        TextKey::SecurityChangePassphraseAction => "Perbarui Passphrase",
        TextKey::SecurityPassphraseChanged => {
            "Master Passphrase berhasil diperbarui tanpa mengenkripsi ulang arsip."
        }
        TextKey::SecurityPassphraseTooShort => "Passphrase baru minimal 8 karakter.",
        TextKey::SecurityPassphraseMismatch => "Konfirmasi passphrase baru tidak cocok.",
        TextKey::SecurityPassphraseRequired => "Masukkan passphrase saat ini terlebih dahulu.",
        TextKey::SecurityExportRecoveryTitle => "Lihat / Ekspor Recovery Key",
        TextKey::SecurityExportRecoveryHint => {
            "Verifikasi Master Passphrase untuk menampilkan Recovery Key Anda. Jangan bagikan kunci ini kepada siapa pun."
        }
        TextKey::SecurityExportRecoveryPassphraseLabel => "Master Passphrase saat ini",
        TextKey::SecurityRevealRecoveryAction => "Tampilkan Recovery Key",
        TextKey::SecurityHideRecoveryAction => "Sembunyikan",
        TextKey::SecurityRecoveryKeyWarning => {
            "Recovery Key otomatis disembunyikan saat Anda berpindah tab atau menutup pengaturan."
        }
        TextKey::UpdateSectionTitle => "Tentang & Pembaruan",
        TextKey::UpdateCurrentVersionLabel => "Versi Terpasang",
        TextKey::UpdateInstallModeLabel => "Mode Distribusi",
        TextKey::UpdateAutoCheckLabel => "Periksa pembaruan otomatis saat dibuka",
        TextKey::UpdateCheckNowAction => "Periksa Pembaruan",
        TextKey::UpdateCheckingStatus => "Memeriksa pembaruan…",
        TextKey::UpdateUpToDateStatus => "Anda sudah menggunakan versi terbaru.",
        TextKey::UpdateAvailableTitle => "Pembaruan tersedia",
        TextKey::UpdateBadgeAvailable => "Update tersedia",
        TextKey::UpdateDownloadInstallAction => "Unduh & Pasang",
        TextKey::UpdateDownloadingStatus => "Mengunduh pembaruan…",
        TextKey::UpdateVerifyingStatus => "Memverifikasi tanda tangan Ed25519 & SHA-256…",
        TextKey::UpdateReadyRestartAction => "Pasang & Mulai Ulang",
        TextKey::UpdateSkipVersionAction => "Lewati Versi Ini",
        TextKey::UpdateOpenReleaseAction => "Catatan Rilis",
        TextKey::UpdateActiveTransfersWarning => {
            "Ada transfer yang sedang berjalan. Transfer akan dijeda dengan aman dan drive virtual akan dilepas sebelum aplikasi dimulai ulang untuk memasang pembaruan."
        }
        TextKey::UpdateConfirmInstallTitle => "Pasang pembaruan sekarang?",
        TextKey::UpdateConfirmInstallAction => "Jeda & Pasang",
        TextKey::UpdateCancelAction => "Batal",
        TextKey::UpdateBannerViewDetails => "Detail",
        TextKey::UpdateDismissAction => "Tutup",
        TextKey::UpdateErrorPrefix => "Gagal memeriksa/memasang pembaruan",
        TextKey::UpdateFailureNetwork => {
            "GitHub tidak bisa dihubungi. Periksa koneksi internet, lalu coba lagi."
        }
        TextKey::UpdateFailureIncompleteRelease => {
            "Rilis di GitHub belum lengkap atau tidak bisa dibaca. Coba lagi nanti."
        }
        TextKey::UpdateFailureUnverified => {
            "Paketnya tidak lolos pemeriksaan keamanan, jadi tidak dipasang."
        }
        TextKey::UpdateFailureStorage => {
            "Berkas pembaruan tidak bisa disimpan atau dibuka. Periksa sisa disk dan izin foldernya."
        }
        TextKey::UpdateFailureUnsupported => {
            "Salinan NusaDisk ini tidak bisa memasang pembaruan sendiri. Unduh dari halaman rilis."
        }
        TextKey::UpdateNoReleaseNotes => "Tidak ada catatan rilis tambahan.",
    }
}
