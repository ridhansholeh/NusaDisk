//! Sistem internasionalisasi (i18n) berbasis *stable intent keys*.
//!
//! Bahasa default NusaDisk adalah Bahasa Indonesia (`Locale::Id`), sementara
//! seluruh teks UI terstruktur agar Bahasa Inggris (`Locale::En`) siap dipakai
//! untuk rilis open-source publik.

use gpui_kit::{App, Context, Global, Window, component::input::InputState};
use serde::{Deserialize, Serialize};

/// Locale antarmuka yang didukung NusaDisk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Locale {
    #[default]
    Id,
    En,
}

impl Locale {
    pub fn code(self) -> &'static str {
        match self {
            Self::Id => "ID",
            Self::En => "EN",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Id => "Bahasa Indonesia",
            Self::En => "English",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Id => Self::En,
            Self::En => Self::Id,
        }
    }
}

/// State global locale aktif pada aplikasi GPUI.
#[derive(Debug, Clone, Copy, Default)]
pub struct AppLocale(pub Locale);

impl Global for AppLocale {}

/// Membaca locale aktif dari global state GPUI (default `Locale::Id`).
pub fn current_locale(cx: &App) -> Locale {
    cx.try_global::<AppLocale>()
        .map(|state| state.0)
        .unwrap_or(Locale::Id)
}

/// Mengganti locale aktif dan menyegarkan seluruh jendela.
pub fn set_locale(locale: Locale, cx: &mut App) {
    cx.set_global(AppLocale(locale));
    cx.refresh_windows();
}

/// Memberi `input` placeholder terjemahan yang ikut berganti bersama locale.
///
/// `InputState` menyimpan placeholder sebagai teks jadi, sehingga render ulang
/// dari [`set_locale`] saja tidak menerjemahkannya kembali.
pub fn with_placeholder(
    input: InputState,
    key: TextKey,
    window: &Window,
    cx: &mut Context<InputState>,
) -> InputState {
    // Observer melepas dirinya sendiri setelah entity input dibuang.
    cx.observe_global_in::<AppLocale>(window, move |input, window, cx| {
        input.set_placeholder(tr(cx, key), window, cx);
    })
    .detach();
    input.placeholder(tr(cx, key))
}

