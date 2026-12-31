//! Tab Backup: folder komputer yang dicadangkan otomatis.

use std::path::{Path, PathBuf};

use gpui_kit::InteractiveElement as _;
use nusadisk_core::backup::BackupRejection;
use nusadisk_core::db::BackupFolder;
use nusadisk_shared::format_unix_timestamp;

use crate::*;

impl SettingsDialogView {
    pub fn set_backup_folders(
        &mut self,
        folders: Vec<BackupFolder>,
        scanning: bool,
        cx: &mut Context<Self>,
    ) {
        self.backup_folders = folders;
        self.backup_scanning = scanning;
        cx.notify();
    }

    pub fn on_backup_rejected(&mut self, reason: BackupRejection, cx: &mut Context<Self>) {
        self.backup_error = Some(match reason {
            BackupRejection::NotAFolder => TextKey::BackupRejectedNotAFolder,
            BackupRejection::Overlaps => TextKey::BackupRejectedOverlaps,
            BackupRejection::OwnData => TextKey::BackupRejectedOwnData,
        });
        cx.notify();
    }

    fn pick_backup_folder(&mut self, window: &Window, cx: &mut Context<Self>) {
        let (tx, rx) = async_channel::bounded(1);
        // Tanpa induk, dialog tidak modal: klik di aplikasi menutupinya.
        let dialog = rfd::FileDialog::new().set_parent(window);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(dialog.pick_folder());
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Some(path)) = rx.recv().await {
                let _ = this.update(cx, |this, cx| this.add_backup_folder(path, cx));
            }
        })
        .detach();
    }

    pub(crate) fn add_backup_folder(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if (self.mounted_drive)().is_some_and(|drive| path.starts_with(drive)) {
            self.backup_error = Some(TextKey::BackupRejectedDrive);
        } else {
            self.backup_error = None;
            (self.send_command)(EngineCommand::AddBackupFolder { path });
        }
        cx.notify();
    }

    pub(crate) fn render_backup_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let scanning = self.backup_scanning;
        let mut card = settings_section_card(tr(cx, TextKey::BackupTitle), cx);
        if self.backup_folders.is_empty() {
            let empty = tr(cx, TextKey::BackupEmpty);
            card = card.child(div().text_sm().text_color(muted).child(empty));
        }
        for (index, folder) in self.backup_folders.iter().enumerate() {
            if index > 0 {
                card = card.child(settings_divider(cx));
            }
            card = card.child(self.render_backup_folder(folder, cx));
        }
        let note = |key| div().text_xs().text_color(muted).child(tr(cx, key));

        v_flex()
            .w_full()
            .gap_3()
            .pt_3()
            .child(note(TextKey::BackupIntro))
            .child(note(TextKey::BackupRules))
            .when_some(self.backup_error, |this, key| {
                this.child(settings_feedback_box(false, tr(cx, key).to_owned(), cx))
            })
            .child(card)
            .child(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .when(!self.backup_folders.is_empty(), |this| {
                        this.child(
                            Button::new("settings-backup-now")
                                .debug_selector(|| "settings-backup-now".to_owned())
                                .small()
                                .outline()
                                .loading(scanning)
                                .disabled(scanning)
                                .when(!scanning, |button| button.cursor_pointer())
                                .icon(LucideIcon::RefreshCw)
                                .label(tr(cx, TextKey::ActionBackUpNow))
                                .on_click(cx.listener(|this, _, _, _| {
                                    (this.send_command)(EngineCommand::ScanBackupFolders);
                                })),
                        )
                    })
                    .child(
                        Button::new("settings-backup-add")
                            .small()
                            .primary()
                            .cursor_pointer()
                            .icon(LucideIcon::FolderPlus)
                            .label(tr(cx, TextKey::ActionAddBackupFolder))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pick_backup_folder(window, cx);
                            })),
                    ),
            )
    }

    fn render_backup_folder(
        &self,
        folder: &BackupFolder,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let (muted, warning) = (cx.theme().muted_foreground, cx.theme().warning);
        let id = folder.id.clone();
        let confirming = self.backup_stopping.as_ref() == Some(&id);
        let line = |color, text: String| div().text_xs().text_color(color).child(text);
        let count = |count: usize, key| format!("{count} {}", tr(cx, key));

        let status = match folder.last_scan_at {
            _ if self.backup_scanning => tr(cx, TextKey::BackupChecking).to_owned(),
            Some(time) => {
                let time = format_unix_timestamp(time, current_locale(cx));
                format!("{} {time}", tr(cx, TextKey::BackupLastChecked))
            }
            None => tr(cx, TextKey::BackupNotCheckedYet).to_owned(),
        };
        let mut summary = vec![status];
        if folder.files > 0 {
            summary.push(count(folder.files, TextKey::BackupFilesStored));
        }
        if folder.waiting > 0 {
            summary.push(count(folder.waiting, TextKey::BackupFilesWaiting));
        }
        let mut problems = Vec::new();
        if folder.missing {
            problems.push(tr(cx, TextKey::BackupFolderMissing).to_owned());
        }
        if folder.paused > 0 {
            problems.push(tr(cx, TextKey::BackupPaused).to_owned());
        }
        if folder.failed > 0 {
            problems.push(count(folder.failed, TextKey::BackupFilesFailed));
        }
        if folder.skipped > 0 {
            problems.push(count(folder.skipped, TextKey::BackupFilesSkipped));
        }
        let name = Path::new(&folder.path)
            .file_name()
            .map_or_else(|| folder.path.clone(), |n| n.to_string_lossy().into_owned());

        v_flex()
            .w_full()
            .gap_1()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(LucideIcon::Folder)
                            .small()
                            .flex_none()
                            .text_color(cx.theme().primary),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .truncate()
                                    .child(name),
                            )
                            .child(line(muted, folder.path.clone()).truncate()),
                    )
                    .when(!confirming, |this| {
                        let id = id.clone();
                        this.child(
                            Button::new(SharedString::from(format!("backup-stop-{id}")))
                                .debug_selector(|| "backup-stop".to_owned())
                                .xsmall()
                                .ghost()
                                .cursor_pointer()
                                .label(tr(cx, TextKey::ActionStopBackup))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.backup_stopping = Some(id.clone());
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .child(line(muted, summary.join(" · ")))
            .children(problems.into_iter().map(|text| line(warning, text)))
            .when(confirming, |this| {
                this.child(line(warning, tr(cx, TextKey::BackupStopConfirm).to_owned()))
                    .child(
                        h_flex()
                            .w_full()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new("backup-stop-cancel")
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .label(tr(cx, TextKey::ActionCancel))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.backup_stopping = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("backup-stop-confirm")
                                    .debug_selector(|| "backup-stop-confirm".to_owned())
                                    .xsmall()
                                    .primary()
                                    .cursor_pointer()
                                    .label(tr(cx, TextKey::ActionStopBackup))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(folder_id) = this.backup_stopping.take() {
                                            (this.send_command)(
                                                EngineCommand::RemoveBackupFolder { folder_id },
                                            );
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
            })
    }
}
