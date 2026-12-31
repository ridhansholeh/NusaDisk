//! Shell desktop utama NusaDisk yang menyusun layar Onboarding, Unlock Screen,
//! atau Workspace utama berdasarkan `VaultState` dan menjembatani event
//! asinkron dari `nusadisk-core` (Tokio) ke GPUI.

mod bars;
mod drive;
mod sidebar;
mod update;

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::resizable::{ResizableState, resizable_panel, v_resizable};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, TitleBar, WindowExt as _,
    h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Decorations, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, Task, Window, div, px,
};
use nusadisk_core::db::{DriveBacklog, TransferStatus, VaultDb};
use nusadisk_core::sync::SyncStatus;
use nusadisk_core::telegram::TelegramSessionState;
use nusadisk_core::vault::VaultState;
use nusadisk_core::{
    EngineCommand, EngineEvent, EngineHandle, EngineStatus, UpdateState, VfsSettings,
};
use nusadisk_explorer::{ExplorerPanel, MediaSource};
use nusadisk_settings::{OnboardingView, SettingsDialogView, UnlockView};
use nusadisk_shared::{TextKey, tr};
use nusadisk_transfers::TransferPanel;
use nusadisk_vfs::{
    VfsController, build_virtual_path_for_node, default_root, drive_label, is_drive_available,
    open_media_stream, read_vault_file,
};
use tracing::{debug, error, info, warn};

use crate::platform::{
    TrayController, activate_window, apply_launch_at_startup, extract_hwnd, hide_window_hwnd,
    open_https_url_in_browser, open_path, release_working_set, show_window_hwnd,
};

/// Aksi yang dikirim dari ikon/menu System Tray ke shell GPUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    ShowWindow,
    ToggleMount,
    ToggleTransfers,
    Quit,
}

/// Tindakan yang memutus drive virtual.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Leave {
    Unmount,
    Lock,
    Quit,
}

/// Akibat menekan tombol tutup jendela.
#[derive(Debug, PartialEq, Eq)]
enum CloseAction {
    ToTray,
    Quit,
}