/// Kunci terjemahan berbasis niat stabil (bukan potongan kalimat).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextKey {
    AppTitle,
    AppTagline,
    NavSectionTitle,
    NavAllFiles,
    NavPhotos,
    NavVideos,
    NavIsoArchives,
    NavTrash,
    DrivePanelTitle,
    DriveLetterLabel,
    DriveStatusUnmounted,
    DriveStatusReady,
    DriveStatusDriverMissing,
    DriveCacheSummary,
    DriveMountScheduledNote,
    ActionUploadFiles,
    ActionUploadFolder,
    ActionSettings,
    ActionSwitchLanguage,
    ActionToggleTheme,
    ActionClose,
    ActionUnmountDisabled,
    ExplorerEmptyTitle,
    ExplorerEmptyBody,
    ExplorerFilterAllDesc,
    ExplorerFilterPhotosDesc,
    ExplorerFilterVideosDesc,
    ExplorerFilterIsoDesc,
    ExplorerFilterTrashDesc,
    ExplorerPhaseNote,
    TransferQueueTitle,
    TransferQueueEmpty,
    StatusChannelDisconnected,
    StatusBotPoolCount,
    StatusIndexPending,
    StatusEngineReady,
    StatusEngineStarting,
    SettingsDialogTitle,
    SettingsDescription,
    SettingsLanguageLabel,
    SettingsThemeLabel,
    SettingsThemeDark,
    SettingsThemeLight,
    SettingsDriverLabel,
    SettingsLicenseLabel,
    SettingsRepoNote,
    SettingsWarningNote,
    NotificationPhaseOneTitle,
    NotificationPhaseOneBody,
    ActionLockVault,
    ActionCopyRecoveryKey,
    ActionCopied,
    ActionUnlockVault,
    ActionNext,
    ActionBack,
    ActionEnterWorkspace,
    OnboardingTitle,
    OnboardingSubtitle,
    OnboardingStepLanguage,
    OnboardingStepTelegram,
    OnboardingStepChannel,
    OnboardingStepSecurity,
    OnboardingDisclaimerTitle,
    OnboardingDisclaimerBody,
    OnboardingTelegramHint,
    OnboardingApiIdLabel,
    OnboardingApiHashLabel,
    OnboardingLoginMethodQr,
    OnboardingLoginMethodPhone,
    OnboardingShowQr,
    OnboardingQrInstructions,
    OnboardingQrWaiting,
    OnboardingCancelQr,
    OnboardingSwitchToPhone,
    OnboardingPhoneLabel,
    OnboardingCodeLabel,
    OnboardingPassword2faLabel,
    OnboardingSendCode,
    OnboardingVerifyCode,
    OnboardingVerify2fa,
    OnboardingSkipTelegram,
    OnboardingChannelHint,
    OnboardingChannelAvatarNote,
    OnboardingChannelTitleLabel,
    OnboardingCreateChannel,
    OnboardingRefreshChannels,
    OnboardingNoChannelsYet,
    OnboardingChannelSelected,
    OnboardingPassphraseLabel,
    OnboardingPassphraseConfirmLabel,
    OnboardingPassphraseHint,
    OnboardingCreateVault,
    OnboardingRecoveryTitle,
    OnboardingRecoveryBody,
    OnboardingRecoveryConfirm,
    UnlockTitle,
    UnlockSubtitle,
    UnlockPassphraseLabel,
    UnlockRecoveryLabel,
    UnlockUseRecoveryKey,
    UnlockUsePassphrase,
    UnlockChannelLabel,
    UnlockSessionRevokedNote,
    BannerSessionRevokedTitle,
    BannerSessionRevokedBody,
    BannerSessionOfflineBody,
    ActionReconnectTelegram,
    ActionRetryConnect,
    ReconnectTitle,
    ReconnectSubtitle,
    StatusTelegramConnecting,
    StatusTelegramRevoked,
    StatusTelegramOffline,
    ErrorInvalidApiId,
    ErrorPassphraseTooShort,
    ErrorPassphraseMismatch,
    ErrorEmptyField,
    LoadingStartingQr,
    LoadingSendingCode,
    LoadingVerifyingCode,
    LoadingVerifying2fa,
    LoadingListingChannels,
    LoadingCreatingChannel,
    LoadingCreatingVault,
    LoadingUnlockingVault,
    StatusChannelLocalOnly,
    StatusChannelConnectedPrefix,
    StatusIndexReady,
    StatusIndexSynced,
    ActionNewFolder,
    ExplorerSearchPlaceholder,
    ExplorerViewTable,
    ExplorerViewGallery,
    ExplorerEmptyVaultTitle,
    ExplorerEmptyVaultBody,
    ExplorerColName,
    ExplorerColSize,
    ExplorerColType,
    ExplorerColActions,
    ActionDownload,
    ActionRename,
    ActionDetails,
    ActionDelete,
    DialogNewFolderTitle,
    DialogNewFolderPlaceholder,
    DialogRenameTitle,
    DialogDetailsTitle,
    DialogDeleteConfirmTitle,
    DialogDeleteConfirmBody,
    ActionMoveToTrash,
    ActionRestore,
    ActionDeletePermanently,
    ActionEmptyTrash,
    DialogDeletePermanentCheckbox,
    DialogDeletePermanentWarning,
    DialogPurgeConfirmTitle,
    DialogEmptyTrashTitle,
    DialogEmptyTrashBody,
    TrashInfoBanner,
    TrashEmptyTitle,
    TrashEmptyBody,
    TrashColOriginalLocation,
    TrashColDeletedAt,
    TrashFolderSummaryItems,
    ActionCreate,
    ActionSave,
    ActionCancel,
    ExplorerTypeFolder,
    ExplorerTypeFile,
    ExplorerRootBreadcrumb,
    ExplorerEncryptedBadge,
    ActionPause,
    ActionResume,
    ActionCancelTransfer,
    ActionClearFinished,
    TransferStatusQueued,
    TransferStatusRunning,
    TransferStatusPaused,
    TransferStatusFloodWait,
    TransferStatusCompleted,
    TransferStatusFailed,
    TransferStatusCancelled,
    TransferSummaryActive,
    SettingsBackupLabel,
    SettingsBackupNever,
    ActionBackupIndexNow,
    SettingsBackupInProgress,
    OnboardingSnapshotFoundTitle,
    OnboardingSnapshotFoundBody,
    OnboardingRestoreVault,
    OnboardingRestoreSubmit,
    LoadingRestoringVault,
    LoadingBackingUpIndex,
    DriveStatusMounted,
    DriveStatusMounting,
    ActionMountDrive,
    ActionUnmountDrive,
    ActionOpenDrive,
    ActionClearCache,
    DriveCacheUsed,
    DriveReadonlyBadge,
    DriveReadWriteBadge,
    DriveNeedsUnlockNote,
    DriveDriverInstallHint,
    SettingsTabGeneral,
    SettingsTabDrive,
    SettingsTabBots,
    SettingsTabSecurity,
    SettingsTabAbout,
    SettingsGroupAppearance,
    SettingsGroupSystem,
    SettingsGroupAboutInfo,
    SettingsDriveLetterLabel,
    SettingsVolumeLabel,
    SettingsCacheLimitLabel,
    SettingsAutoMountLabel,
    SettingsReadOnlyMountLabel,
    SettingsReadOnlyMountHint,
    SettingsMinimizeToTrayLabel,
    SettingsLaunchAtStartupLabel,
    SettingsBotsHint,
    SettingsBotNamePlaceholder,
    SettingsBotTokenPlaceholder,
    SettingsBotApiHashPlaceholder,
    ActionAddBot,
    ActionRemoveBot,
    ActionTestBot,
    SettingsBotsEmpty,
    SettingsBotStatusActive,
    SettingsBotStatusFloodWait,
    SettingsBotStatusDisabled,
    SettingsBotStatusError,
    SettingsBotLimitReached,
    SettingsBotsRegisteredTitle,
    SettingsBotAddCardTitle,
    SettingsBotNameLabel,
    SettingsBotTokenLabel,
    SettingsBotApiHashLabel,
    SettingsBotAddAdminNote,
    SettingsBotAddingStatus,
    SettingsBotAddingHint,
    SettingsBotTestingStatus,
    SettingsBotStatusConnected,
    SettingsBotStatusDisconnected,
    SettingsBotActiveDownloads,
    SettingsBotTokenRequired,
    SettingsBotApiHashRequired,
    SettingsBotAddedSuccess,
    SettingsBotAddedChannelWarning,
    SettingsBotTestSuccess,
    SettingsSaveDrive,
    ActionOpenInDrive,
    TrayOpenApp,
    TrayMountDrive,
    TrayUnmountDrive,
    TrayPauseTransfers,
    TrayResumeTransfers,
    TrayQuit,
    LeaveTitle,
    LeaveWriting,
    LeaveWaitingUnmount,
    LeaveWaitingLock,
    LeaveWaitingQuit,
    DriveUploadsWaiting,
    DriveUploadsFailed,
    ActionRetryUploads,
    SettingsEnabled,
    SettingsDisabled,
    SettingsUploadConnectionsLabel,
    SettingsUploadConnectionsHint,
    AppWindowTitle,
    VaultSummaryTitle,
    VaultStatActiveFiles,
    VaultStatFolders,
    VaultStatTelegramStored,
    VaultStatDedupSaved,
    VaultStatTrash,
    VaultStatCloudNote,
    StatusFileUnit,
    StatusFolderUnit,
    ExplorerViewSummaryItems,
    ActionMoveTo,
    ActionOpenPreview,
    ActionOpenFolder,
    ActionCopyText,
    ViewerLoading,
    ViewerZoomIn,
    ViewerZoomOut,
    ViewerZoomFit,
    ViewerRotate,
    ViewerPrev,
    ViewerNext,
    ViewerPrevPage,
    ViewerNextPage,
    ViewerPage,
    ViewerPdfLocked,
    ViewerPlay,
    ViewerPause,
    ViewerMute,
    ViewerUnmute,
    ViewerSeek,
    ViewerVolume,
    ViewerFullscreen,
    ViewerExitFullscreen,
    ViewerPlayerMissing,
    ViewerNotUtf8,
    ViewerUnsupportedHint,
    ViewerTooLargeHint,
    ViewerLoadError,
    DialogMoveSearchPlaceholder,
    DialogMoveConfirm,
    DialogMoveNoMatch,
    DialogMoveCurrentLocation,
    ExplorerMoveRenamed,
    ExplorerMoveErrorCycle,
    ExplorerMoveError,
    ExplorerSelectedCount,
    ActionSelectAll,
    ActionClearSelection,
    ExplorerDropZoneUploadTo,
    ExplorerDropZoneEmptyHint,
    ExplorerDropZoneOfflineBlocked,
    ExplorerDropZoneTrashBlocked,
    ExplorerDropZoneSelfDriveBlocked,
    SecurityChangePassphraseTitle,
    SecurityOldPassphraseLabel,
    SecurityNewPassphraseLabel,
    SecurityConfirmPassphraseLabel,
    SecurityChangePassphraseAction,
    SecurityPassphraseChanged,
    SecurityPassphraseTooShort,
    SecurityPassphraseMismatch,
    SecurityPassphraseRequired,
    SecurityExportRecoveryTitle,
    SecurityExportRecoveryHint,
    SecurityExportRecoveryPassphraseLabel,
    SecurityRevealRecoveryAction,
    SecurityHideRecoveryAction,
    SecurityRecoveryKeyWarning,
    UpdateSectionTitle,
    UpdateCurrentVersionLabel,
    UpdateInstallModeLabel,
    UpdateAutoCheckLabel,
    UpdateCheckNowAction,
    UpdateCheckingStatus,
    UpdateUpToDateStatus,
    UpdateAvailableTitle,
    UpdateBadgeAvailable,
    UpdateDownloadInstallAction,
    UpdateDownloadingStatus,
    UpdateVerifyingStatus,
    UpdateReadyRestartAction,
    UpdateSkipVersionAction,
    UpdateOpenReleaseAction,
    UpdateActiveTransfersWarning,
    UpdateConfirmInstallTitle,
    UpdateConfirmInstallAction,
    UpdateCancelAction,
    UpdateBannerViewDetails,
    UpdateDismissAction,
    UpdateErrorPrefix,
    UpdateNoReleaseNotes,
}

