//! Pemilih file bawaan sistem dan dialog Explorer.

use gpui_kit::component::dialog::DialogFooter;
use nusadisk_shared::{current_locale, format_unix_timestamp};

use super::*;

impl ExplorerPanel {
    pub(super) fn pick_upload_files(&mut self, window: &Window, cx: &mut Context<Self>) {
        let send = self.send_command.clone();
        let parent_id = self.current_parent_id.clone();
        let (tx, rx) = async_channel::bounded(1);
        // Tanpa induk, dialog tidak modal: klik di aplikasi menutupinya.
        let dialog = rfd::FileDialog::new().set_parent(window);
        std::thread::spawn(move || {
            let files = dialog.pick_files();
            let _ = tx.send_blocking(files);
        });
        cx.spawn(async move |_this, _cx| {
            if let Ok(Some(paths)) = rx.recv().await
                && !paths.is_empty()
            {
                (send)(EngineCommand::EnqueueUploads { paths, parent_id });
            }
        })
        .detach();
    }

    pub(super) fn pick_upload_folder(&mut self, window: &Window, cx: &mut Context<Self>) {
        let send = self.send_command.clone();
        let parent_id = self.current_parent_id.clone();
        let (tx, rx) = async_channel::bounded(1);
        let dialog = rfd::FileDialog::new().set_parent(window);
        std::thread::spawn(move || {
            let folder = dialog.pick_folder();
            let _ = tx.send_blocking(folder);
        });
        cx.spawn(async move |_this, _cx| {
            if let Ok(Some(path)) = rx.recv().await {
                (send)(EngineCommand::EnqueueUploads {
                    paths: vec![path],
                    parent_id,
                });
            }
        })
        .detach();
    }

    /// Satu file: pengguna memilih nama dan lokasinya. Folder atau beberapa item:
    /// pengguna memilih folder tujuannya.
    pub(super) fn pick_download(
        &self,
        nodes: Vec<NodeRecord>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let send = self.send_command.clone();
        let (tx, rx) = async_channel::bounded(1);
        let dialog = rfd::FileDialog::new().set_parent(window);
        std::thread::spawn(move || {
            let command = match &nodes[..] {
                [file] if file.kind == NodeKind::File => dialog
                    .set_file_name(&file.name)
                    .save_file()
                    .map(|dest_path| EngineCommand::EnqueueDownload {
                        node_id: file.id.clone(),
                        dest_path,
                    }),
                _ => dialog
                    .pick_folder()
                    .map(|dest_dir| EngineCommand::EnqueueDownloads {
                        node_ids: nodes.iter().map(|n| n.id.clone()).collect(),
                        dest_dir,
                    }),
            };
            let _ = tx.send_blocking(command);
        });
        cx.spawn(async move |_this, _cx| {
            if let Ok(Some(command)) = rx.recv().await {
                (send)(command);
            }
        })
        .detach();
    }

