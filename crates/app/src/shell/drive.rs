//! Pasang dan lepas drive virtual, serta peringatan bila ada file yang belum terunggah.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::Icon;
use gpui_kit::component::button::Button;
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::div;
use nusadisk_shared::{Locale, t};
use nusadisk_vfs::{MountConfig, VfsError};

use super::*;

/// Alasan drive gagal dipasang, dalam bahasa pengguna.
pub(super) fn mount_error_text(locale: Locale, err: &VfsError) -> String {
    let text = |key| t(locale, key);
    match err {
        VfsError::DriverMissing => text(TextKey::DriveStatusDriverMissing).to_owned(),
        VfsError::MountPointNotEmpty(path) => {
            format!("{}: {}", path.display(), text(TextKey::DriveErrorNotEmpty))
        }
        VfsError::MountPointBusy(path) => {
            format!("{}: {}", path.display(), text(TextKey::DriveErrorBusy))
        }
        // Galat I/O biasa, misalnya `~/NusaDisk` tidak bisa dibuat.
        VfsError::MountFailed(reason) | VfsError::Io(reason) => {
            format!("{} {reason}", text(TextKey::DriveErrorMountFailed))
        }
        err => err.to_string(),
    }
}

impl NusaDiskShell {
    pub(super) fn is_drive_mounted(&self) -> bool {
        self.vfs.lock().is_ok_and(|v| v.mounted_root().is_some())
    }

    pub(super) fn press_mount_button(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_drive_mounted() {
            self.request_leave(Leave::Unmount, window, cx);
        } else {
            self.toggle_mount_drive(cx);
        }
    }

    /// File dari drive yang belum terunggah; kosong selama vault terkunci karena
    /// tidak ada yang sedang ditulis atau diunggah.
    // ponytail: dibaca langsung di thread UI (~12 ms untuk 10 ribu file); pindahkan
    // ke event engine bila terasa.
    pub(super) fn read_drive_backlog(&self) -> DriveBacklog {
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
    pub(super) fn warn_before_leaving(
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

    fn show_drive_released(&mut self, cx: &mut Context<Self>) {
        self.explorer.update(cx, |panel, cx| {
            panel.set_mounted_drive(None, cx);
        });
        self.sync_tray_labels(cx);
        cx.notify();
    }

    /// Mengikuti drive yang dilepas dari luar aplikasi, misalnya lewat tombol eject.
    #[cfg(target_os = "linux")]
    pub(super) fn watch_drive(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let updated = this.update(cx, |shell, cx| {
                    let released = shell.vfs.lock().is_ok_and(|mut v| v.release_if_detached());
                    if released {
                        warn!("the drive was released outside NusaDisk");
                        shell.show_drive_released(cx);
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn toggle_mount_drive(&mut self, cx: &mut Context<Self>) {
        if self.is_drive_mounted() {
            if let Ok(mut v) = self.vfs.lock() {
                v.unmount();
            }
            self.show_drive_released(cx);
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
                let root = cfg.root().to_owned();
                self.explorer.update(cx, |panel, cx| {
                    panel.set_mounted_drive(Some(root), cx);
                });
            }
            Err(err) => {
                warn!(?err, "failed to mount virtual drive");
            }
        }
        self.sync_tray_labels(cx);
        cx.notify();
    }

    pub(super) fn render_drive_backlog(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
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
}
