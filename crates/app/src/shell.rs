//! Shell desktop utama NusaDisk yang menyusun layar Onboarding, Unlock Screen,
//! atau Workspace utama berdasarkan `VaultState` dan menjembatani event
//! asinkron dari `nusadisk-core` (Tokio) ke GPUI.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::{
    AppContext as _, Context, Entity, FontWeight, IntoElement, ParentElement as _, Render,
    Styled as _, Task, Window,
    assets::IconName as LucideIcon,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, ThemeMode,
        WindowExt as _,
        alert::Alert,
        button::{Button, ButtonVariants as _},
        dialog::DialogFooter,
        h_flex,
        resizable::{ResizableState, resizable_panel, v_resizable},
        scroll::ScrollableElement as _,
        status_bar::StatusBar,
        v_flex,
    },
    div, img,
    prelude::FluentBuilder as _,
    px,
};
use nusadisk_core::{
    APP_VERSION, EngineCommand, EngineEvent, EngineHandle, EngineStatus, InstallMode, UpdateState,
    VaultStats, VfsSettings,
    db::{DriveBacklog, TransferStatus, VaultDb},
    launch_verified_update,
    telegram::TelegramSessionState,
    vault::VaultState,
};
use nusadisk_explorer::{ExplorerPanel, MediaSource};
use nusadisk_settings::{OnboardingView, SettingsDialogView, UnlockView, open_settings_dialog};
use nusadisk_shared::{
    ExplorerFilter, TextKey, apply_nusadisk_theme, current_locale, format_bytes, set_locale, tr,
};
use nusadisk_transfers::TransferPanel;
use nusadisk_vfs::{
    MountConfig, MountState, VfsController, build_virtual_path_for_node, is_winfsp_installed,
    open_media_stream, read_vault_file,
};
use tracing::{debug, error, info, warn};

use crate::assets::{BRAND_MARK_DARK_PATH, BRAND_MARK_LIGHT_PATH};
use crate::tray::{
    TrayAction, TrayController, apply_launch_at_startup, extract_hwnd, hide_window_hwnd,
    open_https_url_in_browser, open_path_in_windows, show_window_hwnd,
};

/// Tindakan yang memutus drive virtual.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Leave {
    Unmount,
    Lock,
    Quit,
}

/// Root view aplikasi desktop NusaDisk (dibungkus otomatis oleh `Root` lewat
/// `gpui_kit::open_window`).
pub struct NusaDiskShell {
    engine: Arc<EngineHandle>,
    vfs: Arc<Mutex<VfsController>>,
    vfs_settings: VfsSettings,
    explorer: Entity<ExplorerPanel>,
    transfers: Entity<TransferPanel>,
    settings_view: Entity<SettingsDialogView>,
    vertical_split: Entity<ResizableState>,
    onboarding: Entity<OnboardingView>,
    unlock: Entity<UnlockView>,
    vault_state: VaultState,
    telegram_session: TelegramSessionState,
    saved_api_id: Option<i32>,
    onboarding_hold: bool,
    reconnecting_telegram: bool,
    last_snapshot_at: Option<i64>,
    backup_in_progress: bool,
    transfers_paused: bool,
    active_transfer_count: usize,
    trash_count: usize,
    drive_backlog: DriveBacklog,
    update_state: UpdateState,
    update_banner_dismissed: bool,
    auto_update_triggered: bool,
    engine_status: Option<EngineStatus>,
    winfsp_available: bool,
    quitting_flag: Arc<AtomicBool>,
    minimize_to_tray_flag: Arc<AtomicBool>,
    tray: Option<TrayController>,
    _event_task: Task<()>,
    _tray_task: Option<Task<()>>,
    _update_check_task: Option<Task<()>>,
}