impl TextKey {
    pub const ALL: &'static [Self] = &[
        Self::AppTitle,
        Self::AppTagline,
        Self::NavSectionTitle,
        Self::NavAllFiles,
        Self::NavPhotos,
        Self::NavVideos,
        Self::NavIsoArchives,
        Self::NavTrash,
        Self::DrivePanelTitle,
        Self::DriveLetterLabel,
        Self::DriveStatusUnmounted,
        Self::DriveStatusReady,
        Self::DriveStatusDriverMissing,
        Self::DriveCacheSummary,
        Self::DriveMountScheduledNote,
        Self::ActionUploadFiles,
        Self::ActionUploadFolder,
        Self::ActionSettings,
        Self::ActionSwitchLanguage,
        Self::ActionToggleTheme,
        Self::ActionClose,
        Self::ActionUnmountDisabled,
        Self::ExplorerEmptyTitle,
        Self::ExplorerEmptyBody,
        Self::ExplorerFilterAllDesc,
        Self::ExplorerFilterPhotosDesc,
        Self::ExplorerFilterVideosDesc,
        Self::ExplorerFilterIsoDesc,
        Self::ExplorerFilterTrashDesc,
        Self::ExplorerPhaseNote,
        Self::TransferQueueTitle,
        Self::TransferQueueEmpty,
        Self::StatusChannelDisconnected,
        Self::StatusBotPoolCount,
        Self::StatusIndexPending,
        Self::StatusEngineReady,
        Self::StatusEngineStarting,
        Self::SettingsDialogTitle,
        Self::SettingsDescription,
        Self::SettingsLanguageLabel,
        Self::SettingsThemeLabel,
        Self::SettingsThemeDark,
        Self::SettingsThemeLight,
        Self::SettingsDriverLabel,
        Self::SettingsLicenseLabel,
        Self::SettingsRepoNote,
        Self::SettingsWarningNote,
        Self::NotificationPhaseOneTitle,
        Self::NotificationPhaseOneBody,
        Self::ActionLockVault,
        Self::ActionCopyRecoveryKey,
        Self::ActionCopied,
        Self::ActionUnlockVault,
        Self::ActionNext,
        Self::ActionBack,
        Self::ActionEnterWorkspace,
        Self::OnboardingTitle,
        Self::OnboardingSubtitle,
        Self::OnboardingStepLanguage,
        Self::OnboardingStepTelegram,
        Self::OnboardingStepChannel,
        Self::OnboardingStepSecurity,
        Self::OnboardingDisclaimerTitle,
        Self::OnboardingDisclaimerBody,
        Self::OnboardingTelegramHint,
        Self::OnboardingApiIdLabel,
        Self::OnboardingApiHashLabel,
        Self::OnboardingLoginMethodQr,
        Self::OnboardingLoginMethodPhone,
        Self::OnboardingShowQr,
        Self::OnboardingQrInstructions,
        Self::OnboardingQrWaiting,
        Self::OnboardingCancelQr,
        Self::OnboardingSwitchToPhone,
        Self::OnboardingPhoneLabel,
        Self::OnboardingCodeLabel,
        Self::OnboardingPassword2faLabel,
        Self::OnboardingSendCode,
        Self::OnboardingVerifyCode,
        Self::OnboardingVerify2fa,
        Self::OnboardingSkipTelegram,
        Self::OnboardingChannelHint,
        Self::OnboardingChannelAvatarNote,
        Self::OnboardingChannelTitleLabel,
        Self::OnboardingCreateChannel,
        Self::OnboardingRefreshChannels,
        Self::OnboardingNoChannelsYet,
        Self::OnboardingChannelSelected,
        Self::OnboardingPassphraseLabel,
        Self::OnboardingPassphraseConfirmLabel,
        Self::OnboardingPassphraseHint,
        Self::OnboardingCreateVault,
        Self::OnboardingRecoveryTitle,
        Self::OnboardingRecoveryBody,
        Self::OnboardingRecoveryConfirm,
        Self::UnlockTitle,
        Self::UnlockSubtitle,
        Self::UnlockPassphraseLabel,
        Self::UnlockRecoveryLabel,
        Self::UnlockUseRecoveryKey,
        Self::UnlockUsePassphrase,
        Self::UnlockChannelLabel,
        Self::UnlockSessionRevokedNote,
        Self::BannerSessionRevokedTitle,
        Self::BannerSessionRevokedBody,
        Self::BannerSessionOfflineBody,
        Self::ActionReconnectTelegram,
        Self::ActionRetryConnect,
        Self::ReconnectTitle,
        Self::ReconnectSubtitle,
        Self::StatusTelegramConnecting,
        Self::StatusTelegramRevoked,
        Self::StatusTelegramOffline,
        Self::ErrorInvalidApiId,
        Self::ErrorPassphraseTooShort,
        Self::ErrorPassphraseMismatch,
        Self::ErrorEmptyField,
        Self::LoadingStartingQr,
        Self::LoadingSendingCode,
        Self::LoadingVerifyingCode,
        Self::LoadingVerifying2fa,
        Self::LoadingListingChannels,
        Self::LoadingCreatingChannel,
        Self::LoadingCreatingVault,
        Self::LoadingUnlockingVault,
        Self::StatusChannelLocalOnly,
        Self::StatusChannelConnectedPrefix,
        Self::StatusIndexReady,
        Self::StatusIndexSynced,
        Self::ActionNewFolder,
        Self::ExplorerSearchPlaceholder,
        Self::ExplorerViewTable,
        Self::ExplorerViewGallery,
        Self::ExplorerEmptyVaultTitle,
        Self::ExplorerEmptyVaultBody,
        Self::ExplorerColName,
        Self::ExplorerColSize,
        Self::ExplorerColType,
        Self::ExplorerColActions,
        Self::ActionDownload,
        Self::ActionRename,
        Self::ActionDetails,
        Self::ActionDelete,
        Self::DialogNewFolderTitle,
        Self::DialogNewFolderPlaceholder,
        Self::DialogRenameTitle,
        Self::DialogDetailsTitle,
        Self::DialogDeleteConfirmTitle,
        Self::DialogDeleteConfirmBody,
        Self::ActionMoveToTrash,
        Self::ActionRestore,
        Self::ActionDeletePermanently,
        Self::ActionEmptyTrash,
        Self::DialogDeletePermanentCheckbox,
        Self::DialogDeletePermanentWarning,
        Self::DialogPurgeConfirmTitle,
        Self::DialogEmptyTrashTitle,
        Self::DialogEmptyTrashBody,
        Self::TrashInfoBanner,
        Self::TrashEmptyTitle,
        Self::TrashEmptyBody,
        Self::TrashColOriginalLocation,
        Self::TrashColDeletedAt,
        Self::TrashFolderSummaryItems,
        Self::ActionCreate,
        Self::ActionSave,
        Self::ActionCancel,
        Self::ExplorerTypeFolder,
        Self::ExplorerTypeFile,
        Self::ExplorerRootBreadcrumb,
        Self::ExplorerEncryptedBadge,
        Self::ActionPause,
        Self::ActionResume,
        Self::ActionCancelTransfer,
        Self::ActionClearFinished,
        Self::TransferStatusQueued,
        Self::TransferStatusRunning,
        Self::TransferStatusPaused,
        Self::TransferStatusFloodWait,
        Self::TransferStatusCompleted,
        Self::TransferStatusFailed,
        Self::TransferStatusCancelled,
        Self::TransferSummaryActive,
        Self::SettingsBackupLabel,
        Self::SettingsBackupNever,
        Self::ActionBackupIndexNow,
        Self::SettingsBackupInProgress,
        Self::OnboardingSnapshotFoundTitle,
        Self::OnboardingSnapshotFoundBody,
        Self::OnboardingRestoreVault,
        Self::OnboardingRestoreSubmit,
        Self::LoadingRestoringVault,
        Self::LoadingBackingUpIndex,
        Self::DriveStatusMounted,
        Self::DriveStatusMounting,
        Self::ActionMountDrive,
        Self::ActionUnmountDrive,
        Self::ActionOpenDrive,
        Self::ActionClearCache,
        Self::DriveCacheUsed,
        Self::DriveReadonlyBadge,
        Self::DriveReadWriteBadge,
        Self::DriveNeedsUnlockNote,
        Self::DriveDriverInstallHint,
        Self::SettingsTabGeneral,
        Self::SettingsTabDrive,
        Self::SettingsTabBots,
        Self::SettingsTabSecurity,
        Self::SettingsTabAbout,
        Self::SettingsGroupAppearance,
        Self::SettingsGroupSystem,
        Self::SettingsGroupAboutInfo,
        Self::SettingsDriveLetterLabel,
        Self::SettingsVolumeLabel,
        Self::SettingsCacheLimitLabel,
        Self::SettingsAutoMountLabel,
        Self::SettingsReadOnlyMountLabel,
        Self::SettingsReadOnlyMountHint,
        Self::SettingsMinimizeToTrayLabel,
        Self::SettingsLaunchAtStartupLabel,
        Self::SettingsBotsHint,
        Self::SettingsBotNamePlaceholder,
        Self::SettingsBotTokenPlaceholder,
        Self::SettingsBotApiHashPlaceholder,
        Self::ActionAddBot,
        Self::ActionRemoveBot,
        Self::ActionTestBot,
        Self::SettingsBotsEmpty,
        Self::SettingsBotStatusActive,
        Self::SettingsBotStatusFloodWait,
        Self::SettingsBotStatusDisabled,
        Self::SettingsBotStatusError,
        Self::SettingsBotLimitReached,
        Self::SettingsBotsRegisteredTitle,
        Self::SettingsBotAddCardTitle,
        Self::SettingsBotNameLabel,
        Self::SettingsBotTokenLabel,
        Self::SettingsBotApiHashLabel,
        Self::SettingsBotAddAdminNote,
        Self::SettingsBotAddingStatus,
        Self::SettingsBotAddingHint,
        Self::SettingsBotTestingStatus,
        Self::SettingsBotStatusConnected,
        Self::SettingsBotStatusDisconnected,
        Self::SettingsBotActiveDownloads,
        Self::SettingsBotTokenRequired,
        Self::SettingsBotApiHashRequired,
        Self::SettingsBotAddedSuccess,
        Self::SettingsBotAddedChannelWarning,
        Self::SettingsBotTestSuccess,
        Self::SettingsSaveDrive,
        Self::ActionOpenInDrive,
        Self::TrayOpenApp,
        Self::TrayMountDrive,
        Self::TrayUnmountDrive,
        Self::TrayPauseTransfers,
        Self::TrayResumeTransfers,
        Self::TrayQuit,
        Self::LeaveTitle,
        Self::LeaveWriting,
        Self::LeaveWaitingUnmount,
        Self::LeaveWaitingLock,
        Self::LeaveWaitingQuit,
        Self::DriveUploadsWaiting,
        Self::DriveUploadsFailed,
        Self::ActionRetryUploads,
        Self::SettingsEnabled,
        Self::SettingsDisabled,
        Self::SettingsUploadConnectionsLabel,
        Self::SettingsUploadConnectionsHint,
        Self::AppWindowTitle,
        Self::VaultSummaryTitle,
        Self::VaultStatActiveFiles,
        Self::VaultStatFolders,
        Self::VaultStatTelegramStored,
        Self::VaultStatDedupSaved,
        Self::VaultStatTrash,
        Self::VaultStatCloudNote,
        Self::StatusFileUnit,
        Self::StatusFolderUnit,
        Self::ExplorerViewSummaryItems,
        Self::ActionMoveTo,
        Self::ActionOpenPreview,
        Self::ActionOpenFolder,
        Self::ActionCopyText,
        Self::ViewerLoading,
        Self::ViewerZoomIn,
        Self::ViewerZoomOut,
        Self::ViewerZoomFit,
        Self::ViewerRotate,
        Self::ViewerPrev,
        Self::ViewerNext,
        Self::ViewerPrevPage,
        Self::ViewerNextPage,
        Self::ViewerPage,
        Self::ViewerPdfLocked,
        Self::ViewerPlay,
        Self::ViewerPause,
        Self::ViewerMute,
        Self::ViewerUnmute,
        Self::ViewerSeek,
        Self::ViewerVolume,
        Self::ViewerFullscreen,
        Self::ViewerExitFullscreen,
        Self::ViewerPlayerMissing,
        Self::ViewerNotUtf8,
        Self::ViewerUnsupportedHint,
        Self::ViewerTooLargeHint,
        Self::ViewerLoadError,
        Self::DialogMoveSearchPlaceholder,
        Self::DialogMoveConfirm,
        Self::DialogMoveNoMatch,
        Self::DialogMoveCurrentLocation,
        Self::ExplorerMoveRenamed,
        Self::ExplorerMoveErrorCycle,
        Self::ExplorerMoveError,
        Self::ExplorerSelectedCount,
        Self::ActionSelectAll,
        Self::ActionClearSelection,
        Self::ExplorerDropZoneUploadTo,
        Self::ExplorerDropZoneEmptyHint,
        Self::ExplorerDropZoneOfflineBlocked,
        Self::ExplorerDropZoneTrashBlocked,
        Self::ExplorerDropZoneSelfDriveBlocked,
        Self::SecurityChangePassphraseTitle,
        Self::SecurityOldPassphraseLabel,
        Self::SecurityNewPassphraseLabel,
        Self::SecurityConfirmPassphraseLabel,
        Self::SecurityChangePassphraseAction,
        Self::SecurityPassphraseChanged,
        Self::SecurityPassphraseTooShort,
        Self::SecurityPassphraseMismatch,
        Self::SecurityPassphraseRequired,
        Self::SecurityExportRecoveryTitle,
        Self::SecurityExportRecoveryHint,
        Self::SecurityExportRecoveryPassphraseLabel,
        Self::SecurityRevealRecoveryAction,
        Self::SecurityHideRecoveryAction,
        Self::SecurityRecoveryKeyWarning,
        Self::UpdateSectionTitle,
        Self::UpdateCurrentVersionLabel,
        Self::UpdateInstallModeLabel,
        Self::UpdateAutoCheckLabel,
        Self::UpdateCheckNowAction,
        Self::UpdateCheckingStatus,
        Self::UpdateUpToDateStatus,
        Self::UpdateAvailableTitle,
        Self::UpdateBadgeAvailable,
        Self::UpdateDownloadInstallAction,
        Self::UpdateDownloadingStatus,
        Self::UpdateVerifyingStatus,
        Self::UpdateReadyRestartAction,
        Self::UpdateSkipVersionAction,
        Self::UpdateOpenReleaseAction,
        Self::UpdateActiveTransfersWarning,
        Self::UpdateConfirmInstallTitle,
        Self::UpdateConfirmInstallAction,
        Self::UpdateCancelAction,
        Self::UpdateBannerViewDetails,
        Self::UpdateDismissAction,
        Self::UpdateErrorPrefix,
        Self::UpdateNoReleaseNotes,
    ];
}