/// Tanpa ikon tray, jendela yang disembunyikan tidak bisa dipanggil lagi. Tanpa cara
/// menyembunyikannya, tombol tutup tidak akan berbuat apa-apa.
fn close_action(
    quitting: bool,
    to_tray: bool,
    tray_available: bool,
    can_hide: bool,
) -> CloseAction {
    if !quitting && to_tray && tray_available && can_hide {
        CloseAction::ToTray
    } else {
        CloseAction::Quit
    }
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
    sync_status: SyncStatus,
    transfers_paused: bool,
    active_transfer_count: usize,
    trash_count: usize,
    drive_backlog: DriveBacklog,
    update_state: UpdateState,
    update_banner_dismissed: bool,
    auto_update_triggered: bool,
    engine_status: Option<EngineStatus>,
    drive_available: bool,
    quitting_flag: Arc<AtomicBool>,
    window_hwnd: Option<isize>,
    window_was_maximized: Arc<AtomicBool>,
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
                let Some(root) = vfs_ref.lock().ok().and_then(|v| v.mounted_root()) else {
                    return;
                };
                if let Ok(db) = VaultDb::open(read_handle.db_path())
                    && let Ok(Some(rel)) = build_virtual_path_for_node(&db, &node_id)
                {
                    open_path(&root.join(rel));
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
                    warn!(?err, "failed to update the launch at startup setting");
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
            let view = SettingsDialogView::new(
                vfs_settings.clone(),
                send_for_settings,
                on_clear_cache,
                on_save_vfs,
                on_open_url,
                on_install_ready_update,
                window,
                cx,
            )
            .mounted_drive({
                let vfs_ref = Arc::clone(&vfs);
                Rc::new(move || vfs_ref.lock().ok().and_then(|v| v.mounted_root()))
            });
            #[cfg(target_os = "linux")]
            let view = view.on_add_to_app_menu(crate::platform::install_app_menu_entry);
            view
        });
        let vertical_split = cx.new(|_| ResizableState::default());
        let drive_available = is_drive_available();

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

        let tray = TrayController::new(
            tr(cx, TextKey::TrayOpenApp),
            &format!(
                "{} {}",
                tr(cx, TextKey::TrayMountDrive),
                drive_label(&default_root(vfs_settings.drive_letter))
            ),
            tr(cx, TextKey::TrayPauseTransfers),
            tr(cx, TextKey::TrayQuit),
        );
        let window_hwnd = extract_hwnd(window);
        let window_was_maximized = Arc::new(AtomicBool::new(false));
        let quitting_flag = Arc::new(AtomicBool::new(false));

        let shell = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            shell
                .update(cx, |shell, cx| shell.close_window(window, cx))
                .unwrap_or(true)
        });

        let (tray, tray_task) = if let Some((controller, rx)) = tray {
            let win_handle = window.window_handle();
            let tray_hwnd = window_hwnd;
            let tray_was_maximized = Arc::clone(&window_was_maximized);
            let tray_explorer = explorer.clone();
            let show_window = move |cx: &mut gpui_kit::AsyncApp| {
                tray_explorer.update(cx, |panel, _| panel.resume_thumbnails());
                if let Some(hwnd) = tray_hwnd {
                    show_window_hwnd(hwnd, tray_was_maximized.load(Ordering::Acquire));
                }
                let _ = win_handle.update(cx, |_, window, _| activate_window(window));
            };
            let task = cx.spawn(async move |this, cx| {
                while let Ok(action) = rx.recv().await {
                    if matches!(action, TrayAction::ShowWindow) {
                        if this.upgrade().is_none() {
                            break;
                        }
                        show_window(cx);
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
                    if warns {
                        show_window(cx);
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

        #[cfg(target_os = "linux")]
        Self::watch_drive(cx);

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
            sync_status: SyncStatus::default(),
            transfers_paused: false,
            active_transfer_count: 0,
            trash_count: 0,
            drive_backlog: DriveBacklog::default(),
            update_state: UpdateState::Idle,
            update_banner_dismissed: false,
            auto_update_triggered: false,
            engine_status: None,
            drive_available,
            quitting_flag,
            window_hwnd,
            window_was_maximized,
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
        let mounted = self.vfs.lock().ok().and_then(|v| v.mounted_root());
        let action = tr(
            cx,
            if mounted.is_some() {
                TextKey::TrayUnmountDrive
            } else {
                TextKey::TrayMountDrive
            },
        );
        let root = mounted.unwrap_or_else(|| default_root(self.vfs_settings.drive_letter));
        let mount_label = format!("{action} {}", drive_label(&root));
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

    /// Menangani tombol tutup jendela; `true` bila jendelanya boleh ditutup.
    fn close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        // Video selayar penuh: jangan sampai jendela kembali dari tray tanpa bingkai.
        if window.is_fullscreen() {
            window.toggle_fullscreen();
        }
        let quitting = self.quitting_flag.load(Ordering::Acquire);
        let tray_available = self.tray.as_ref().is_some_and(TrayController::is_available);
        let to_tray = self.vfs_settings.minimize_to_tray;
        // Sway dan sejenisnya tidak mengenal jendela yang diminimalkan. Sway sebelum
        // 1.10 tidak memberitahukannya, jadi dikenali dari variabelnya.
        let can_hide = self.window_hwnd.is_some()
            || (window.window_controls().minimize && std::env::var_os("SWAYSOCK").is_none());
        if close_action(quitting, to_tray, tray_available, can_hide) == CloseAction::ToTray {
            if let Some(hwnd) = self.window_hwnd {
                self.window_was_maximized
                    .store(hide_window_hwnd(hwnd), Ordering::Release);
                self.release_memory_in_tray(hwnd, cx);
            } else {
                window.minimize_window();
            }
            return false;
        }
        if !quitting && self.warn_before_leaving(Leave::Quit, window, cx) {
            return false;
        }
        if let Ok(mut v) = self.vfs.lock() {
            v.unmount();
        }
        let _ = self.engine.send(EngineCommand::Shutdown);
        true
    }

    /// Membuang yang hanya berguna selama jendela terlihat.
    fn release_memory_in_tray(&self, hwnd: isize, cx: &mut Context<Self>) {
        self.explorer
            .update(cx, |panel, cx| panel.pause_thumbnails(cx));
        if let Ok(v) = self.vfs.lock() {
            v.reader().clear_hot_memory();
        }
        // Jendela disembunyikan secara asinkron; tunggu sampai semuanya tenang.
        let timer = cx.background_executor().timer(Duration::from_secs(2));
        cx.background_spawn(async move {
            timer.await;
            release_working_set(hwnd);
        })
        .detach();
    }

    /// Bilah judul buatan sendiri, untuk desktop yang tidak menggambarnya (GNOME).
    fn render_title_bar(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let needed = matches!(window.window_decorations(), Decorations::Client { .. })
            && !window.is_fullscreen();
        needed.then(|| {
            TitleBar::new()
                .on_close_window(cx.listener(|shell, _, window, cx| {
                    if shell.close_window(window, cx) {
                        window.remove_window();
                    }
                }))
                .child(div().text_sm().child(tr(cx, TextKey::AppTitle)))
        })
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
                        // Yang masih dalam perjalanan saat tombol kunci ditekan.
                        self.explorer
                            .update(cx, |panel, cx| panel.release_thumbnails(cx));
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
                            && self.drive_available
                            && self
                                .vfs
                                .lock()
                                .ok()
                                .and_then(|v| v.mounted_root())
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
                } else if matches!(self.vault_state, VaultState::Unlocked { .. }) {
                    self.explorer
                        .update(cx, |panel, cx| panel.on_error(message, cx));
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
            EngineEvent::VersionsListed { node_id, versions } => {
                self.explorer.update(cx, |panel, cx| {
                    panel.on_versions_listed(&node_id, versions, cx);
                });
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
            EngineEvent::BackupFoldersUpdated { folders, scanning } => {
                self.settings_view.update(cx, |view, cx| {
                    view.set_backup_folders(folders, scanning, cx);
                });
            }
            EngineEvent::BackupFolderRejected(reason) => {
                self.settings_view
                    .update(cx, |view, cx| view.on_backup_rejected(reason, cx));
            }
            EngineEvent::SyncStatusChanged(status) => {
                self.sync_status = status.clone();
                self.settings_view.update(cx, |view, cx| {
                    view.set_sync_status(status, cx);
                });
                cx.notify();
            }
            EngineEvent::SyncActivated(activation) => {
                self.settings_view.update(cx, |view, cx| {
                    view.on_sync_activated(activation, cx);
                });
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
                if matches!(
                    state,
                    UpdateState::Available(_)
                        | UpdateState::Error {
                            release: Some(_),
                            ..
                        }
                ) {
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

    fn lock_vault(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Sebelum `unmount`, yang mengosongkan cache plaintext di RAM.
        self.explorer
            .update(cx, |panel, cx| panel.on_vault_locked(window, cx));
        // Layar kunci tidak boleh masih berisi passphrase yang tadi dipakai membuka.
        self.unlock
            .update(cx, |view, cx| view.clear_inputs(window, cx));
        self.settings_view
            .update(cx, |view, cx| view.on_vault_locked(window, cx));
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
}

impl Render for NusaDiskShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
            .children(self.render_title_bar(window, cx))
            .child(self.render_top_bar(cx))
            .when_some(update_banner, |this, el| this.child(el))
            .child(v_flex().flex_1().min_h_0().w_full().child(content))
            .child(self.render_status_bar(cx))
    }
}

#[cfg(test)]
#[path = "tests/shell.rs"]
mod tests;