impl NusaDiskShell {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let engine =
            Arc::new(EngineHandle::start().expect("nusadisk-core Tokio engine must start"));
        let events = engine.events();
        let vfs = Arc::new(Mutex::new(VfsController::default()));
        let vfs_settings = VfsSettings::default();
        let make_sender = |engine: &Arc<EngineHandle>, label: &'static str| {
            let engine = Arc::clone(engine);
            Rc::new(move |cmd: EngineCommand| {
                if let Err(err) = engine.send(cmd) {
                    error!(
                        ?err,
                        target = label,
                        "failed to send command to core engine"
                    );
                }
            })
        };

        let send_for_explorer = make_sender(&engine, "explorer");
        let send_for_transfers = make_sender(&engine, "transfers");
        let send_for_settings = make_sender(&engine, "settings");
        let explorer = cx.new(|cx| {
            let mut panel = ExplorerPanel::new(send_for_explorer, window, cx);
            let read_handle = engine.read_handle();
            let vfs_ref = Arc::clone(&vfs);
            panel.set_open_in_drive_handler(Rc::new(move |node_id| {
                let drive = vfs_ref.lock().ok().and_then(|v| v.mounted_drive_letter());
                let Some(letter) = drive else {
                    return;
                };
                if let Ok(db) = VaultDb::open(read_handle.db_path())
                    && let Ok(Some(rel)) = build_virtual_path_for_node(&db, &node_id)
                {
                    open_path_in_windows(&PathBuf::from(format!("{letter}:\\{rel}")));
                }
            }));
            let read_handle = engine.read_handle();
            let vfs_ref = Arc::clone(&vfs);
            panel.set_read_file_handler(Rc::new(move |node_id, max_bytes| {
                let reader = vfs_ref.lock().ok().map(|v| v.reader());
                let read = reader.map(|r| read_vault_file(&read_handle, r, node_id, max_bytes));
                Box::pin(async move {
                    let read = read.ok_or("cache lock poisoned")?;
                    read.await.map_err(|err| err.to_string())
                })
            }));
            let read_handle = engine.read_handle();
            let vfs_ref = Arc::clone(&vfs);
            panel.set_open_media_handler(Rc::new(move |node_id| {
                let reader = vfs_ref.lock().ok().map(|v| v.reader());
                let open = reader.map(|r| open_media_stream(&read_handle, r, node_id));
                Box::pin(async move {
                    let open = open.ok_or("cache lock poisoned")?;
                    let stream = open.await.map_err(|err| err.to_string())?;
                    Ok(MediaSource {
                        url: stream.url().to_owned(),
                        take_error: Box::new(move || stream.take_error()),
                    })
                })
            }));
            panel
        });
        let transfers = cx.new(|cx| TransferPanel::new(send_for_transfers, cx));
        let on_clear_cache = {
            let vfs_ref = Arc::clone(&vfs);
            Rc::new(move || {
                if let Ok(v) = vfs_ref.lock() {
                    v.clear_cache();
                }
            })
        };
        let on_save_vfs = {
            let engine_ref = Arc::clone(&engine);
            Rc::new(move |settings: VfsSettings| {
                if let Err(err) = apply_launch_at_startup(settings.launch_at_startup) {
                    warn!(?err, "failed to update Windows startup registry entry");
                }
                if let Err(err) = engine_ref.send(EngineCommand::SaveVfsSettings { settings }) {
                    error!(?err, "failed to save VFS settings");
                }
            })
        };
        let on_open_url = Rc::new(|url: String| {
            open_https_url_in_browser(&url);
        });
        let on_install_ready_update = {
            let shell_entity = cx.entity();
            Rc::new(move |window: &mut Window, cx: &mut gpui_kit::App| {
                shell_entity.update(cx, |shell, cx| {
                    shell.prompt_or_install_ready_update(window, cx);
                });
            })
        };
        let settings_view = cx.new(|cx| {
            SettingsDialogView::new(
                vfs_settings.clone(),
                send_for_settings,
                on_clear_cache,
                on_save_vfs,
                on_open_url,
                on_install_ready_update,
                window,
                cx,
            )
        });
        let vertical_split = cx.new(|_| ResizableState::default());
        let winfsp_available = is_winfsp_installed();

        let send_for_onboarding = make_sender(&engine, "onboarding");
        let on_complete = {
            let shell_entity = cx.entity();
            Rc::new(move |cx: &mut gpui_kit::App| {
                let shell_entity = shell_entity.clone();
                cx.defer(move |cx| {
                    shell_entity.update(cx, |shell, cx| {
                        shell.onboarding_hold = false;
                        shell.reconnecting_telegram = false;
                        cx.notify();
                    });
                });
            })
        };
        let onboarding =
            cx.new(|cx| OnboardingView::new(send_for_onboarding, on_complete, window, cx));

        let send_for_unlock = make_sender(&engine, "unlock");
        let unlock = cx.new(|cx| UnlockView::new(send_for_unlock, window, cx));

        let window_hwnd = extract_hwnd(window);
        let window_was_maximized = Arc::new(AtomicBool::new(false));
        let quitting_flag = Arc::new(AtomicBool::new(false));
        let minimize_to_tray_flag = Arc::new(AtomicBool::new(vfs_settings.minimize_to_tray));

        {
            let quitting = Arc::clone(&quitting_flag);
            let min_tray = Arc::clone(&minimize_to_tray_flag);
            let was_maximized_close = Arc::clone(&window_was_maximized);
            let vfs_close = Arc::clone(&vfs);
            let engine_close = Arc::clone(&engine);
            let shell = cx.entity().downgrade();
            window.on_window_should_close(cx, move |window, cx| {
                // Video selayar penuh: jangan sampai jendela kembali dari tray tanpa bingkai.
                if window.is_fullscreen() {
                    window.toggle_fullscreen();
                }
                if !quitting.load(Ordering::Acquire)
                    && min_tray.load(Ordering::Acquire)
                    && let Some(hwnd) = window_hwnd
                {
                    let was_max = hide_window_hwnd(hwnd);
                    was_maximized_close.store(was_max, Ordering::Release);
                    return false;
                }
                let warned = !quitting.load(Ordering::Acquire)
                    && shell
                        .update(cx, |shell, cx| {
                            shell.warn_before_leaving(Leave::Quit, window, cx)
                        })
                        .unwrap_or_default();
                if warned {
                    return false;
                }
                if let Ok(mut v) = vfs_close.lock() {
                    v.unmount();
                }
                let _ = engine_close.send(EngineCommand::Shutdown);
                true
            });
        }

        let (tray, tray_task) = if let Some((controller, rx)) = TrayController::new(
            tr(cx, TextKey::TrayOpenApp),
            &format!(
                "{} {}:",
                tr(cx, TextKey::TrayMountDrive),
                vfs_settings.drive_letter
            ),
            tr(cx, TextKey::TrayPauseTransfers),
            tr(cx, TextKey::TrayQuit),
        ) {
            let win_handle = window.window_handle();
            let tray_hwnd = window_hwnd;
            let tray_was_maximized = Arc::clone(&window_was_maximized);
            let task = cx.spawn(async move |this, cx| {
                while let Ok(action) = rx.recv().await {
                    if matches!(action, TrayAction::ShowWindow) {
                        if this.upgrade().is_none() {
                            break;
                        }
                        if let Some(hwnd) = tray_hwnd {
                            let was_max = tray_was_maximized.load(Ordering::Acquire);
                            show_window_hwnd(hwnd, was_max);
                        }
                        let _ = win_handle.update(cx, |_, window, _| {
                            window.activate_window();
                        });
                        continue;
                    }
                    // Peringatan hanya terlihat bila jendelanya tampil.
                    let Ok(warns) = this.update(cx, |shell, _| {
                        let leaves = match action {
                            TrayAction::Quit => true,
                            TrayAction::ToggleMount => shell.is_drive_mounted(),
                            _ => false,
                        };
                        leaves && shell.read_drive_backlog() != DriveBacklog::default()
                    }) else {
                        break;
                    };
                    if warns && let Some(hwnd) = tray_hwnd {
                        show_window_hwnd(hwnd, tray_was_maximized.load(Ordering::Acquire));
                    }
                    let updated = win_handle.update(cx, |_, window, cx| {
                        this.update(cx, |shell, cx| {
                            shell.handle_tray_action(action, window, cx);
                        })
                    });
                    if !matches!(updated, Ok(Ok(()))) {
                        break;
                    }
                }
            });
            (Some(controller), Some(task))
        } else {
            (None, None)
        };

        let event_task = cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let updated = this.update(cx, |shell, cx| {
                    shell.handle_engine_event(event, cx);
                });
                if updated.is_err() {
                    break;
                }
            }
        });

        let update_check_task = {
            let engine_ref = Arc::clone(&engine);
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                let _ = this.update(cx, |shell, _cx| {
                    if !shell.auto_update_triggered && shell.vfs_settings.auto_check_updates {
                        shell.auto_update_triggered = true;
                        let _ = engine_ref.send(EngineCommand::CheckForUpdates { force: false });
                    }
                });
            })
        };

        Self {
            engine,
            vfs,
            vfs_settings,
            explorer,
            transfers,
            settings_view,
            vertical_split,
            onboarding,
            unlock,
            vault_state: VaultState::NeedsOnboarding,
            telegram_session: TelegramSessionState::Disconnected,
            saved_api_id: None,
            onboarding_hold: false,
            reconnecting_telegram: false,
            last_snapshot_at: None,
            backup_in_progress: false,
            transfers_paused: false,
            active_transfer_count: 0,
            trash_count: 0,
            drive_backlog: DriveBacklog::default(),
            update_state: UpdateState::Idle,
            update_banner_dismissed: false,
            auto_update_triggered: false,
            engine_status: None,
            winfsp_available,
            quitting_flag,
            minimize_to_tray_flag,
            tray,
            _event_task: event_task,
            _tray_task: tray_task,
            _update_check_task: Some(update_check_task),
        }
    }

    fn sync_tray_labels(&self, cx: &gpui_kit::App) {
        let Some(ref tray) = self.tray else {
            return;
        };
        let mounted = self.vfs.lock().ok().and_then(|v| v.mounted_drive_letter());
        let mount_label = if let Some(letter) = mounted {
            format!("{} {letter}:", tr(cx, TextKey::TrayUnmountDrive))
        } else {
            format!(
                "{} {}:",
                tr(cx, TextKey::TrayMountDrive),
                self.vfs_settings.drive_letter
            )
        };
        let pause_label = if self.transfers_paused {
            tr(cx, TextKey::TrayResumeTransfers)
        } else {
            tr(cx, TextKey::TrayPauseTransfers)
        };
        tray.update_labels(tr(cx, TextKey::TrayOpenApp), &mount_label, pause_label);
    }

    fn handle_tray_action(
        &mut self,
        action: TrayAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            TrayAction::ShowWindow => {
                // Ditangani langsung di `tray_task` di luar borrow GPUI `App`.
            }
            TrayAction::ToggleMount => self.press_mount_button(window, cx),
            TrayAction::ToggleTransfers => {
                self.transfers_paused = !self.transfers_paused;
                let cmd = if self.transfers_paused {
                    EngineCommand::PauseAllTransfers
                } else {
                    EngineCommand::ResumeAllTransfers
                };
                if let Err(err) = self.engine.send(cmd) {
                    error!(?err, "failed to toggle transfer queue from tray");
                }
                self.sync_tray_labels(cx);
                cx.notify();
            }
            TrayAction::Quit => self.request_leave(Leave::Quit, window, cx),
        }
    }

    fn is_drive_mounted(&self) -> bool {
        self.vfs
            .lock()
            .is_ok_and(|v| v.mounted_drive_letter().is_some())
    }

    fn press_mount_button(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_drive_mounted() {
            self.request_leave(Leave::Unmount, window, cx);
        } else {
            self.toggle_mount_drive(cx);
        }
    }

    /// Menjalankan `leave`, setelah persetujuan bila masih ada file yang belum
    /// terunggah.
    fn request_leave(&mut self, leave: Leave, window: &mut Window, cx: &mut Context<Self>) {
        if !self.warn_before_leaving(leave, window, cx) {
            self.leave(leave, window, cx);
        }
    }

    fn leave(&mut self, leave: Leave, window: &mut Window, cx: &mut Context<Self>) {
        match leave {
            // Bisa sudah dilepas dari tray selagi dialog terbuka.
            Leave::Unmount if self.is_drive_mounted() => self.toggle_mount_drive(cx),
            Leave::Unmount => {}
            Leave::Lock => self.lock_vault(window, cx),
            Leave::Quit => {
                self.quitting_flag.store(true, Ordering::Release);
                if let Ok(mut v) = self.vfs.lock() {
                    v.unmount();
                }
                let _ = self.engine.send(EngineCommand::Shutdown);
                cx.quit();
            }
        }
    }

    /// File dari drive yang belum terunggah; kosong selama vault terkunci karena
    /// tidak ada yang sedang ditulis atau diunggah.
    // ponytail: dibaca langsung di thread UI (~12 ms untuk 10 ribu file); pindahkan
    // ke event engine bila terasa.
    fn read_drive_backlog(&self) -> DriveBacklog {
        if !matches!(self.vault_state, VaultState::Unlocked { .. }) {
            return DriveBacklog::default();
        }
        VaultDb::open_existing(self.engine.read_handle().db_path())
            .and_then(|db| db.drive_backlog())
            .unwrap_or_else(|err| {
                warn!(?err, "failed to count files waiting for upload");
                DriveBacklog::default()
            })
    }

    /// Menampilkan peringatan sebelum `leave`; `false` bila tidak perlu.
    fn warn_before_leaving(
        &mut self,
        leave: Leave,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let backlog = self.read_drive_backlog();
        if backlog == DriveBacklog::default() {
            return false;
        }
        // Menekan tombol tutup berulang kali tidak boleh menumpuk dialog.
        window.close_all_dialogs(cx);
        let shell_entity = cx.entity();
        window.open_dialog(cx, move |dialog, _, cx| {
            let (waiting, action) = match leave {
                Leave::Unmount => (TextKey::LeaveWaitingUnmount, TextKey::ActionUnmountDrive),
                Leave::Lock => (TextKey::LeaveWaitingLock, TextKey::ActionLockVault),
                Leave::Quit => (TextKey::LeaveWaitingQuit, TextKey::TrayQuit),
            };
            let line = |count: usize, key| {
                (count > 0).then(|| div().text_sm().child(format!("{count} {}", tr(cx, key))))
            };
            let writing = line(backlog.writing, TextKey::LeaveWriting);
            let shell = shell_entity.clone();
            let proceed = Button::new("leave-proceed")
                .cursor_pointer()
                .label(tr(cx, action))
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    shell.update(cx, |shell, cx| shell.leave(leave, window, cx));
                });
            dialog
                .w(px(460.0))
                .title(tr(cx, TextKey::LeaveTitle))
                .child(
                    v_flex()
                        .gap_3()
                        .py_2()
                        .children(writing.map(|line| line.text_color(cx.theme().warning)))
                        .children(line(backlog.waiting, waiting)),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("leave-cancel")
                                .ghost()
                                .cursor_pointer()
                                .label(tr(cx, TextKey::ActionCancel))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(if backlog.writing > 0 {
                            proceed.danger()
                        } else {
                            proceed.primary()
                        }),
                )
        });
        true
    }

    fn toggle_mount_drive(&mut self, cx: &mut Context<Self>) {
        if self.is_drive_mounted() {
            if let Ok(mut v) = self.vfs.lock() {
                v.unmount();
            }
            self.explorer.update(cx, |panel, cx| {
                panel.set_mounted_drive(None, cx);
            });
            self.sync_tray_labels(cx);
            cx.notify();
            return;
        }

        let cfg = match MountConfig::new(
            self.vfs_settings.drive_letter,
            self.vfs_settings.volume_label.clone(),
        ) {
            Ok(c) => c.with_readonly(self.vfs_settings.read_only_mount),
            Err(err) => {
                error!(?err, "invalid mount config");
                return;
            }
        };
        let read_handle = self.engine.read_handle();
        let mount_res = self
            .vfs
            .lock()
            .map_err(|_| "vfs mutex poisoned".to_owned())
            .and_then(|mut v| {
                v.set_cache_limit(self.vfs_settings.cache_limit_bytes);
                v.mount(&cfg, read_handle).map_err(|e| e.to_string())
            });
        match mount_res {
            Ok(()) => {
                let letter = cfg.drive_letter();
                self.explorer.update(cx, |panel, cx| {
                    panel.set_mounted_drive(Some(letter), cx);
                });
            }
            Err(err) => {
                warn!(?err, "failed to mount virtual drive");
            }
        }
        self.sync_tray_labels(cx);
        cx.notify();
    }

    fn handle_engine_event(&mut self, event: EngineEvent, cx: &mut Context<Self>) {
        match event {
            EngineEvent::Status(status) => {
                self.engine_status = Some(status);
                cx.notify();
            }
            EngineEvent::Pong { seq, uptime_ms } => {
                debug!(seq, uptime_ms, "Tokio <-> GPUI ping round-trip ok");
            }
            EngineEvent::VaultStateChanged(state) => {
                match &state {
                    VaultState::Locked { channel_title } => {
                        let title = channel_title.clone();
                        self.unlock.update(cx, |view, cx| {
                            view.set_channel_title(title, cx);
                        });
                    }
                    VaultState::Unlocked { channel, .. } => {
                        let has_channel = channel.is_some();
                        self.unlock.update(cx, |view, cx| {
                            view.clear_loading(cx);
                        });
                        self.explorer.update(cx, |panel, cx| {
                            panel.refresh(cx);
                        });
                        if has_channel
                            && self.vfs_settings.auto_mount
                            && self.winfsp_available
                            && self
                                .vfs
                                .lock()
                                .ok()
                                .and_then(|v| v.mounted_drive_letter())
                                .is_none()
                        {
                            self.toggle_mount_drive(cx);
                        }
                    }
                    VaultState::NeedsOnboarding => {}
                }
                self.vault_state = state;
                self.drive_backlog = self.read_drive_backlog();
                cx.notify();
            }
            EngineEvent::TelegramSessionChanged { state, api_id } => {
                let revoked = matches!(state, TelegramSessionState::SessionRevoked);
                let connected = matches!(state, TelegramSessionState::Connected { .. });
                self.telegram_session = state;
                self.saved_api_id = api_id;
                self.unlock.update(cx, |view, cx| {
                    view.set_session_revoked(revoked, cx);
                });
                self.explorer.update(cx, |panel, cx| {
                    panel.set_telegram_connected(connected, cx);
                });
                cx.notify();
            }
            EngineEvent::TelegramAuthUpdated(challenge) => {
                let finished_reconnect = self
                    .onboarding
                    .update(cx, |view, cx| view.on_auth_updated(challenge, cx));
                if finished_reconnect {
                    self.reconnecting_telegram = false;
                    cx.notify();
                }
            }
            EngineEvent::TelegramChannelsListed(channels) => {
                self.onboarding.update(cx, |view, cx| {
                    view.on_channels_listed(channels, cx);
                });
            }
            EngineEvent::VaultInitialized { recovery_key } => {
                self.onboarding_hold = true;
                self.onboarding.update(cx, |view, cx| {
                    view.on_vault_initialized(recovery_key, cx);
                });
                cx.notify();
            }
            EngineEvent::VaultError { message } => {
                if self.onboarding_hold
                    || self.reconnecting_telegram
                    || matches!(self.vault_state, VaultState::NeedsOnboarding)
                {
                    self.onboarding.update(cx, |view, cx| {
                        view.on_error(message, cx);
                    });
                } else {
                    self.unlock.update(cx, |view, cx| {
                        view.on_error(message, cx);
                    });
                }
            }
            EngineEvent::NodesListed { .. } | EngineEvent::TransferFinished { .. } => {
                cx.notify();
            }
            EngineEvent::ExplorerSnapshot {
                parent_id,
                breadcrumbs,
                nodes,
                trashed_items,
                vault_stats,
                trash_count,
            } => {
                self.trash_count = trash_count;
                if let VaultState::Unlocked { stats, .. } = &mut self.vault_state {
                    *stats = vault_stats;
                }
                self.drive_backlog = self.read_drive_backlog();
                self.explorer.update(cx, |panel, cx| {
                    panel.on_explorer_snapshot(parent_id, breadcrumbs, nodes, trashed_items, cx);
                });
                cx.notify();
            }
            EngineEvent::NodesMoved { renamed } => {
                self.explorer
                    .update(cx, |panel, cx| panel.on_nodes_moved(renamed, cx));
            }
            EngineEvent::MoveNodesFailed {
                into_descendant,
                message,
            } => {
                self.explorer.update(cx, |panel, cx| {
                    panel.on_move_failed(into_descendant, message, cx);
                });
            }
            EngineEvent::AllFoldersListed { folders } => {
                self.explorer
                    .update(cx, |panel, cx| panel.on_all_folders_listed(folders, cx));
            }
            EngineEvent::BlobsPurged { blob_ids } => {
                if let Ok(vfs) = self.vfs.lock() {
                    vfs.evict_blobs(&blob_ids);
                }
            }
            EngineEvent::ThumbnailsLoaded { items } => {
                self.explorer.update(cx, |panel, cx| {
                    panel.on_thumbnails_loaded(items, cx);
                });
            }
            EngineEvent::TransferQueueUpdated { jobs } => {
                self.active_transfer_count = jobs
                    .iter()
                    .filter(|j| {
                        matches!(
                            j.status,
                            TransferStatus::Queued
                                | TransferStatus::Running
                                | TransferStatus::WaitingFlood
                        )
                    })
                    .count();
                let backlog = self.read_drive_backlog();
                if backlog != self.drive_backlog {
                    self.drive_backlog = backlog;
                    cx.notify();
                }
                self.transfers.update(cx, |panel, cx| {
                    panel.on_queue_updated(jobs, cx);
                });
            }
            EngineEvent::IndexBackupUpdated {
                last_snapshot_at,
                in_progress,
                ..
            } => {
                self.last_snapshot_at = last_snapshot_at;
                self.backup_in_progress = in_progress;
                self.settings_view.update(cx, |view, cx| {
                    view.set_backup_status(last_snapshot_at, in_progress, cx);
                });
                cx.notify();
            }
            EngineEvent::BotWorkersUpdated(workers) => {
                self.settings_view.update(cx, |view, cx| {
                    view.set_bot_workers(workers, cx);
                });
                cx.notify();
            }
            EngineEvent::BotWorkerAdded {
                display_name,
                warning,
            } => {
                self.settings_view.update(cx, |view, cx| {
                    view.on_bot_added(display_name, warning, cx);
                });
            }
            EngineEvent::BotWorkerTested {
                worker_id,
                ok,
                message,
            } => {
                self.settings_view.update(cx, |view, cx| {
                    view.on_bot_tested(worker_id, ok, message, cx);
                });
            }
            EngineEvent::BotActionError { message } => {
                self.settings_view.update(cx, |view, cx| {
                    view.on_bot_error(message, cx);
                });
            }
            EngineEvent::VfsSettingsLoaded(settings) => {
                self.minimize_to_tray_flag
                    .store(settings.minimize_to_tray, Ordering::Release);
                if let Ok(v) = self.vfs.lock() {
                    v.set_cache_limit(settings.cache_limit_bytes);
                }
                self.vfs_settings = settings.clone();
                self.settings_view.update(cx, |view, cx| {
                    view.set_vfs_settings(settings, cx);
                });
                self.sync_tray_labels(cx);
                cx.notify();
            }
            EngineEvent::ChannelSnapshotFound {
                channel_id,
                message_id,
                caption,
            } => {
                self.onboarding.update(cx, |view, cx| {
                    view.on_channel_snapshot_found(channel_id, message_id, caption, cx);
                });
            }
            EngineEvent::SnapshotRestored { .. } => {
                self.onboarding_hold = false;
                self.reconnecting_telegram = false;
                self.onboarding.update(cx, |view, cx| {
                    view.on_snapshot_restored(cx);
                });
                cx.notify();
            }
            EngineEvent::PassphraseChanged => {
                self.settings_view.update(cx, |view, cx| {
                    view.on_passphrase_changed(cx);
                });
            }
            EngineEvent::RecoveryKeyExported { recovery_key } => {
                self.settings_view.update(cx, |view, cx| {
                    view.on_recovery_key_exported(recovery_key, cx);
                });
            }
            EngineEvent::SecurityActionError { message } => {
                self.settings_view.update(cx, |view, cx| {
                    view.on_security_error(message, cx);
                });
            }
            EngineEvent::UpdateStateChanged(state) => {
                if matches!(state, UpdateState::Available(_)) {
                    self.update_banner_dismissed = false;
                }
                self.update_state = state.clone();
                self.settings_view.update(cx, |view, cx| {
                    view.set_update_state(state, cx);
                });
                cx.notify();
            }
            EngineEvent::ShutdownComplete => {
                info!("engine shutdown event received by shell");
            }
        }
    }

    fn execute_verified_update_install(
        &mut self,
        verified_path: PathBuf,
        mode: InstallMode,
        cx: &mut Context<Self>,
    ) {
        let _ = self.engine.send(EngineCommand::PauseAllTransfers);
        if let Ok(mut v) = self.vfs.lock() {
            v.unmount();
        }
        self.explorer.update(cx, |panel, cx| {
            panel.set_mounted_drive(None, cx);
        });
        std::thread::sleep(Duration::from_millis(250));
        match launch_verified_update(&verified_path, mode) {
            Ok(()) => {
                self.quitting_flag.store(true, Ordering::Release);
                let _ = self.engine.send(EngineCommand::Shutdown);
                cx.quit();
            }
            Err(err) => {
                error!(?err, "failed to launch verified update");
                let err_state = UpdateState::Error {
                    message: err.to_string(),
                };
                self.update_state = err_state.clone();
                self.settings_view.update(cx, |view, cx| {
                    view.set_update_state(err_state, cx);
                });
                cx.notify();
            }
        }
    }

    fn prompt_or_install_ready_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let UpdateState::ReadyToInstall {
            version,
            mode,
            verified_path,
        } = self.update_state.clone()
        else {
            return;
        };

        let writing = self.read_drive_backlog().writing;
        if self.active_transfer_count == 0 && writing == 0 {
            self.execute_verified_update_install(verified_path, mode, cx);
            return;
        }

        let shell_entity = cx.entity();
        window.open_dialog(cx, move |dialog, _, cx| {
            let title = format!(
                "{} (v{version})",
                tr(cx, TextKey::UpdateConfirmInstallTitle)
            );
            let transfers = tr(cx, TextKey::UpdateActiveTransfersWarning);
            let body = if writing > 0 {
                format!("{writing} {} {transfers}", tr(cx, TextKey::LeaveWriting))
            } else {
                transfers.to_owned()
            };
            let confirm = tr(cx, TextKey::UpdateConfirmInstallAction);
            let cancel = tr(cx, TextKey::UpdateCancelAction);
            let shell = shell_entity.clone();
            let path = verified_path.clone();

            dialog
                .w(px(460.0))
                .title(title)
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().foreground)
                        .child(body),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("update-confirm-cancel")
                                .ghost()
                                .cursor_pointer()
                                .label(cancel)
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("update-confirm-proceed")
                                .primary()
                                .cursor_pointer()
                                .label(confirm)
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let shell = shell.clone();
                                    let path = path.clone();
                                    shell.update(cx, |s, cx| {
                                        s.execute_verified_update_install(path, mode, cx);
                                    });
                                }),
                        ),
                )
        });
    }

    fn render_update_banner(&self, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        if self.update_banner_dismissed {
            return None;
        }
        match &self.update_state {
            UpdateState::Available(release) => {
                let rel_dl = release.clone();
                let title = format!(
                    "{}: {}",
                    tr(cx, TextKey::UpdateAvailableTitle),
                    release.tag_name
                );
                Some(
                    h_flex()
                        .w_full()
                        .px_4()
                        .py_1p5()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().muted)
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    Icon::new(LucideIcon::Download)
                                        .small()
                                        .text_color(cx.theme().primary),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(cx.theme().foreground)
                                        .child(title),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .child(
                                    Button::new("banner-update-install")
                                        .xsmall()
                                        .primary()
                                        .cursor_pointer()
                                        .label(tr(cx, TextKey::UpdateDownloadInstallAction))
                                        .on_click(cx.listener(move |this, _, _, _| {
                                            let _ = this.engine.send(
                                                EngineCommand::DownloadAndVerifyUpdate {
                                                    release: rel_dl.clone(),
                                                },
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("banner-update-details")
                                        .xsmall()
                                        .outline()
                                        .cursor_pointer()
                                        .label(tr(cx, TextKey::UpdateBannerViewDetails))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            let stats = this
                                                .vfs
                                                .lock()
                                                .map(|v| v.cache_stats())
                                                .unwrap_or_default();
                                            this.settings_view.update(cx, |view, cx| {
                                                view.clear_sensitive_state(cx);
                                                view.select_about_tab(cx);
                                                view.set_cache_stats(
                                                    stats.used_bytes,
                                                    stats.max_bytes,
                                                    cx,
                                                );
                                                view.set_backup_status(
                                                    this.last_snapshot_at,
                                                    this.backup_in_progress,
                                                    cx,
                                                );
                                                view.set_update_state(
                                                    this.update_state.clone(),
                                                    cx,
                                                );
                                            });
                                            open_settings_dialog(
                                                this.settings_view.clone(),
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("banner-update-dismiss")
                                        .xsmall()
                                        .ghost()
                                        .cursor_pointer()
                                        .label(tr(cx, TextKey::UpdateDismissAction))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.update_banner_dismissed = true;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .into_any_element(),
                )
            }
            UpdateState::ReadyToInstall { version, .. } => Some(
                h_flex()
                    .w_full()
                    .px_4()
                    .py_1p5()
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().success)
                            .child(format!(
                                "v{version} · {}",
                                tr(cx, TextKey::UpdateReadyRestartAction)
                            )),
                    )
                    .child(
                        Button::new("banner-update-restart")
                            .xsmall()
                            .primary()
                            .cursor_pointer()
                            .label(tr(cx, TextKey::UpdateReadyRestartAction))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.prompt_or_install_ready_update(window, cx);
                            })),
                    )
                    .into_any_element(),
            ),
            _ => None,
        }
    }

    fn lock_vault(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Sebelum `unmount`, yang mengosongkan cache plaintext di RAM.
        self.explorer
            .update(cx, |panel, cx| panel.on_vault_locked(window, cx));
        if let Ok(mut v) = self.vfs.lock() {
            v.unmount();
        }
        self.explorer.update(cx, |panel, cx| {
            panel.set_mounted_drive(None, cx);
        });
        if let Err(err) = self.engine.send(EngineCommand::LockVault) {
            error!(?err, "failed to lock vault");
        }
        self.sync_tray_labels(cx);
        cx.notify();
    }

    fn open_telegram_reconnect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let needs_channel = matches!(
            &self.vault_state,
            VaultState::Unlocked { channel: None, .. }
        );
        let saved_api_id = self.saved_api_id;
        self.reconnecting_telegram = true;
        self.onboarding.update(cx, |view, cx| {
            view.enter_reconnect_mode(saved_api_id, needs_channel, window, cx);
        });
        cx.notify();
    }

    fn retry_telegram_connect(&mut self, cx: &mut Context<Self>) {
        if let Err(err) = self.engine.send(EngineCommand::TelegramReconnect) {
            error!(?err, "failed to trigger Telegram reconnect");
        }
        cx.notify();
    }

    fn render_session_banner(&self, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        let has_channel = matches!(
            &self.vault_state,
            VaultState::Unlocked {
                channel: Some(_),
                ..
            }
        );
        match &self.telegram_session {
            TelegramSessionState::SessionRevoked => Some(
                h_flex()
                    .w_full()
                    .px_4()
                    .py_2()
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div().flex_1().child(
                            Alert::warning(
                                "workspace-session-revoked",
                                tr(cx, TextKey::BannerSessionRevokedBody),
                            )
                            .title(tr(cx, TextKey::BannerSessionRevokedTitle)),
                        ),
                    )
                    .child(
                        Button::new("workspace-reconnect-telegram")
                            .small()
                            .primary()
                            .icon(LucideIcon::QrCode)
                            .label(tr(cx, TextKey::ActionReconnectTelegram))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_telegram_reconnect(window, cx);
                            })),
                    )
                    .into_any_element(),
            ),
            TelegramSessionState::Disconnected if has_channel => Some(
                h_flex()
                    .w_full()
                    .px_4()
                    .py_2()
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(div().flex_1().child(Alert::info(
                        "workspace-session-offline",
                        tr(cx, TextKey::BannerSessionOfflineBody),
                    )))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("workspace-retry-connect")
                                    .small()
                                    .outline()
                                    .icon(LucideIcon::RefreshCw)
                                    .label(tr(cx, TextKey::ActionRetryConnect))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.retry_telegram_connect(cx);
                                    })),
                            )
                            .child(
                                Button::new("workspace-offline-reconnect")
                                    .small()
                                    .primary()
                                    .icon(LucideIcon::QrCode)
                                    .label(tr(cx, TextKey::ActionReconnectTelegram))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_telegram_reconnect(window, cx);
                                    })),
                            ),
                    )
                    .into_any_element(),
            ),
            _ => None,
        }
    }

    fn select_filter(&mut self, filter: ExplorerFilter, cx: &mut Context<Self>) {
        self.explorer.update(cx, |panel, cx| {
            panel.set_filter(filter, cx);
        });
        cx.notify();
    }

    fn filter_icon(filter: ExplorerFilter) -> LucideIcon {
        match filter {
            ExplorerFilter::All => LucideIcon::FolderOpen,
            ExplorerFilter::Photos => LucideIcon::Image,
            ExplorerFilter::Videos => LucideIcon::Video,
            ExplorerFilter::IsoArchives => LucideIcon::Archive,
            ExplorerFilter::Trash => LucideIcon::Trash,
        }
    }

    fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = current_locale(cx);
        let is_dark = cx.theme().is_dark();
        let is_unlocked =
            !self.onboarding_hold && matches!(self.vault_state, VaultState::Unlocked { .. });
        let brand_mark = if is_dark {
            BRAND_MARK_DARK_PATH
        } else {
            BRAND_MARK_LIGHT_PATH
        };

        h_flex()
            .w_full()
            .px_4()
            .py_2p5()
            .justify_between()
            .border_b_1()
            .border_color(cx.theme().title_bar_border)
            .bg(cx.theme().title_bar)
            .child(
                h_flex()
                    .gap_2p5()
                    .child(img(brand_mark).size(px(30.0)))
                    .child(
                        v_flex()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(cx.theme().foreground)
                                    .child(tr(cx, TextKey::AppTitle)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(tr(cx, TextKey::AppTagline)),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .when(is_unlocked, |this| {
                        this.child(
                            Button::new("topbar-lock-vault")
                                .small()
                                .ghost()
                                .cursor_pointer()
                                .icon(LucideIcon::Lock)
                                .label(tr(cx, TextKey::ActionLockVault))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.request_leave(Leave::Lock, window, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("topbar-toggle-locale")
                            .small()
                            .ghost()
                            .cursor_pointer()
                            .icon(LucideIcon::Globe)
                            .label(locale.code())
                            .tooltip(tr(cx, TextKey::ActionSwitchLanguage))
                            .on_click(move |_, _, cx| set_locale(locale.toggle(), cx)),
                    )
                    .child(
                        Button::new("topbar-toggle-theme")
                            .small()
                            .ghost()
                            .cursor_pointer()
                            .icon(if is_dark {
                                LucideIcon::Sun
                            } else {
                                LucideIcon::Moon
                            })
                            .tooltip(tr(cx, TextKey::ActionToggleTheme))
                            .on_click(move |_, _, cx| {
                                let next = if is_dark {
                                    ThemeMode::Light
                                } else {
                                    ThemeMode::Dark
                                };
                                apply_nusadisk_theme(next, cx);
                            }),
                    )
                    .child(
                        Button::new("topbar-open-settings")
                            .small()
                            .ghost()
                            .cursor_pointer()
                            .icon(LucideIcon::Settings)
                            .tooltip(tr(cx, TextKey::ActionSettings))
                            .on_click(cx.listener(|this, _, window, cx| {
                                let stats =
                                    this.vfs.lock().map(|v| v.cache_stats()).unwrap_or_default();
                                this.settings_view.update(cx, |view, cx| {
                                    view.clear_sensitive_state(cx);
                                    view.set_cache_stats(stats.used_bytes, stats.max_bytes, cx);
                                    view.set_backup_status(
                                        this.last_snapshot_at,
                                        this.backup_in_progress,
                                        cx,
                                    );
                                    view.set_update_state(this.update_state.clone(), cx);
                                });
                                let _ = this.engine.send(EngineCommand::ListBotWorkers);
                                open_settings_dialog(this.settings_view.clone(), window, cx);
                            })),
                    ),
            )
    }

    /// Kartu ringkasan vault di sidebar (hanya saat vault terbuka).
    fn render_vault_summary(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let VaultState::Unlocked { stats, .. } = &self.vault_state else {
            return None;
        };
        let row = |label: &'static str, value: String| {
            h_flex()
                .justify_between()
                .gap_2()
                .text_xs()
                .child(div().text_color(cx.theme().muted_foreground).child(label))
                .child(div().text_color(cx.theme().foreground).child(value))
        };
        let count_and_size =
            |count: usize, bytes: u64| format!("{count} · {}", format_bytes(bytes));

        Some(
            v_flex()
                .gap_1()
                .p_3()
                .rounded(cx.theme().radius_lg)
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().background)
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(cx.theme().foreground)
                        .child(tr(cx, TextKey::VaultSummaryTitle)),
                )
                .child(row(
                    tr(cx, TextKey::VaultStatActiveFiles),
                    count_and_size(stats.active_file_count, stats.active_logical_bytes),
                ))
                .child(row(
                    tr(cx, TextKey::VaultStatFolders),
                    stats.active_folder_count.to_string(),
                ))
                .child(row(
                    tr(cx, TextKey::VaultStatTelegramStored),
                    format_bytes(stats.telegram_stored_bytes),
                ))
                .when(stats.dedup_saved_bytes > 0, |this| {
                    this.child(div().pl_2().text_xs().text_color(cx.theme().success).child(
                        format!(
                            "{} {} (dedup)",
                            tr(cx, TextKey::VaultStatDedupSaved),
                            format_bytes(stats.dedup_saved_bytes)
                        ),
                    ))
                })
                .when(stats.trash_file_count > 0, |this| {
                    this.child(row(
                        tr(cx, TextKey::VaultStatTrash),
                        count_and_size(stats.trash_file_count, stats.trash_logical_bytes),
                    ))
                })
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr(cx, TextKey::VaultStatCloudNote)),
                ),
        )
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active_filter = self.explorer.read(cx).filter();
        let nav_title = tr(cx, TextKey::NavSectionTitle);
        let drive_title = tr(cx, TextKey::DrivePanelTitle);
        let drive_letter_label = tr(cx, TextKey::DriveLetterLabel);
        let (mount_state, cache_stats) = self
            .vfs
            .lock()
            .map(|v| (v.state().clone(), v.cache_stats()))
            .unwrap_or_default();
        let is_mounted = matches!(mount_state, MountState::Mounted { .. });
        let has_channel = matches!(
            &self.vault_state,
            VaultState::Unlocked {
                channel: Some(_),
                ..
            }
        );
        let can_mount = self.winfsp_available && has_channel;
        let drive_letter = match &mount_state {
            MountState::Mounted { drive_letter, .. } => *drive_letter,
            _ => self.vfs_settings.drive_letter,
        };
        let drive_state_label = match &mount_state {
            MountState::Mounted { .. } => tr(cx, TextKey::DriveStatusMounted).to_owned(),
            MountState::Mounting => tr(cx, TextKey::DriveStatusMounting).to_owned(),
            MountState::Unmounted => tr(cx, TextKey::DriveStatusUnmounted).to_owned(),
            MountState::Error(msg) => msg.clone(),
        };
        let driver_label = if self.winfsp_available {
            tr(cx, TextKey::DriveStatusReady)
        } else {
            tr(cx, TextKey::DriveStatusDriverMissing)
        };
        let cache_label = tr(cx, TextKey::DriveCacheUsed);
        let cache_value = format!(
            "{} / {}",
            format_bytes(cache_stats.used_bytes),
            format_bytes(
                cache_stats
                    .max_bytes
                    .max(self.vfs_settings.cache_limit_bytes)
            ),
        );
        let mount_note = if !self.winfsp_available {
            tr(cx, TextKey::DriveDriverInstallHint)
        } else if !has_channel {
            tr(cx, TextKey::DriveNeedsUnlockNote)
        } else {
            // Mode drive yang terpasang, atau mode yang akan dipakai nanti.
            let read_only = match &mount_state {
                MountState::Mounted { read_only, .. } => *read_only,
                _ => self.vfs_settings.read_only_mount,
            };
            tr(
                cx,
                if read_only {
                    TextKey::DriveReadonlyBadge
                } else {
                    TextKey::DriveReadWriteBadge
                },
            )
        };
        let mount_button = if is_mounted {
            tr(cx, TextKey::ActionUnmountDrive)
        } else {
            tr(cx, TextKey::ActionMountDrive)
        };

        let mut nav_list = v_flex().gap_1();
        for &filter in ExplorerFilter::ALL {
            if filter == ExplorerFilter::Trash {
                nav_list =
                    nav_list.child(div().my_1().mx_2().h(px(1.0)).bg(cx.theme().sidebar_border));
            }
            let selected = active_filter == filter;
            let label = if filter == ExplorerFilter::Trash && self.trash_count > 0 {
                format!("{} ({})", tr(cx, filter.label_key()), self.trash_count)
            } else {
                tr(cx, filter.label_key()).to_owned()
            };
            nav_list = nav_list.child(
                Button::new(filter.element_id())
                    .w_full()
                    .justify_start()
                    .ghost()
                    .cursor_pointer()
                    .selected(selected)
                    .icon(Self::filter_icon(filter))
                    .label(label)
                    .on_click(cx.listener(move |this, _, _, cx| this.select_filter(filter, cx))),
            );
        }

        v_flex()
            .w(px(236.0))
            .flex_shrink_0()
            .h_full()
            .gap_3()
            .p_3()
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
            .bg(cx.theme().sidebar)
            .child(
                // Bagian ini yang di-scroll saat jendela pendek, agar kartu
                // Virtual Drive di bawahnya selalu terlihat.
                div().flex_1().min_h_0().child(
                    v_flex()
                        .size_full()
                        .gap_2()
                        .child(
                            div()
                                .px_2()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().muted_foreground)
                                .child(nav_title),
                        )
                        .child(nav_list)
                        .children(self.render_vault_summary(cx))
                        .overflow_y_scrollbar(),
                ),
            )
            .child(
                v_flex()
                    .flex_shrink_0()
                    .gap_2()
                    .p_3()
                    .rounded(cx.theme().radius_lg)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().background)
                    .child(
                        h_flex()
                            .justify_between()
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .child(
                                        Icon::new(LucideIcon::HardDrive)
                                            .small()
                                            .text_color(cx.theme().primary),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(cx.theme().foreground)
                                            .child(drive_title),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_color(cx.theme().primary)
                                    .child(format!("{drive_letter}:")),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{drive_letter_label}: {drive_state_label}")),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(
                                Icon::new(if self.winfsp_available {
                                    LucideIcon::Check
                                } else {
                                    LucideIcon::Info
                                })
                                .xsmall()
                                .text_color(
                                    if self.winfsp_available {
                                        cx.theme().success
                                    } else {
                                        cx.theme().warning
                                    },
                                ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().foreground)
                                    .child(driver_label),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{cache_label}: {cache_value}")),
                    )
                    .child(
                        Button::new("sidebar-mount-drive")
                            .small()
                            .w_full()
                            .when(is_mounted, |b| b.outline())
                            .when(!is_mounted, |b| b.primary())
                            .disabled(!is_mounted && !can_mount)
                            .when(is_mounted || can_mount, |b| b.cursor_pointer())
                            .icon(if is_mounted {
                                LucideIcon::Unplug
                            } else {
                                LucideIcon::HardDrive
                            })
                            .label(mount_button)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.press_mount_button(window, cx);
                            })),
                    )
                    .when(is_mounted, |this| {
                        this.child(
                            Button::new("sidebar-open-drive")
                                .xsmall()
                                .w_full()
                                .ghost()
                                .cursor_pointer()
                                .icon(LucideIcon::ExternalLink)
                                .label(format!(
                                    "{} {drive_letter}:\\",
                                    tr(cx, TextKey::ActionOpenDrive)
                                ))
                                .on_click(move |_, _, _| {
                                    open_path_in_windows(&PathBuf::from(format!(
                                        "{drive_letter}:\\"
                                    )));
                                }),
                        )
                    })
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(mount_note),
                    )
                    .children(self.render_drive_backlog(cx)),
            )
    }

    fn render_drive_backlog(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let (waiting, failed) = (self.drive_backlog.waiting, self.drive_backlog.failed);
        (waiting > 0).then(|| {
            v_flex()
                .gap_1()
                .text_xs()
                .child(
                    h_flex()
                        .gap_1p5()
                        .child(Icon::new(LucideIcon::Upload).xsmall())
                        .child(format!(
                            "{waiting} {}",
                            tr(cx, TextKey::DriveUploadsWaiting)
                        )),
                )
                .when(failed > 0, |this| {
                    this.child(
                        h_flex()
                            .justify_between()
                            .child(
                                div().text_color(cx.theme().danger).child(format!(
                                    "{failed} {}",
                                    tr(cx, TextKey::DriveUploadsFailed)
                                )),
                            )
                            .child(
                                Button::new("sidebar-retry-uploads")
                                    .xsmall()
                                    .outline()
                                    .cursor_pointer()
                                    .label(tr(cx, TextKey::ActionRetryUploads))
                                    .on_click(cx.listener(|this, _, _, _| {
                                        let retry = EngineCommand::RetryDriveUploads;
                                        if let Err(err) = this.engine.send(retry) {
                                            error!(?err, "failed to retry uploads");
                                        }
                                    })),
                            ),
                    )
                })
        })
    }

    fn render_status_bar(&self, cx: &Context<Self>) -> impl IntoElement {
        let bot_count = self
            .engine_status
            .as_ref()
            .map_or(0, |status| status.active_bot_workers);
        let engine_text = if self
            .engine_status
            .as_ref()
            .is_some_and(|status| status.engine_ready)
        {
            tr(cx, TextKey::StatusEngineReady)
        } else {
            tr(cx, TextKey::StatusEngineStarting)
        };

        let index_summary = |prefix: TextKey, stats: &VaultStats| {
            format!(
                "{} ({} {} · {} {} · {})",
                tr(cx, prefix),
                stats.active_file_count,
                tr(cx, TextKey::StatusFileUnit),
                stats.active_folder_count,
                tr(cx, TextKey::StatusFolderUnit),
                format_bytes(stats.active_logical_bytes)
            )
        };
        let (channel_status, index_status) = match &self.vault_state {
            VaultState::Unlocked {
                channel: Some(ch),
                stats,
            } => {
                let channel_text = match &self.telegram_session {
                    TelegramSessionState::Connecting => {
                        tr(cx, TextKey::StatusTelegramConnecting).to_owned()
                    }
                    TelegramSessionState::SessionRevoked => {
                        tr(cx, TextKey::StatusTelegramRevoked).to_owned()
                    }
                    TelegramSessionState::Disconnected => {
                        tr(cx, TextKey::StatusTelegramOffline).to_owned()
                    }
                    TelegramSessionState::Connected { .. } => format!(
                        "{}: {}",
                        tr(cx, TextKey::StatusChannelConnectedPrefix),
                        ch.title
                    ),
                };
                let index_text = if self.backup_in_progress {
                    tr(cx, TextKey::LoadingBackingUpIndex).to_owned()
                } else if self.last_snapshot_at.is_some() {
                    index_summary(TextKey::StatusIndexSynced, stats)
                } else {
                    index_summary(TextKey::StatusIndexReady, stats)
                };
                (channel_text, index_text)
            }
            VaultState::Unlocked {
                channel: None,
                stats,
            } => (
                tr(cx, TextKey::StatusChannelLocalOnly).to_owned(),
                index_summary(TextKey::StatusIndexReady, stats),
            ),
            _ => {
                let channel_text = match &self.telegram_session {
                    TelegramSessionState::Connecting => {
                        tr(cx, TextKey::StatusTelegramConnecting).to_owned()
                    }
                    TelegramSessionState::SessionRevoked => {
                        tr(cx, TextKey::StatusTelegramRevoked).to_owned()
                    }
                    _ => tr(cx, TextKey::StatusChannelDisconnected).to_owned(),
                };
                (channel_text, tr(cx, TextKey::StatusIndexPending).to_owned())
            }
        };

        let version_text = match &self.update_state {
            UpdateState::Available(_) => {
                format!("v{APP_VERSION} · {}", tr(cx, TextKey::UpdateBadgeAvailable))
            }
            _ => format!("v{APP_VERSION}"),
        };

        StatusBar::new()
            .left(channel_status)
            .left(format!(
                "{}: {bot_count}",
                tr(cx, TextKey::StatusBotPoolCount)
            ))
            .left(index_status)
            .right(version_text)
            .right(engine_text)
    }
}