/// Mengembalikan teks terlokalisasi untuk kombinasi `locale` dan `key`.
pub fn t(locale: Locale, key: TextKey) -> &'static str {
    match locale {
        Locale::Id => translate_id(key),
        Locale::En => translate_en(key),
    }
}

/// Membantu menerjemahkan `key` sesuai locale aktif di `App`.
pub fn tr(cx: &App, key: TextKey) -> &'static str {
    t(current_locale(cx), key)
}

fn translate_id(key: TextKey) -> &'static str {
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
        TextKey::ExplorerColType => "Tipe",
        TextKey::ExplorerColActions => "Aksi",
        TextKey::ActionDownload => "Unduh",
        TextKey::ActionRename => "Ganti Nama",
        TextKey::ActionDetails => "Detail",
        TextKey::ActionDelete => "Hapus",
        TextKey::DialogNewFolderTitle => "Buat Folder Baru",
        TextKey::DialogNewFolderPlaceholder => "Nama folder…",
        TextKey::DialogRenameTitle => "Ganti Nama Item",
        TextKey::DialogDetailsTitle => "Detail Enkripsi & File",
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
            "Item akan dihapus permanen dari indeks lokal dan snapshot lama akan dibersihkan. Pesan di Telegram dihapus bila tidak dipakai file lain atau packfile; jika sedang offline, penghapusan otomatis diantrekan."
        }
        TextKey::DialogPurgeConfirmTitle => "Hapus permanen item ini?",
        TextKey::DialogEmptyTrashTitle => "Kosongkan seluruh Sampah?",
        TextKey::DialogEmptyTrashBody => {
            "Seluruh item di Sampah akan dihapus permanen beserta blob orphan di Telegram dan snapshot indeks lama. Tindakan ini tidak bisa dibatalkan."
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
            "Nama yang sama sudah ada di folder tujuan. Dipindahkan dengan nama baru:"
        }
        TextKey::ExplorerMoveErrorCycle => {
            "Folder tidak bisa dipindahkan ke dirinya sendiri atau ke subfoldernya"
        }
        TextKey::ExplorerMoveError => "Gagal memindahkan:",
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
        TextKey::UpdateNoReleaseNotes => "Tidak ada catatan rilis tambahan.",
    }
}

