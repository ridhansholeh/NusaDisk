//! Teks Bahasa Inggris.

use super::*;

pub(super) fn translate_en(key: TextKey) -> &'static str {
    match key {
        TextKey::AppTitle => "NusaDisk",
        TextKey::AppTagline => "Encrypted Virtual Disk Backed by Telegram",
        TextKey::NavSectionTitle => "Archive Categories",
        TextKey::NavAllFiles => "All Files",
        TextKey::NavPhotos => "Photos",
        TextKey::NavVideos => "Videos",
        TextKey::NavIsoArchives => "ISO & Archives",
        TextKey::NavTrash => "Trash",
        TextKey::DrivePanelTitle => "Virtual Drive",
        TextKey::DriveLetterLabel => "Drive Letter",
        TextKey::DriveStatusUnmounted => "Unmounted",
        TextKey::DriveStatusReady => "WinFsp detected",
        TextKey::DriveStatusDriverMissing => "WinFsp driver missing",
        TextKey::DriveCacheSummary => "Default cache limit",
        TextKey::DriveMountScheduledNote => "WinFsp readonly mount arrives in Phase 3.",
        TextKey::ActionUploadFiles => "Upload Files",
        TextKey::ActionUploadFolder => "Upload Folder",
        TextKey::ActionSettings => "Settings",
        TextKey::ActionSwitchLanguage => "Switch Language",
        TextKey::ActionToggleTheme => "Toggle Theme",
        TextKey::ActionClose => "Close",
        TextKey::ActionUnmountDisabled => "Mount Drive",
        TextKey::ExplorerEmptyTitle => "Vault is not connected to Telegram yet",
        TextKey::ExplorerEmptyBody => {
            "In Phase 0, the desktop shell and Tokio bridge are active. MTProto login, 1 MiB seekable encryption, and Private Channel uploads arrive in Phase 1."
        }
        TextKey::ExplorerFilterAllDesc => "Shows all encrypted folders and files.",
        TextKey::ExplorerFilterPhotosDesc => {
            "Photo collection (packfiles & encrypted WebP thumbnails in Phase 2)."
        }
        TextKey::ExplorerFilterVideosDesc => {
            "Video collection (1 MiB seekable blocks & LGPL FFmpeg sidecar thumbnails)."
        }
        TextKey::ExplorerFilterIsoDesc => "ISO images and large archives (up to 1 GiB chunks).",
        TextKey::ExplorerFilterTrashDesc => {
            "Soft-deleted items. Restore or permanently delete them from Telegram."
        }
        TextKey::ExplorerPhaseNote => "Phase 0 foundation mode",
        TextKey::TransferQueueTitle => "Transfer Queue",
        TextKey::TransferQueueEmpty => "No active uploads or downloads.",
        TextKey::StatusChannelDisconnected => "Channel: Disconnected",
        TextKey::StatusBotPoolCount => "Bot Pool",
        TextKey::StatusIndexPending => "Index: Awaiting onboarding",
        TextKey::StatusEngineReady => "Tokio Engine: Ready",
        TextKey::StatusEngineStarting => "Tokio Engine: Starting…",
        TextKey::SettingsDialogTitle => "NusaDisk Settings",
        TextKey::SettingsDescription => {
            "Basic interface language, Warm Amber/Gold theme, and Windows driver status."
        }
        TextKey::SettingsLanguageLabel => "Interface Language",
        TextKey::SettingsThemeLabel => "Appearance",
        TextKey::SettingsThemeDark => "Dark",
        TextKey::SettingsThemeLight => "Light",
        TextKey::SettingsDriverLabel => "WinFsp Driver Status",
        TextKey::SettingsLicenseLabel => "Open-Source License",
        TextKey::SettingsRepoNote => "NDKB v1 Encryption, WinFsp, Bot Pool & Auto-Updater",
        TextKey::SettingsWarningNote => {
            "Use a secondary Telegram account and follow the 3-2-1 backup rule."
        }
        TextKey::NotificationPhaseOneTitle => "Coming in Phase 1",
        TextKey::NotificationPhaseOneBody => {
            "MTProto login, Master Passphrase, and encrypted uploads will be wired in Phase 1."
        }
        TextKey::ActionLockVault => "Lock Vault",
        TextKey::ActionCopyRecoveryKey => "Copy Recovery Key",
        TextKey::ActionCopied => "Copied",
        TextKey::ActionUnlockVault => "Unlock Vault",
        TextKey::ActionNext => "Next",
        TextKey::ActionBack => "Back",
        TextKey::ActionEnterWorkspace => "Enter NusaDisk",
        TextKey::OnboardingTitle => "Set Up NusaDisk",
        TextKey::OnboardingSubtitle => {
            "Initial setup for your Telegram-backed encrypted cold archive vault."
        }
        TextKey::OnboardingStepLanguage => "Language",
        TextKey::OnboardingStepTelegram => "Telegram",
        TextKey::OnboardingStepChannel => "Channel",
        TextKey::OnboardingStepSecurity => "Security",
        TextKey::OnboardingDisclaimerTitle => "Telegram Risk Notice & 3-2-1 Backup",
        TextKey::OnboardingDisclaimerBody => {
            "Using Telegram for cold archive storage is in a ToS grey area. Do not use your primary Telegram account, and always keep backups following the 3-2-1 rule."
        }
        TextKey::OnboardingTelegramHint => {
            "Enter credentials from my.telegram.org. Your MTProto session is encrypted locally with Windows DPAPI."
        }
        TextKey::OnboardingApiIdLabel => "API ID",
        TextKey::OnboardingApiHashLabel => "API Hash",
        TextKey::OnboardingLoginMethodQr => "QR Code",
        TextKey::OnboardingLoginMethodPhone => "Phone Number",
        TextKey::OnboardingShowQr => "Show QR Code",
        TextKey::OnboardingQrInstructions => {
            "Open Telegram on your phone → Settings → Devices → Link Desktop Device, then scan this QR code."
        }
        TextKey::OnboardingQrWaiting => "Waiting for QR code scan… (auto-refreshing)",
        TextKey::OnboardingCancelQr => "Cancel",
        TextKey::OnboardingSwitchToPhone => "Use Phone Number",
        TextKey::OnboardingPhoneLabel => "Phone Number (e.g. +62…)",
        TextKey::OnboardingCodeLabel => "Telegram OTP Code",
        TextKey::OnboardingPassword2faLabel => "2FA Password (if enabled)",
        TextKey::OnboardingSendCode => "Send OTP Code",
        TextKey::OnboardingVerifyCode => "Verify Code",
        TextKey::OnboardingVerify2fa => "Verify 2FA",
        TextKey::OnboardingSkipTelegram => "Set Up Local Vault First",
        TextKey::OnboardingChannelHint => {
            "Select an empty Private Channel or create a new one to store all encrypted archive blobs."
        }
        TextKey::OnboardingChannelAvatarNote => {
            "New channels automatically use the NusaDisk icon as their profile photo."
        }
        TextKey::OnboardingChannelTitleLabel => "New Private Channel Title",
        TextKey::OnboardingCreateChannel => "Create Channel",
        TextKey::OnboardingRefreshChannels => "Refresh List",
        TextKey::OnboardingNoChannelsYet => "No Private Channels loaded yet.",
        TextKey::OnboardingChannelSelected => "Selected channel",
        TextKey::OnboardingPassphraseLabel => "Master Passphrase",
        TextKey::OnboardingPassphraseConfirmLabel => "Confirm Master Passphrase",
        TextKey::OnboardingPassphraseHint => {
            "At least 8 characters. Derived with Argon2id (64 MiB) to protect your Root Key."
        }
        TextKey::OnboardingCreateVault => "Create Encrypted Vault",
        TextKey::OnboardingRecoveryTitle => "Save This Recovery Key Now",
        TextKey::OnboardingRecoveryBody => {
            "If you forget your Master Passphrase, only this Recovery Key can recover your archive. NusaDisk never uploads it anywhere."
        }
        TextKey::OnboardingRecoveryConfirm => "I have stored the Recovery Key in a safe place",
        TextKey::UnlockTitle => "Unlock NusaDisk",
        TextKey::UnlockSubtitle => {
            "Enter your Master Passphrase or Recovery Key to open the vault."
        }
        TextKey::UnlockPassphraseLabel => "Master Passphrase",
        TextKey::UnlockRecoveryLabel => "Recovery Key (Base32)",
        TextKey::UnlockUseRecoveryKey => "Use Recovery Key",
        TextKey::UnlockUsePassphrase => "Use Master Passphrase",
        TextKey::UnlockChannelLabel => "Vault Channel",
        TextKey::UnlockSessionRevokedNote => {
            "Your Telegram session was terminated on another device or is disconnected. Unlock the vault to reconnect Telegram without losing data."
        }
        TextKey::BannerSessionRevokedTitle => "Telegram session disconnected or terminated",
        TextKey::BannerSessionRevokedBody => {
            "This device's session is no longer active on Telegram. Reconnect your Telegram account (QR / Phone) — your local vault remains intact."
        }
        TextKey::BannerSessionOfflineBody => {
            "Unable to reach Telegram right now. Check your internet connection and retry."
        }
        TextKey::ActionReconnectTelegram => "Reconnect Telegram",
        TextKey::ActionRetryConnect => "Retry Connection",
        TextKey::ReconnectTitle => "Reconnect Telegram",
        TextKey::ReconnectSubtitle => {
            "Sign in again using QR Code or Phone Number. Your local vault and Master Passphrase remain unchanged."
        }
        TextKey::StatusTelegramConnecting => "Telegram: Connecting…",
        TextKey::StatusTelegramRevoked => "Telegram: Session revoked",
        TextKey::StatusTelegramOffline => "Telegram: Disconnected",
        TextKey::ErrorInvalidApiId => "API ID must be a positive integer.",
        TextKey::ErrorPassphraseTooShort => "Master Passphrase must be at least 8 characters.",
        TextKey::ErrorPassphraseMismatch => "Master Passphrase confirmation does not match.",
        TextKey::ErrorEmptyField => "Please fill in the required fields first.",
        TextKey::LoadingStartingQr => "Connecting to Telegram and generating QR code…",
        TextKey::LoadingSendingCode => "Connecting to Telegram and sending OTP code…",
        TextKey::LoadingVerifyingCode => "Verifying OTP code…",
        TextKey::LoadingVerifying2fa => "Verifying 2FA password…",
        TextKey::LoadingListingChannels => "Loading Private Channels…",
        TextKey::LoadingCreatingChannel => "Creating new Private Channel…",
        TextKey::LoadingCreatingVault => "Deriving Argon2id key (64 MiB) and creating vault…",
        TextKey::LoadingUnlockingVault => "Unlocking vault…",
        TextKey::StatusChannelLocalOnly => "Channel: Local mode",
        TextKey::StatusChannelConnectedPrefix => "Channel",
        TextKey::StatusIndexReady => "Index: Ready",
        TextKey::StatusIndexSynced => "Index: Backed up",
        TextKey::ActionNewFolder => "New Folder",
        TextKey::ExplorerSearchPlaceholder => "Search files or folders…",
        TextKey::ExplorerViewTable => "Table",
        TextKey::ExplorerViewGallery => "Gallery",
        TextKey::ExplorerEmptyVaultTitle => "Vault is empty",
        TextKey::ExplorerEmptyVaultBody => {
            "Upload your first files or folder. Everything is encrypted client-side (NDKB v1) before leaving your device."
        }
        TextKey::ExplorerColName => "Name",
        TextKey::ExplorerColSize => "Size",
        TextKey::ExplorerColModified => "Date Modified",
        TextKey::ExplorerColType => "Type",
        TextKey::ExplorerColActions => "Actions",
        TextKey::ActionDownload => "Download",
        TextKey::ActionRename => "Rename",
        TextKey::ActionDetails => "Details",
        TextKey::ActionVersions => "Version History",
        TextKey::VersionsCurrent => "Current version",
        TextKey::VersionsEmpty => {
            "No older versions yet. NusaDisk keeps the last 5 whenever the contents of a file change."
        }
        TextKey::VersionsNote => {
            "Restoring an older version does not discard the current contents: they are kept as a version too."
        }
        TextKey::ActionDelete => "Delete",
        TextKey::DialogNewFolderTitle => "Create New Folder",
        TextKey::DialogNewFolderPlaceholder => "Folder name…",
        TextKey::DialogRenameTitle => "Rename Item",
        TextKey::DialogDetailsTitle => "Encryption & File Details",
        TextKey::DialogDetailsEncryption => "Encryption",
        TextKey::DialogDeleteConfirmTitle => "Delete this item?",
        TextKey::DialogDeleteConfirmBody => {
            "Items moved to Trash can be restored anytime. Encrypted blobs in Telegram remain intact until permanently deleted."
        }
        TextKey::ActionMoveToTrash => "Move to Trash",
        TextKey::ActionRestore => "Restore",
        TextKey::ActionDeletePermanently => "Delete Permanently",
        TextKey::ActionEmptyTrash => "Empty Trash",
        TextKey::DialogDeletePermanentCheckbox => {
            "Delete permanently (also delete from Telegram, cannot be undone)"
        }
        TextKey::DialogDeletePermanentWarning => {
            "This permanently removes data from the local index and purges old snapshots. Telegram messages are deleted when no other file or packfile references them; if offline, deletion is queued automatically. With sync on, data in Telegram is deleted after 24 hours."
        }
        TextKey::DialogPurgeConfirmTitle => "Permanently delete this item?",
        TextKey::DialogEmptyTrashTitle => "Empty entire Trash?",
        TextKey::DialogEmptyTrashBody => {
            "All items in Trash will be permanently deleted along with orphan blobs in Telegram and old index snapshots. This cannot be undone. With sync on, data in Telegram is deleted after 24 hours."
        }
        TextKey::TrashInfoBanner => "Items in Trash are kept until you permanently delete them.",
        TextKey::TrashEmptyTitle => "Trash is empty",
        TextKey::TrashEmptyBody => "No items are waiting to be restored or permanently deleted.",
        TextKey::TrashColOriginalLocation => "Original Location",
        TextKey::TrashColDeletedAt => "Deleted",
        TextKey::TrashFolderSummaryItems => "items",
        TextKey::ActionCreate => "Create",
        TextKey::ActionSave => "Save",
        TextKey::ActionCancel => "Cancel",
        TextKey::ExplorerTypeFolder => "Folder",
        TextKey::ExplorerTypeFile => "File",
        TextKey::ExplorerRootBreadcrumb => "Vault",
        TextKey::ExplorerEncryptedBadge => "NDKB v1 · XChaCha20-Poly1305",
        TextKey::ActionPause => "Pause",
        TextKey::ActionResume => "Resume",
        TextKey::ActionCancelTransfer => "Cancel",
        TextKey::ActionClearFinished => "Clear Finished",
        TextKey::TransferStatusQueued => "Queued",
        TextKey::TransferStatusRunning => "Running",
        TextKey::TransferStatusPaused => "Paused",
        TextKey::TransferStatusFloodWait => "FLOOD_WAIT",
        TextKey::TransferStatusCompleted => "Completed",
        TextKey::TransferStatusFailed => "Failed",
        TextKey::TransferStatusCancelled => "Cancelled",
        TextKey::TransferSummaryActive => "active",
        TextKey::StatusSyncActive => "Sync: On",
        TextKey::StatusSyncDelayed => "Sync: Delayed",
        TextKey::StatusSyncNotJoined => "Sync: Not joined",
        TextKey::SyncTitle => "Sync Between Devices",
        TextKey::SyncIntro => {
            "Use this vault on several computers with the same Telegram account. Changes on one computer appear on the others."
        }
        TextKey::SyncActive => "On",
        TextKey::SyncAvailableBody => {
            "Sync is already on at another device. Until you join, this device stops uploading index backups and does not delete data from Telegram."
        }
        TextKey::ActionEnableSync => "Turn On Sync",
        TextKey::ActionJoinSync => "Join This Device",
        TextKey::SyncEnableConfirm => {
            "Update NusaDisk on every computer first: older versions do not know about sync and may delete data that is still in use. The vault on this computer becomes the starting point. Sync cannot be turned off again for this vault."
        }
        TextKey::SyncJoinConfirm => {
            "The vault follows the other devices. Files that exist only here are added, and file versions that differ are moved to Trash."
        }
        TextKey::SyncEnabled => {
            "Sync is on. On your other computers, open Settings and join, or restore the vault from this channel."
        }
        TextKey::SyncJoined => "This device has joined.",
        TextKey::SyncUnavailableFiles => {
            "Files that could not be added because their data is no longer in Telegram"
        }
        TextKey::SyncOldVersionSeen => {
            "A computer still uses an older NusaDisk version. Update it; permanent deletion there may remove data still used here."
        }
        TextKey::SyncNotConnected => "Connect to Telegram first.",
        TextKey::SyncNeedsUpdate => {
            "This vault was changed by a newer NusaDisk version. Update the app to continue syncing and transferring."
        }
        TextKey::SyncOtherVault => "This channel holds sync data of another vault.",
        TextKey::SyncDelayed => "Sync delayed, retrying automatically",
        TextKey::SettingsBackupLabel => "Telegram Index Backup",
        TextKey::SettingsBackupNever => "Never backed up",
        TextKey::ActionBackupIndexNow => "Back Up Index Now",
        TextKey::SettingsBackupInProgress => "Backing up…",
        TextKey::OnboardingSnapshotFoundTitle => "Vault snapshot found in this channel",
        TextKey::OnboardingSnapshotFoundBody => {
            "Restore all folders, files, and thumbnails using your Master Passphrase or Recovery Key."
        }
        TextKey::OnboardingRestoreVault => "Restore This Vault",
        TextKey::OnboardingRestoreSubmit => "Restore Now",
        TextKey::LoadingRestoringVault => "Downloading and restoring index snapshot…",
        TextKey::LoadingBackingUpIndex => "Backing up index to Telegram…",
        TextKey::DriveStatusMounted => "Mounted",
        TextKey::DriveStatusMounting => "Mounting…",
        TextKey::ActionMountDrive => "Mount Drive",
        TextKey::ActionUnmountDrive => "Unmount Drive",
        TextKey::ActionOpenDrive => "Open Drive",
        TextKey::ActionClearCache => "Clear Cache",
        TextKey::DriveCacheUsed => "Cache",
        TextKey::DriveReadonlyBadge => "Read-Only",
        TextKey::DriveReadWriteBadge => "Read & Write",
        TextKey::DriveNeedsUnlockNote => "Unlock the vault and select a channel to mount.",
        TextKey::DriveDriverInstallHint => {
            "Install WinFsp from winfsp.dev to enable virtual drive."
        }
        TextKey::SettingsTabGeneral => "General",
        TextKey::SettingsTabDrive => "Drive & Cache",
        TextKey::SettingsTabBots => "Bot Pool",
        TextKey::SettingsTabBackup => "Backup",
        TextKey::BackupTitle => "Backed-up folders",
        TextKey::BackupIntro => {
            "Choose folders on this computer. NusaDisk checks them every 15 minutes while the vault is unlocked and uploads new or changed files to the Backup folder in the vault."
        }
        TextKey::BackupRules => {
            "A changed file replaces its copy in the vault, and up to 5 earlier versions stay in Version History. Files deleted on the computer stay in the vault. A large file that keeps changing is uploaded at most once every few hours."
        }
        TextKey::BackupEmpty => "No folders are backed up yet.",
        TextKey::ActionAddBackupFolder => "Add Folder",
        TextKey::ActionBackUpNow => "Check Now",
        TextKey::ActionStopBackup => "Stop",
        TextKey::BackupStopConfirm => {
            "Stop backing up this folder? Files already in the vault are not deleted."
        }
        TextKey::BackupChecking => "Checking…",
        TextKey::BackupNotCheckedYet => {
            "Not checked yet. Checking starts once the vault is unlocked and Telegram is connected."
        }
        TextKey::BackupLastChecked => "Checked",
        TextKey::BackupFilesStored => "file(s) backed up",
        TextKey::BackupFilesWaiting => "waiting to upload",
        TextKey::BackupFilesFailed => {
            "failed and will be tried again. The Transfers panel shows why."
        }
        TextKey::BackupFilesSkipped => {
            "item(s) skipped because they cannot be read or exist only in the cloud, such as OneDrive."
        }
        TextKey::BackupPaused => {
            "Paused, because one of its uploads is paused in the Transfers panel."
        }
        TextKey::BackupFolderMissing => {
            "Folder not found. Backup continues when the folder is available again."
        }
        TextKey::BackupRejectedNotAFolder => "That folder cannot be read.",
        TextKey::BackupRejectedOverlaps => {
            "That folder is already covered, or contains a folder that is already backed up."
        }
        TextKey::BackupRejectedDrive => "The NusaDisk drive cannot be backed up to its own vault.",
        TextKey::BackupRejectedOwnData => "NusaDisk's own data folder cannot be backed up.",
        TextKey::SettingsTabSecurity => "Security",
        TextKey::SettingsTabAbout => "About",
        TextKey::SettingsGroupAppearance => "Appearance",
        TextKey::SettingsGroupSystem => "System & Connections",
        TextKey::SettingsGroupAboutInfo => "Information & License",
        TextKey::SettingsDriveLetterLabel => "Drive Letter",
        TextKey::SettingsVolumeLabel => "Volume Label",
        TextKey::SettingsCacheLimitLabel => "Encrypted LRU Cache Limit",
        TextKey::SettingsAutoMountLabel => "Auto-mount when vault unlocks",
        TextKey::SettingsReadOnlyMountLabel => "Read-only mode",
        TextKey::SettingsReadOnlyMountHint => {
            "When off, files on the drive can be added, edited, renamed, and deleted, and changes upload automatically. Deleted items and the last 5 old versions of an edited file go to the Trash. Takes effect after the drive is mounted again."
        }
        TextKey::SettingsMinimizeToTrayLabel => "Minimize to System Tray on close",
        TextKey::SettingsLaunchAtStartupLabel => "Launch at Windows startup",
        TextKey::SettingsAppMenuLabel => "App menu",
        TextKey::ActionAddToAppMenu => "Add to app menu",
        TextKey::SettingsAppMenuAdded => "Added",
        TextKey::SettingsAppMenuFailed => "Could not add to the app menu:",
        TextKey::ErrorSecretStoreUnavailable => {
            "No password manager is available. Install and unlock GNOME Keyring, KWallet, or KeePassXC."
        }
        TextKey::DriveErrorNotEmpty => "this folder already exists and is not empty",
        TextKey::DriveErrorBusy => "already in use by NusaDisk or another drive",
        TextKey::DriveErrorMountFailed => "The drive could not be mounted:",
        TextKey::SettingsBotsHint => {
            "Add 1–8 bots from @BotFather as read-only admins in the same Private Channel to speed up parallel downloads."
        }
        TextKey::SettingsBotNamePlaceholder => "Bot name (optional)…",
        TextKey::SettingsBotTokenPlaceholder => "Bot token from @BotFather…",
        TextKey::SettingsBotApiHashPlaceholder => "API Hash…",
        TextKey::ActionAddBot => "Add Bot",
        TextKey::ActionRemoveBot => "Remove",
        TextKey::ActionTestBot => "Test",
        TextKey::SettingsBotsEmpty => "No bot workers added yet. Downloads use your User Session.",
        TextKey::SettingsBotStatusActive => "Active",
        TextKey::SettingsBotStatusFloodWait => "FLOOD_WAIT",
        TextKey::SettingsBotStatusDisabled => "Disabled",
        TextKey::SettingsBotStatusError => "Error",
        TextKey::SettingsBotLimitReached => "Maximum of 8 bot workers reached.",
        TextKey::SettingsBotsRegisteredTitle => "Registered Bots",
        TextKey::SettingsBotAddCardTitle => "Add New Bot",
        TextKey::SettingsBotNameLabel => "Bot Name (optional)",
        TextKey::SettingsBotTokenLabel => "Bot Token (@BotFather)",
        TextKey::SettingsBotApiHashLabel => "API Hash",
        TextKey::SettingsBotAddAdminNote => {
            "Make sure the bot is an admin in your Private Channel."
        }
        TextKey::SettingsBotAddingStatus => "Connecting…",
        TextKey::SettingsBotAddingHint => "Connecting & verifying bot with Telegram…",
        TextKey::SettingsBotTestingStatus => "Testing connection…",
        TextKey::SettingsBotStatusConnected => "Connected · Ready",
        TextKey::SettingsBotStatusDisconnected => "Disconnected",
        TextKey::SettingsBotActiveDownloads => "active downloads",
        TextKey::SettingsBotTokenRequired => "Bot token from @BotFather is required.",
        TextKey::SettingsBotApiHashRequired => "Telegram API Hash is required.",
        TextKey::SettingsBotAddedSuccess => "Bot added and connected",
        TextKey::SettingsBotAddedChannelWarning => "Bot saved, but channel verification failed",
        TextKey::SettingsBotTestSuccess => "Bot connection healthy",
        TextKey::SettingsSaveDrive => "Save Drive Settings",
        TextKey::ActionOpenInDrive => "Open in Drive",
        TextKey::TrayOpenApp => "Open NusaDisk",
        TextKey::TrayMountDrive => "Mount Drive",
        TextKey::TrayUnmountDrive => "Unmount Drive",
        TextKey::TrayPauseTransfers => "Pause Queue",
        TextKey::TrayResumeTransfers => "Resume Queue",
        TextKey::TrayQuit => "Quit",
        TextKey::LeaveTitle => "Some files are not uploaded yet",
        TextKey::LeaveWriting => {
            "file(s) on the drive are still being written by another app. Save and close them first, because unfinished changes may be lost."
        }
        TextKey::LeaveWaitingUnmount => {
            "file(s) are not uploaded yet. Their contents are safe on this computer and keep uploading while NusaDisk is open."
        }
        TextKey::LeaveWaitingLock => {
            "file(s) are not uploaded yet. Their contents are safe on this computer and uploading continues after you unlock the vault."
        }
        TextKey::LeaveWaitingQuit => {
            "file(s) are not uploaded yet. Their contents are safe on this computer and uploading continues when you reopen NusaDisk."
        }
        TextKey::DriveUploadsWaiting => "file(s) not uploaded yet",
        TextKey::DriveUploadsFailed => "failed to upload",
        TextKey::ActionRetryUploads => "Try Again",
        TextKey::SettingsEnabled => "On",
        TextKey::SettingsDisabled => "Off",
        TextKey::SettingsUploadConnectionsLabel => "Parallel Upload Connections",
        TextKey::SettingsUploadConnectionsHint => {
            "Parallel MTProto connections for uploads (default 4; higher is faster but increases FLOOD_WAIT risk)."
        }
        TextKey::AppWindowTitle => "NusaDisk — Encrypted Virtual Disk Backed by Telegram",
        TextKey::VaultSummaryTitle => "Vault Summary",
        TextKey::VaultStatActiveFiles => "Active Files",
        TextKey::VaultStatFolders => "Folders",
        TextKey::VaultStatTelegramStored => "On Telegram",
        TextKey::VaultStatDedupSaved => "Saved",
        TextKey::VaultStatTrash => "Trash",
        TextKey::VaultStatCloudNote => "Telegram Cloud — no fixed quota",
        TextKey::StatusFileUnit => "files",
        TextKey::StatusFolderUnit => "folders",
        TextKey::ExplorerViewSummaryItems => "items",
        TextKey::ActionMoveTo => "Move to…",
        TextKey::ActionOpenPreview => "Preview",
        TextKey::ActionOpenFolder => "Open Folder",
        TextKey::ActionCopyText => "Copy Text",
        TextKey::ViewerLoading => "Downloading and decrypting…",
        TextKey::ViewerZoomIn => "Zoom In",
        TextKey::ViewerZoomOut => "Zoom Out",
        TextKey::ViewerZoomFit => "Fit",
        TextKey::ViewerRotate => "Rotate 90°",
        TextKey::ViewerPrev => "Previous Image",
        TextKey::ViewerNext => "Next Image",
        TextKey::ViewerPrevPage => "Previous Page",
        TextKey::ViewerNextPage => "Next Page",
        TextKey::ViewerPage => "Page Number",
        TextKey::ViewerPlay => "Play",
        TextKey::ViewerPause => "Pause",
        TextKey::ViewerMute => "Mute",
        TextKey::ViewerUnmute => "Unmute",
        TextKey::ViewerSeek => "Playback Position",
        TextKey::ViewerVolume => "Volume",
        TextKey::ViewerFullscreen => "Full Screen (F)",
        TextKey::ViewerExitFullscreen => "Exit Full Screen (Esc)",
        TextKey::ViewerPlayerMissing => {
            "Playing video and audio needs ffmpeg, which was not found next to NusaDisk."
        }
        TextKey::ViewerPdfLocked => {
            "This PDF is password-protected and cannot be shown inside NusaDisk yet."
        }
        TextKey::ViewerNotUtf8 => {
            "This file is not entirely UTF-8 text; some characters may look wrong."
        }
        TextKey::ViewerUnsupportedHint => "This format cannot be shown inside NusaDisk yet.",
        TextKey::ViewerTooLargeHint => "This file is too large to preview inside NusaDisk.",
        TextKey::ViewerLoadError => "The file cannot be shown:",
        TextKey::DialogMoveSearchPlaceholder => "Search folders…",
        TextKey::DialogMoveConfirm => "Move",
        TextKey::DialogMoveNoMatch => "No matching folders",
        TextKey::DialogMoveCurrentLocation => "Current location",
        TextKey::ExplorerMoveRenamed => {
            "That name was already taken in that folder. Saved with a new name:"
        }
        TextKey::ExplorerMoveErrorCycle => {
            "A folder cannot be moved into itself or its own subfolder"
        }
        TextKey::ExplorerMoveError => "Could not move:",
        TextKey::ExplorerActionError => "Action failed:",
        TextKey::ExplorerSelectedCount => "selected",
        TextKey::ActionSelectAll => "Select all",
        TextKey::ActionClearSelection => "Clear selection",
        TextKey::ExplorerDropZoneUploadTo => "Drop to upload to",
        TextKey::ExplorerDropZoneEmptyHint => "Or drag & drop files/folders from Explorer here",
        TextKey::ExplorerDropZoneOfflineBlocked => "Connect Telegram first to upload",
        TextKey::ExplorerDropZoneTrashBlocked => "Cannot upload into Trash",
        TextKey::ExplorerDropZoneSelfDriveBlocked => {
            "Files from NusaDisk's own virtual drive cannot be re-uploaded"
        }
        TextKey::SecurityChangePassphraseTitle => "Change Master Passphrase",
        TextKey::SecurityOldPassphraseLabel => "Current passphrase",
        TextKey::SecurityNewPassphraseLabel => "New passphrase (min. 8 characters)",
        TextKey::SecurityConfirmPassphraseLabel => "Confirm new passphrase",
        TextKey::SecurityChangePassphraseAction => "Update Passphrase",
        TextKey::SecurityPassphraseChanged => {
            "Master Passphrase updated without re-encrypting your archive."
        }
        TextKey::SecurityPassphraseTooShort => "New passphrase must be at least 8 characters.",
        TextKey::SecurityPassphraseMismatch => "New passphrase confirmation does not match.",
        TextKey::SecurityPassphraseRequired => "Enter your current passphrase first.",
        TextKey::SecurityExportRecoveryTitle => "View / Export Recovery Key",
        TextKey::SecurityExportRecoveryHint => {
            "Verify your Master Passphrase to reveal your Recovery Key. Never share this key with anyone."
        }
        TextKey::SecurityExportRecoveryPassphraseLabel => "Current Master Passphrase",
        TextKey::SecurityRevealRecoveryAction => "Reveal Recovery Key",
        TextKey::SecurityHideRecoveryAction => "Hide",
        TextKey::SecurityRecoveryKeyWarning => {
            "The Recovery Key is automatically hidden when you switch tabs or close settings."
        }
        TextKey::UpdateSectionTitle => "About & Updates",
        TextKey::UpdateCurrentVersionLabel => "Installed Version",
        TextKey::UpdateInstallModeLabel => "Distribution Mode",
        TextKey::UpdateAutoCheckLabel => "Check for updates automatically on launch",
        TextKey::UpdateCheckNowAction => "Check for Updates",
        TextKey::UpdateCheckingStatus => "Checking for updates…",
        TextKey::UpdateUpToDateStatus => "You are on the latest version.",
        TextKey::UpdateAvailableTitle => "Update available",
        TextKey::UpdateBadgeAvailable => "Update available",
        TextKey::UpdateDownloadInstallAction => "Download & Install",
        TextKey::UpdateDownloadingStatus => "Downloading update…",
        TextKey::UpdateVerifyingStatus => "Verifying Ed25519 signature & SHA-256…",
        TextKey::UpdateReadyRestartAction => "Install & Restart",
        TextKey::UpdateSkipVersionAction => "Skip This Version",
        TextKey::UpdateOpenReleaseAction => "Release Notes",
        TextKey::UpdateActiveTransfersWarning => {
            "Transfers are currently active. They will be paused safely and the virtual drive will be unmounted before restarting to install the update."
        }
        TextKey::UpdateConfirmInstallTitle => "Install update now?",
        TextKey::UpdateConfirmInstallAction => "Pause & Install",
        TextKey::UpdateCancelAction => "Cancel",
        TextKey::UpdateBannerViewDetails => "Details",
        TextKey::UpdateDismissAction => "Dismiss",
        TextKey::UpdateErrorPrefix => "Update check/install failed",
        TextKey::UpdateFailureNetwork => {
            "GitHub could not be reached. Check your internet connection, then try again."
        }
        TextKey::UpdateFailureIncompleteRelease => {
            "The release on GitHub is incomplete or could not be read. Try again later."
        }
        TextKey::UpdateFailureUnverified => {
            "The package did not pass the security check, so it was not installed."
        }
        TextKey::UpdateFailureStorage => {
            "The update file could not be saved or opened. Check your free disk space and folder permissions."
        }
        TextKey::UpdateFailureUnsupported => {
            "This copy of NusaDisk cannot install updates by itself. Download it from the release page."
        }
        TextKey::UpdateNoReleaseNotes => "No additional release notes.",
    }
}