impl Render for NusaDiskShell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = if self.onboarding_hold
            || self.reconnecting_telegram
            || matches!(self.vault_state, VaultState::NeedsOnboarding)
        {
            self.onboarding.clone().into_any_element()
        } else if matches!(self.vault_state, VaultState::Locked { .. }) {
            self.unlock.clone().into_any_element()
        } else {
            let banner = self.render_session_banner(cx);
            v_flex()
                .size_full()
                .min_h_0()
                .when_some(banner, |this, el| this.child(el))
                .child(
                    v_flex().flex_1().min_h_0().w_full().child(
                        v_resizable("workspace-vertical-split")
                            .with_state(&self.vertical_split)
                            .child(
                                resizable_panel().size_range(px(240.0)..px(4000.0)).child(
                                    h_flex()
                                        .size_full()
                                        .min_h_0()
                                        .items_stretch()
                                        .child(self.render_sidebar(cx))
                                        .child(self.explorer.clone()),
                                ),
                            )
                            .child(
                                resizable_panel()
                                    .size(px(140.0))
                                    .size_range(px(72.0)..px(420.0))
                                    .flex_none()
                                    .child(self.transfers.clone()),
                            ),
                    ),
                )
                .into_any_element()
        };

        let update_banner = self.render_update_banner(cx);
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_top_bar(cx))
            .when_some(update_banner, |this, el| this.child(el))
            .child(v_flex().flex_1().min_h_0().w_full().child(content))
            .child(self.render_status_bar(cx))
    }
}