fn translate_en(key: TextKey) -> &'static str {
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
        TextKey::ExplorerColType => "Type",
        TextKey::ExplorerColActions => "Actions",
        TextKey::ActionDownload => "Download",
        TextKey::ActionRename => "Rename",
        TextKey::ActionDetails => "Details",
        TextKey::ActionDelete => "Delete",
        TextKey::DialogNewFolderTitle => "Create New Folder",
        TextKey::DialogNewFolderPlaceholder => "Folder name…",
        TextKey::DialogRenameTitle => "Rename Item",
        TextKey::DialogDetailsTitle => "Encryption & File Details",
        TextKey::DialogDeleteConfirmTitle => "Delete this item?",
        TextKey::DialogDeleteConfirmBody => {
            "The item will be moved to Trash and can be restored anytime. Encrypted blobs in Telegram remain intact until permanently deleted."
        }
        TextKey::ActionMoveToTrash => "Move to Trash",
        TextKey::ActionRestore => "Restore",
        TextKey::ActionDeletePermanently => "Delete Permanently",
        TextKey::ActionEmptyTrash => "Empty Trash",
        TextKey::DialogDeletePermanentCheckbox => {
            "Delete permanently (also delete from Telegram, cannot be undone)"
        }
        TextKey::DialogDeletePermanentWarning => {
            "The item will be permanently removed from the local index and old snapshots will be purged. Telegram messages are deleted when no other file or packfile references them; if offline, deletion is queued automatically."
        }
        TextKey::DialogPurgeConfirmTitle => "Permanently delete this item?",
        TextKey::DialogEmptyTrashTitle => "Empty entire Trash?",
        TextKey::DialogEmptyTrashBody => {
            "All items in Trash will be permanently deleted along with orphan blobs in Telegram and old index snapshots. This cannot be undone."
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
            "That name was already taken in the destination folder. Moved with a new name:"
        }
        TextKey::ExplorerMoveErrorCycle => {
            "A folder cannot be moved into itself or its own subfolder"
        }
        TextKey::ExplorerMoveError => "Could not move:",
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
        TextKey::UpdateNoReleaseNotes => "No additional release notes.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_translation_keys_are_populated_and_clean() {
        for &key in TextKey::ALL {
            let id = t(Locale::Id, key);
            let en = t(Locale::En, key);
            assert!(!id.trim().is_empty(), "empty Indonesian text for {key:?}");
            assert!(!en.trim().is_empty(), "empty English text for {key:?}");
            assert!(
                !id.contains("..."),
                "use Unicode ellipsis '…' instead of '...' in ID for {key:?}"
            );
            assert!(
                !en.contains("..."),
                "use Unicode ellipsis '…' instead of '...' in EN for {key:?}"
            );
        }
        assert!(!t(Locale::Id, TextKey::SettingsRepoNote).contains("v0.1.0"));
        assert!(!t(Locale::En, TextKey::SettingsRepoNote).contains("v0.1.0"));
        assert!(!t(Locale::Id, TextKey::SettingsRepoNote).contains("Fase"));
        assert!(!t(Locale::En, TextKey::SettingsRepoNote).contains("Phase"));
    }

    #[test]
    fn default_locale_is_indonesian_and_toggles() {
        assert_eq!(Locale::default(), Locale::Id);
        assert_eq!(Locale::Id.toggle(), Locale::En);
        assert_eq!(Locale::En.toggle(), Locale::Id);
    }
}