    pub(super) fn open_new_folder_dialog(&self, window: &mut Window, cx: &mut Context<Self>) {
        let send = self.send_command.clone();
        let parent_id = self.current_parent_id.clone();
        let title = tr(cx, TextKey::DialogNewFolderTitle);
        let create_label = tr(cx, TextKey::ActionCreate);
        let cancel_label = tr(cx, TextKey::ActionCancel);
        let input = cx.new(|cx| {
            let input = InputState::new(window, cx);
            with_placeholder(input, TextKey::DialogNewFolderPlaceholder, window, cx)
        });

        window.open_dialog(cx, move |dialog, _, _| {
            let input_read = input.clone();
            let send = send.clone();
            let parent_id = parent_id.clone();
            dialog
                .title(title)
                .child(div().py_2().child(Input::new(&input)))
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("dlg-nf-cancel")
                                .cursor_pointer()
                                .label(cancel_label)
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("dlg-nf-create")
                                .primary()
                                .cursor_pointer()
                                .label(create_label)
                                .on_click(move |_, window, cx| {
                                    let name = input_read.read(cx).value().to_string();
                                    if !name.trim().is_empty() {
                                        (send)(EngineCommand::CreateFolder {
                                            parent_id: parent_id.clone(),
                                            name,
                                        });
                                        window.close_dialog(cx);
                                    }
                                }),
                        ),
                )
        });
    }

    pub(super) fn open_rename_dialog(
        &self,
        node: NodeRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let send = self.send_command.clone();
        let title = tr(cx, TextKey::DialogRenameTitle);
        let save_label = tr(cx, TextKey::ActionSave);
        let cancel_label = tr(cx, TextKey::ActionCancel);
        let initial_name = node.name.clone();
        let node_id = node.id.clone();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(initial_name));

        window.open_dialog(cx, move |dialog, _, _| {
            let input_read = input.clone();
            let send = send.clone();
            let node_id = node_id.clone();
            dialog
                .title(title)
                .child(div().py_2().child(Input::new(&input)))
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("dlg-rn-cancel")
                                .cursor_pointer()
                                .label(cancel_label)
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("dlg-rn-save")
                                .primary()
                                .cursor_pointer()
                                .label(save_label)
                                .on_click(move |_, window, cx| {
                                    let new_name = input_read.read(cx).value().to_string();
                                    if !new_name.trim().is_empty() {
                                        (send)(EngineCommand::RenameNode {
                                            node_id: node_id.clone(),
                                            new_name,
                                        });
                                        window.close_dialog(cx);
                                    }
                                }),
                        ),
                )
        });
    }

    pub(super) fn open_move_dialog(
        &mut self,
        nodes: Vec<NodeRecord>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = tr(cx, TextKey::ActionMoveTo);
        let confirm_label = tr(cx, TextKey::DialogMoveConfirm);
        let cancel_label = tr(cx, TextKey::ActionCancel);
        let panel = cx.entity().downgrade();
        let picker = cx.new(|cx| MovePicker::new(nodes, window, cx));
        self.move_picker = Some(picker.downgrade());
        (self.send_command)(EngineCommand::ListAllFolders);

        let content = picker.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let target_id = content.read(cx).selected_target().map(|t| t.id.clone());
            let panel = panel.clone();
            let picker = content.clone();
            dialog.title(title).child(content.clone()).footer(
                DialogFooter::new()
                    .child(
                        Button::new("dlg-mv-cancel")
                            .cursor_pointer()
                            .label(cancel_label)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("dlg-mv-confirm")
                            .debug_selector(|| "move-confirm".to_owned())
                            .primary()
                            .disabled(target_id.is_none())
                            .when(target_id.is_some(), |b| b.cursor_pointer())
                            .label(confirm_label)
                            .on_click(move |_, window, cx| {
                                let Some(target_id) = target_id.clone() else {
                                    return;
                                };
                                let nodes = picker.read(cx).nodes.clone();
                                let _ = panel.update(cx, |panel, cx| {
                                    panel.move_nodes(&nodes, target_id, cx);
                                });
                                window.close_dialog(cx);
                            }),
                    ),
            )
        });
        picker.update(cx, |picker, cx| picker.focus_search(window, cx));
    }

    pub(super) fn open_versions_dialog(
        &mut self,
        node: NodeRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = format!("{} “{}”", tr(cx, TextKey::ActionVersions), node.name);
        let close_label = tr(cx, TextKey::ActionClose);
        let panel = cx.entity().downgrade();
        let node_id = node.id.clone();
        let list = cx.new(|_| VersionList::new(panel, node));
        self.version_list = Some(list.downgrade());
        (self.send_command)(EngineCommand::ListVersions { node_id });
        window.open_dialog(cx, move |dialog, _, _| {
            dialog.title(title.clone()).child(list.clone()).footer(
                DialogFooter::new().child(
                    Button::new("dlg-ver-close")
                        .cursor_pointer()
                        .label(close_label)
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
        });
    }

    pub(super) fn open_details_dialog(
        &self,
        node: NodeRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = tr(cx, TextKey::DialogDetailsTitle);
        let close_label = tr(cx, TextKey::ActionClose);
        let name_label = tr(cx, TextKey::ExplorerColName);
        let size_label = tr(cx, TextKey::ExplorerColSize);
        let type_label = tr(cx, TextKey::ExplorerColType);
        let enc_label = tr(cx, TextKey::DialogDetailsEncryption);
        let enc_badge = tr(cx, TextKey::ExplorerEncryptedBadge);
        let hash_hex = node
            .blake3_hash
            .map(|h| blake3_hex(&h))
            .unwrap_or_else(|| "—".to_owned());
        let mime = node.mime_type.clone().unwrap_or_else(|| {
            if node.kind == NodeKind::Folder {
                "folder"
            } else {
                "—"
            }
            .to_owned()
        });
        let size_text = if node.kind == NodeKind::Folder {
            "—".to_owned()
        } else {
            format_bytes(node.size_bytes)
        };
        let modified_label = tr(cx, TextKey::ExplorerColModified);
        let modified_text = format_unix_timestamp(node.modified_at, current_locale(cx));
        let node_name = node.name.clone();

        window.open_dialog(cx, move |dialog, _, cx| {
            dialog
                .title(title)
                .child(
                    v_flex()
                        .gap_2()
                        .py_2()
                        .child(detail_row(name_label, node_name.clone(), cx))
                        .child(detail_row(modified_label, modified_text.clone(), cx))
                        .child(detail_row(size_label, size_text.clone(), cx))
                        .child(detail_row(type_label, mime.clone(), cx))
                        .child(detail_row(enc_label, enc_badge.to_owned(), cx))
                        .child(detail_row("BLAKE3", hash_hex.clone(), cx)),
                )
                .footer(
                    DialogFooter::new().child(
                        Button::new("dlg-dt-close")
                            .cursor_pointer()
                            .label(close_label)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
                )
        });
    }

    pub(super) fn open_delete_dialog(
        &self,
        nodes: Vec<NodeRecord>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let send = self.send_command.clone();
        let subject = match &nodes[..] {
            [node] => format!("“{}”", node.name),
            _ => format!(
                "{} {}",
                nodes.len(),
                tr(cx, TextKey::ExplorerViewSummaryItems)
            ),
        };
        let title = format!("{} {subject}?", tr(cx, TextKey::ActionDelete));
        let trash_body = tr(cx, TextKey::DialogDeleteConfirmBody);
        let perm_checkbox_label = tr(cx, TextKey::DialogDeletePermanentCheckbox);
        let perm_warning = tr(cx, TextKey::DialogDeletePermanentWarning);
        let move_to_trash_label = tr(cx, TextKey::ActionMoveToTrash);
        let perm_delete_label = tr(cx, TextKey::ActionDeletePermanently);
        let cancel_label = tr(cx, TextKey::ActionCancel);
        let node_ids: Vec<String> = nodes.into_iter().map(|n| n.id).collect();
        let permanent_state = cx.new(|_| false);

        window.open_dialog(cx, move |dialog, _, cx| {
            let send = send.clone();
            let node_ids = node_ids.clone();
            let perm_state_toggle = permanent_state.clone();
            let is_permanent = *permanent_state.read(cx);
            let confirm_label = if is_permanent {
                perm_delete_label
            } else {
                move_to_trash_label
            };
            dialog
                .title(title.clone())
                .child(
                    v_flex()
                        .gap_3()
                        .py_2()
                        .child(
                            div()
                                .text_sm()
                                .text_color(if is_permanent {
                                    cx.theme().danger
                                } else {
                                    cx.theme().muted_foreground
                                })
                                .child(if is_permanent {
                                    perm_warning
                                } else {
                                    trash_body
                                }),
                        )
                        .child(
                            Checkbox::new("dlg-del-permanent")
                                .label(perm_checkbox_label)
                                .checked(is_permanent)
                                .on_change(move |checked, window, cx| {
                                    perm_state_toggle.update(cx, |v, cx| {
                                        *v = *checked;
                                        cx.notify();
                                    });
                                    window.refresh();
                                }),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("dlg-del-cancel")
                                .cursor_pointer()
                                .label(cancel_label)
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("dlg-del-confirm")
                                .debug_selector(|| "delete-confirm".to_owned())
                                .when(is_permanent, |b| b.danger())
                                .when(!is_permanent, |b| b.primary())
                                .cursor_pointer()
                                .label(confirm_label)
                                .on_click(move |_, window, cx| {
                                    let node_ids = node_ids.clone();
                                    (send)(if is_permanent {
                                        EngineCommand::PurgeNodes { node_ids }
                                    } else {
                                        EngineCommand::DeleteNodes { node_ids }
                                    });
                                    window.close_dialog(cx);
                                }),
                        ),
                )
        });
    }

    pub(super) fn open_purge_confirm_dialog(
        &self,
        node: NodeRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let send = self.send_command.clone();
        let title = format!(
            "{} “{}”?",
            tr(cx, TextKey::ActionDeletePermanently),
            node.name
        );
        let body = tr(cx, TextKey::DialogDeletePermanentWarning);
        let confirm_label = tr(cx, TextKey::ActionDeletePermanently);
        let cancel_label = tr(cx, TextKey::ActionCancel);
        let node_id = node.id;

        window.open_dialog(cx, move |dialog, _, cx| {
            let send = send.clone();
            let node_id = node_id.clone();
            dialog
                .title(title.clone())
                .child(
                    div()
                        .py_2()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(body),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("dlg-purge-cancel")
                                .cursor_pointer()
                                .label(cancel_label)
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("dlg-purge-confirm")
                                .danger()
                                .cursor_pointer()
                                .label(confirm_label)
                                .on_click(move |_, window, cx| {
                                    (send)(EngineCommand::PurgeNodes {
                                        node_ids: vec![node_id.clone()],
                                    });
                                    window.close_dialog(cx);
                                }),
                        ),
                )
        });
    }

    pub(super) fn open_empty_trash_dialog(&self, window: &mut Window, cx: &mut Context<Self>) {
        let send = self.send_command.clone();
        let title = tr(cx, TextKey::DialogEmptyTrashTitle);
        let body = tr(cx, TextKey::DialogEmptyTrashBody);
        let confirm_label = tr(cx, TextKey::ActionEmptyTrash);
        let cancel_label = tr(cx, TextKey::ActionCancel);

        window.open_dialog(cx, move |dialog, _, cx| {
            let send = send.clone();
            dialog
                .title(title)
                .child(
                    div()
                        .py_2()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(body),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("dlg-empty-trash-cancel")
                                .cursor_pointer()
                                .label(cancel_label)
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("dlg-empty-trash-confirm")
                                .danger()
                                .cursor_pointer()
                                .label(confirm_label)
                                .on_click(move |_, window, cx| {
                                    (send)(EngineCommand::EmptyTrash);
                                    window.close_dialog(cx);
                                }),
                        ),
                )
        });
    }
}
