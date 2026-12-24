//! Fitur Explorer & Galeri Thumbnail WebP untuk NusaDisk.
//!
//! Mendukung navigasi folder (Breadcrumb), filter kategori, pencarian real-time,
//! toggle **Tabel / Galeri**, native file/folder/save picker (`rfd`), serta
//! dialog Buat Folder, Ganti Nama, Detail Enkripsi, dan Hapus (soft-delete).

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::{
    AppContext as _, Context, Entity, FontWeight, Image, ImageFormat, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window,
    assets::IconName as LucideIcon,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        dialog::DialogFooter,
        h_flex,
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement as _,
        v_flex,
    },
    div, img,
    prelude::FluentBuilder as _,
    px,
};
use nusadisk_core::{
    EngineCommand,
    db::{NodeKind, NodeRecord, TrashedNodeRecord},
};
use nusadisk_shared::{
    ExplorerFilter, TextKey, current_locale, format_bytes, format_unix_timestamp, tr,
};

type CommandSink = Rc<dyn Fn(EngineCommand)>;
type OpenInDriveSink = Rc<dyn Fn(String)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Table,
    Gallery,
}

/// Panel utama Explorer & Galeri yang dimiliki sebagai `Entity<ExplorerPanel>`.
pub struct ExplorerPanel {
    filter: ExplorerFilter,
    view_mode: ViewMode,
    current_parent_id: Option<String>,
    breadcrumbs: Vec<NodeRecord>,
    nodes: Vec<NodeRecord>,
    trashed_items: Vec<TrashedNodeRecord>,
    thumbnails: HashMap<String, Arc<Image>>,
    search_input: Entity<InputState>,
    search_query: String,
    telegram_connected: bool,
    mounted_drive: Option<char>,
    send_command: CommandSink,
    on_open_in_drive: Option<OpenInDriveSink>,
    _search_sub: Subscription,
}

impl ExplorerPanel {
    pub fn new(send_command: CommandSink, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_placeholder = tr(cx, TextKey::ExplorerSearchPlaceholder);
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder(search_placeholder));
        let search_sub = cx.subscribe(&search_input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let next = input.read(cx).value().to_string();
                if next != this.search_query {
                    this.search_query = next;
                    this.refresh(cx);
                }
            }
        });

        Self {
            filter: ExplorerFilter::All,
            view_mode: ViewMode::Table,
            current_parent_id: None,
            breadcrumbs: Vec::new(),
            nodes: Vec::new(),
            trashed_items: Vec::new(),
            thumbnails: HashMap::new(),
            search_input,
            search_query: String::new(),
            telegram_connected: false,
            mounted_drive: None,
            send_command,
            on_open_in_drive: None,
            _search_sub: search_sub,
        }
    }

    pub fn set_open_in_drive_handler(&mut self, handler: OpenInDriveSink) {
        self.on_open_in_drive = Some(handler);
    }

    pub fn set_mounted_drive(&mut self, drive: Option<char>, cx: &mut Context<Self>) {
        if self.mounted_drive != drive {
            self.mounted_drive = drive;
            cx.notify();
        }
    }

    pub fn filter(&self) -> ExplorerFilter {
        self.filter
    }

    pub fn set_filter(&mut self, filter: ExplorerFilter, cx: &mut Context<Self>) {
        if self.filter != filter {
            self.filter = filter;
            if filter == ExplorerFilter::Photos {
                self.view_mode = ViewMode::Gallery;
            } else if filter == ExplorerFilter::Trash {
                self.view_mode = ViewMode::Table;
                self.current_parent_id = None;
            }
            self.refresh(cx);
            cx.notify();
        }
    }

    pub fn set_telegram_connected(&mut self, connected: bool, cx: &mut Context<Self>) {
        if self.telegram_connected != connected {
            self.telegram_connected = connected;
            cx.notify();
        }
    }

    pub fn refresh(&self, _cx: &mut Context<Self>) {
        let category = match self.filter {
            ExplorerFilter::All => "all",
            ExplorerFilter::Photos => "photos",
            ExplorerFilter::Videos => "videos",
            ExplorerFilter::IsoArchives => "iso",
            ExplorerFilter::Trash => "trash",
        };
        let search = if self.search_query.trim().is_empty() {
            None
        } else {
            Some(self.search_query.trim().to_owned())
        };
        (self.send_command)(EngineCommand::ListNodesFiltered {
            parent_id: if self.filter == ExplorerFilter::Trash {
                None
            } else {
                self.current_parent_id.clone()
            },
            category: Some(category.to_owned()),
            search,
        });
    }

    pub fn on_explorer_snapshot(
        &mut self,
        parent_id: Option<String>,
        breadcrumbs: Vec<NodeRecord>,
        nodes: Vec<NodeRecord>,
        trashed_items: Vec<TrashedNodeRecord>,
        cx: &mut Context<Self>,
    ) {
        if self.filter != ExplorerFilter::Trash {
            self.current_parent_id = parent_id;
        }
        self.breadcrumbs = breadcrumbs;

        // Minta thumbnail terenkripsi yang belum di-cache untuk file gambar/video.
        let missing_thumbs: Vec<String> = nodes
            .iter()
            .filter(|n| {
                n.kind == NodeKind::File
                    && !self.thumbnails.contains_key(&n.id)
                    && n.mime_type
                        .as_deref()
                        .is_some_and(|m| m.starts_with("image/") || m.starts_with("video/"))
            })
            .map(|n| n.id.clone())
            .collect();
        if !missing_thumbs.is_empty() {
            (self.send_command)(EngineCommand::LoadThumbnails {
                node_ids: missing_thumbs,
            });
        }

        self.nodes = nodes;
        self.trashed_items = trashed_items;
        cx.notify();
    }

    pub fn on_thumbnails_loaded(
        &mut self,
        items: Vec<(String, u32, u32, Vec<u8>)>,
        cx: &mut Context<Self>,
    ) {
        for (node_id, _w, _h, webp_bytes) in items {
            let image = Arc::new(Image::from_bytes(ImageFormat::Webp, webp_bytes));
            self.thumbnails.insert(node_id, image);
        }
        cx.notify();
    }

    fn navigate_to(&mut self, parent_id: Option<String>, cx: &mut Context<Self>) {
        self.current_parent_id = parent_id;
        self.filter = ExplorerFilter::All;
        self.refresh(cx);
        cx.notify();
    }

    fn pick_upload_files(&mut self, cx: &mut Context<Self>) {
        let send = self.send_command.clone();
        let parent_id = self.current_parent_id.clone();
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let files = rfd::FileDialog::new().pick_files();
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

    fn pick_upload_folder(&mut self, cx: &mut Context<Self>) {
        let send = self.send_command.clone();
        let parent_id = self.current_parent_id.clone();
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let folder = rfd::FileDialog::new().pick_folder();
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

    fn pick_download(&self, node: NodeRecord, cx: &mut Context<Self>) {
        let send = self.send_command.clone();
        let node_id = node.id;
        let name = node.name;
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let dest = rfd::FileDialog::new().set_file_name(&name).save_file();
            let _ = tx.send_blocking(dest);
        });
        cx.spawn(async move |_this, _cx| {
            if let Ok(Some(dest_path)) = rx.recv().await {
                (send)(EngineCommand::EnqueueDownload { node_id, dest_path });
            }
        })
        .detach();
    }

    fn open_new_folder_dialog(&self, window: &mut Window, cx: &mut Context<Self>) {
        let send = self.send_command.clone();
        let parent_id = self.current_parent_id.clone();
        let title = tr(cx, TextKey::DialogNewFolderTitle);
        let placeholder = tr(cx, TextKey::DialogNewFolderPlaceholder);
        let create_label = tr(cx, TextKey::ActionCreate);
        let cancel_label = tr(cx, TextKey::ActionCancel);
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));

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

    fn open_rename_dialog(&self, node: NodeRecord, window: &mut Window, cx: &mut Context<Self>) {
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

    fn open_details_dialog(&self, node: NodeRecord, window: &mut Window, cx: &mut Context<Self>) {
        let title = tr(cx, TextKey::DialogDetailsTitle);
        let close_label = tr(cx, TextKey::ActionClose);
        let name_label = tr(cx, TextKey::ExplorerColName);
        let size_label = tr(cx, TextKey::ExplorerColSize);
        let type_label = tr(cx, TextKey::ExplorerColType);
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
        let node_name = node.name.clone();

        window.open_dialog(cx, move |dialog, _, cx| {
            dialog
                .title(title)
                .child(
                    v_flex()
                        .gap_2()
                        .py_2()
                        .child(detail_row(name_label, node_name.clone(), cx))
                        .child(detail_row(size_label, size_text.clone(), cx))
                        .child(detail_row(type_label, mime.clone(), cx))
                        .child(detail_row("Enkripsi", enc_badge.to_owned(), cx))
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

    fn open_delete_dialog(&self, node: NodeRecord, window: &mut Window, cx: &mut Context<Self>) {
        let send = self.send_command.clone();
        let title = format!("{} “{}”?", tr(cx, TextKey::ActionDelete), node.name);
        let trash_body = tr(cx, TextKey::DialogDeleteConfirmBody);
        let perm_checkbox_label = tr(cx, TextKey::DialogDeletePermanentCheckbox);
        let perm_warning = tr(cx, TextKey::DialogDeletePermanentWarning);
        let move_to_trash_label = tr(cx, TextKey::ActionMoveToTrash);
        let perm_delete_label = tr(cx, TextKey::ActionDeletePermanently);
        let cancel_label = tr(cx, TextKey::ActionCancel);
        let node_id = node.id.clone();
        let permanent_state = cx.new(|_| false);

        window.open_dialog(cx, move |dialog, _, cx| {
            let send = send.clone();
            let node_id = node_id.clone();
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
                                .when(is_permanent, |b| b.danger())
                                .when(!is_permanent, |b| b.primary())
                                .cursor_pointer()
                                .label(confirm_label)
                                .on_click(move |_, window, cx| {
                                    if is_permanent {
                                        (send)(EngineCommand::PurgeNodes {
                                            node_ids: vec![node_id.clone()],
                                        });
                                    } else {
                                        (send)(EngineCommand::DeleteNode {
                                            node_id: node_id.clone(),
                                        });
                                    }
                                    window.close_dialog(cx);
                                }),
                        ),
                )
        });
    }

    fn open_purge_confirm_dialog(
        &self,
        item: TrashedNodeRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let send = self.send_command.clone();
        let title = format!(
            "{} “{}”?",
            tr(cx, TextKey::ActionDeletePermanently),
            item.node.name
        );
        let body = tr(cx, TextKey::DialogDeletePermanentWarning);
        let confirm_label = tr(cx, TextKey::ActionDeletePermanently);
        let cancel_label = tr(cx, TextKey::ActionCancel);
        let node_id = item.node.id;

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

    fn open_empty_trash_dialog(&self, window: &mut Window, cx: &mut Context<Self>) {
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

    fn node_icon(node: &NodeRecord) -> LucideIcon {
        if node.kind == NodeKind::Folder {
            return LucideIcon::Folder;
        }
        let mime = node.mime_type.as_deref().unwrap_or("");
        if mime.starts_with("image/") {
            LucideIcon::Image
        } else if mime.starts_with("video/") {
            LucideIcon::Video
        } else {
            LucideIcon::File
        }
    }

    fn render_breadcrumbs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut bar = h_flex()
            .flex_1()
            .min_w(px(120.0))
            .gap_1()
            .items_center()
            .flex_wrap()
            .child(
                Button::new("bc-root")
                    .xsmall()
                    .ghost()
                    .cursor_pointer()
                    .icon(LucideIcon::HardDrive)
                    .label(tr(cx, TextKey::ExplorerRootBreadcrumb))
                    .on_click(cx.listener(|this, _, _, cx| this.navigate_to(None, cx))),
            );
        for crumb in &self.breadcrumbs {
            let id = crumb.id.clone();
            let bc_id = SharedString::from(format!("bc-{}", crumb.id));
            bar = bar
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("/"),
                )
                .child(
                    Button::new(bc_id)
                        .xsmall()
                        .ghost()
                        .cursor_pointer()
                        .label(crumb.name.clone())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.navigate_to(Some(id.clone()), cx);
                        })),
                );
        }
        // Ikut `flex_wrap`: turun ke baris kedua saat jendela sempit, bukan
        // mendorong tombol unggah keluar layar.
        bar.when(!self.nodes.is_empty(), |bar| {
            bar.child(
                div()
                    .ml_auto()
                    .text_xs()
                    .whitespace_nowrap()
                    .text_color(cx.theme().muted_foreground)
                    .child(self.view_summary(cx)),
            )
        })
    }

    fn view_summary(&self, cx: &Context<Self>) -> String {
        let (folders, files, bytes) = summarize_visible_nodes(&self.nodes);
        if files == 0 {
            return format!("{folders} {}", tr(cx, TextKey::StatusFolderUnit));
        }
        let unit = if folders == 0 {
            TextKey::StatusFileUnit
        } else {
            TextKey::ExplorerViewSummaryItems
        };
        format!(
            "{} {} · {}",
            folders + files,
            tr(cx, unit),
            format_bytes(bytes)
        )
    }

    fn render_table_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let col_name = tr(cx, TextKey::ExplorerColName);
        let col_size = tr(cx, TextKey::ExplorerColSize);
        let col_type = tr(cx, TextKey::ExplorerColType);
        let col_actions = tr(cx, TextKey::ExplorerColActions);

        let mut list = v_flex().w_full().min_h_0().child(
            h_flex()
                .w_full()
                .px_4()
                .py_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().muted)
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(cx.theme().muted_foreground)
                .child(div().flex_1().min_w_0().child(col_name))
                .child(div().w(px(110.0)).child(col_size))
                .child(div().w(px(100.0)).child(col_type))
                .child(div().w(px(148.0)).child(col_actions)),
        );

        for node in &self.nodes {
            let is_folder = node.kind == NodeKind::Folder;
            let row_id = SharedString::from(format!("node-row-{}", node.id));
            let dl_id = SharedString::from(format!("node-dl-{}", node.id));
            let rn_id = SharedString::from(format!("node-rn-{}", node.id));
            let dt_id = SharedString::from(format!("node-dt-{}", node.id));
            let del_id = SharedString::from(format!("node-del-{}", node.id));
            let node_main = node.clone();
            let node_dl = node.clone();
            let node_rn = node.clone();
            let node_dt = node.clone();
            let node_del = node.clone();
            let size_text = if is_folder {
                "—".to_owned()
            } else {
                format_bytes(node.size_bytes)
            };
            let type_text = if is_folder {
                tr(cx, TextKey::ExplorerTypeFolder)
            } else {
                tr(cx, TextKey::ExplorerTypeFile)
            };

            list = list.child(
                h_flex()
                    .id(row_id)
                    .w_full()
                    .px_4()
                    .py_2()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .hover(|s| s.bg(cx.theme().accent))
                    .child(
                        h_flex()
                            .id(SharedString::from(format!("node-main-{}", node.id)))
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if is_folder {
                                    this.navigate_to(Some(node_main.id.clone()), cx);
                                } else {
                                    this.open_details_dialog(node_main.clone(), window, cx);
                                }
                            }))
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_2()
                                    .items_center()
                                    .child(Icon::new(Self::node_icon(node)).small().text_color(
                                        if is_folder {
                                            cx.theme().primary
                                        } else {
                                            cx.theme().muted_foreground
                                        },
                                    ))
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(if is_folder {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(cx.theme().foreground)
                                            .truncate()
                                            .child(node.name.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .w(px(110.0))
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_color(cx.theme().muted_foreground)
                                    .child(size_text),
                            )
                            .child(
                                div()
                                    .w(px(100.0))
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(type_text),
                            ),
                    )
                    .child(
                        h_flex()
                            .w(px(178.0))
                            .gap_1()
                            .when(!is_folder && self.mounted_drive.is_some(), |this| {
                                let node_drv = node.clone();
                                let drv_id = SharedString::from(format!("drv-{}", node.id));
                                this.child(
                                    Button::new(drv_id)
                                        .xsmall()
                                        .ghost()
                                        .cursor_pointer()
                                        .icon(LucideIcon::ExternalLink)
                                        .tooltip(tr(cx, TextKey::ActionOpenInDrive))
                                        .on_click(cx.listener(move |this, _, _, _| {
                                            if let Some(ref handler) = this.on_open_in_drive {
                                                handler(node_drv.id.clone());
                                            }
                                        })),
                                )
                            })
                            .when(!is_folder, |this| {
                                this.child(
                                    Button::new(dl_id)
                                        .xsmall()
                                        .ghost()
                                        .disabled(!self.telegram_connected)
                                        .when(self.telegram_connected, |b| b.cursor_pointer())
                                        .icon(LucideIcon::Download)
                                        .tooltip(tr(cx, TextKey::ActionDownload))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.pick_download(node_dl.clone(), cx);
                                        })),
                                )
                            })
                            .child(
                                Button::new(rn_id)
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .icon(LucideIcon::Pencil)
                                    .tooltip(tr(cx, TextKey::ActionRename))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_rename_dialog(node_rn.clone(), window, cx);
                                    })),
                            )
                            .child(
                                Button::new(dt_id)
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .icon(LucideIcon::Info)
                                    .tooltip(tr(cx, TextKey::ActionDetails))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_details_dialog(node_dt.clone(), window, cx);
                                    })),
                            )
                            .child(
                                Button::new(del_id)
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .icon(LucideIcon::Trash)
                                    .tooltip(tr(cx, TextKey::ActionDelete))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_delete_dialog(node_del.clone(), window, cx);
                                    })),
                            ),
                    ),
            );
        }

        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scrollbar()
            .child(list)
    }

    fn render_gallery_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut grid = h_flex().w_full().p_4().gap_3().flex_wrap().items_start();
        for node in &self.nodes {
            let is_folder = node.kind == NodeKind::Folder;
            let card_id = SharedString::from(format!("gal-{}", node.id));
            let node_open = node.clone();
            let node_rn = node.clone();
            let node_dl = node.clone();
            let node_del = node.clone();
            let thumb_opt = self.thumbnails.get(&node.id).cloned();

            let preview = if let Some(image) = thumb_opt {
                div()
                    .w_full()
                    .h(px(110.0))
                    .rounded(cx.theme().radius)
                    .overflow_hidden()
                    .bg(cx.theme().muted)
                    .child(img(image).size_full())
                    .into_any_element()
            } else {
                v_flex()
                    .w_full()
                    .h(px(110.0))
                    .rounded(cx.theme().radius)
                    .bg(cx.theme().muted)
                    .items_center()
                    .justify_center()
                    .child(
                        Icon::new(Self::node_icon(node))
                            .large()
                            .text_color(if is_folder {
                                cx.theme().primary
                            } else {
                                cx.theme().muted_foreground
                            }),
                    )
                    .into_any_element()
            };

            let sub_text = if is_folder {
                tr(cx, TextKey::ExplorerTypeFolder).to_owned()
            } else {
                format_bytes(node.size_bytes)
            };

            grid = grid.child(
                v_flex()
                    .id(card_id)
                    .w(px(164.0))
                    .gap_2()
                    .p_2()
                    .rounded(cx.theme().radius_lg)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().popover)
                    .hover(|s| s.border_color(cx.theme().primary))
                    .child(
                        v_flex()
                            .id(SharedString::from(format!("gal-open-{}", node.id)))
                            .w_full()
                            .gap_2()
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if is_folder {
                                    this.navigate_to(Some(node_open.id.clone()), cx);
                                } else {
                                    this.open_details_dialog(node_open.clone(), window, cx);
                                }
                            }))
                            .child(preview)
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(cx.theme().foreground)
                                    .truncate()
                                    .child(node.name.clone()),
                            ),
                    )
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(sub_text),
                            )
                            .child(
                                h_flex()
                                    .gap_0p5()
                                    .when(is_folder, |this| {
                                        this.child(
                                            Button::new(SharedString::from(format!(
                                                "grn-{}",
                                                node.id
                                            )))
                                            .xsmall()
                                            .ghost()
                                            .cursor_pointer()
                                            .icon(LucideIcon::Pencil)
                                            .tooltip(tr(cx, TextKey::ActionRename))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.open_rename_dialog(
                                                    node_rn.clone(),
                                                    window,
                                                    cx,
                                                );
                                            })),
                                        )
                                    })
                                    .when(!is_folder && self.mounted_drive.is_some(), |this| {
                                        let node_drv = node.clone();
                                        this.child(
                                            Button::new(SharedString::from(format!(
                                                "gdrive-{}",
                                                node.id
                                            )))
                                            .xsmall()
                                            .ghost()
                                            .cursor_pointer()
                                            .icon(LucideIcon::ExternalLink)
                                            .tooltip(tr(cx, TextKey::ActionOpenInDrive))
                                            .on_click(cx.listener(move |this, _, _, _| {
                                                if let Some(ref handler) = this.on_open_in_drive {
                                                    handler(node_drv.id.clone());
                                                }
                                            })),
                                        )
                                    })
                                    .when(!is_folder, |this| {
                                        this.child(
                                            Button::new(SharedString::from(format!(
                                                "gdl-{}",
                                                node.id
                                            )))
                                            .xsmall()
                                            .ghost()
                                            .disabled(!self.telegram_connected)
                                            .when(self.telegram_connected, |b| b.cursor_pointer())
                                            .icon(LucideIcon::Download)
                                            .tooltip(tr(cx, TextKey::ActionDownload))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.pick_download(node_dl.clone(), cx);
                                            })),
                                        )
                                    })
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "gdel-{}",
                                            node.id
                                        )))
                                        .xsmall()
                                        .ghost()
                                        .cursor_pointer()
                                        .icon(LucideIcon::Trash)
                                        .tooltip(tr(cx, TextKey::ActionDelete))
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.open_delete_dialog(
                                                    node_del.clone(),
                                                    window,
                                                    cx,
                                                );
                                            }),
                                        ),
                                    ),
                            ),
                    ),
            );
        }

        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scrollbar()
            .child(grid)
    }

    fn render_trash_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let col_name = tr(cx, TextKey::ExplorerColName);
        let col_origin = tr(cx, TextKey::TrashColOriginalLocation);
        let col_size = tr(cx, TextKey::ExplorerColSize);
        let col_deleted = tr(cx, TextKey::TrashColDeletedAt);
        let col_actions = tr(cx, TextKey::ExplorerColActions);
        let item_unit = tr(cx, TextKey::TrashFolderSummaryItems);
        let restore_tip = tr(cx, TextKey::ActionRestore);
        let purge_tip = tr(cx, TextKey::ActionDeletePermanently);
        let locale = current_locale(cx);

        let mut list = v_flex().w_full().min_h_0().child(
            h_flex()
                .w_full()
                .px_4()
                .py_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().muted)
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(cx.theme().muted_foreground)
                .child(div().flex_1().min_w_0().child(col_name))
                .child(div().w(px(180.0)).child(col_origin))
                .child(div().w(px(100.0)).child(col_size))
                .child(div().w(px(140.0)).child(col_deleted))
                .child(div().w(px(96.0)).child(col_actions)),
        );

        for item in &self.trashed_items {
            let is_folder = item.node.kind == NodeKind::Folder;
            let row_id = SharedString::from(format!("trash-row-{}", item.node.id));
            let restore_id = SharedString::from(format!("trash-restore-{}", item.node.id));
            let purge_id = SharedString::from(format!("trash-purge-{}", item.node.id));
            let restore_node_id = item.node.id.clone();
            let send_restore = self.send_command.clone();
            let item_purge = item.clone();
            let size_text = if is_folder && item.total_size_bytes == 0 && item.descendant_count == 0
            {
                "—".to_owned()
            } else {
                format_bytes(item.total_size_bytes)
            };
            let deleted_text = item
                .node
                .deleted_at
                .map(|ts| format_unix_timestamp(ts, locale))
                .unwrap_or_else(|| "—".to_owned());

            list = list.child(
                h_flex()
                    .id(row_id)
                    .w_full()
                    .px_4()
                    .py_2()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .hover(|s| s.bg(cx.theme().accent))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .items_center()
                            .child(Icon::new(Self::node_icon(&item.node)).small().text_color(
                                if is_folder {
                                    cx.theme().primary
                                } else {
                                    cx.theme().muted_foreground
                                },
                            ))
                            .child(
                                v_flex()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(if is_folder {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(cx.theme().foreground)
                                            .truncate()
                                            .child(item.node.name.clone()),
                                    )
                                    .when(is_folder && item.descendant_count > 0, |this| {
                                        this.child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(format!(
                                                    "{} {item_unit}",
                                                    item.descendant_count
                                                )),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .w(px(180.0))
                            .pr_2()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .truncate()
                            .child(item.original_path.clone()),
                    )
                    .child(
                        div()
                            .w(px(100.0))
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(cx.theme().muted_foreground)
                            .child(size_text),
                    )
                    .child(
                        div()
                            .w(px(140.0))
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(deleted_text),
                    )
                    .child(
                        h_flex()
                            .w(px(96.0))
                            .gap_1()
                            .child(
                                Button::new(restore_id)
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .icon(LucideIcon::Undo2)
                                    .tooltip(restore_tip)
                                    .on_click(move |_, _, _| {
                                        (send_restore)(EngineCommand::RestoreNode {
                                            node_id: restore_node_id.clone(),
                                        });
                                    }),
                            )
                            .child(
                                Button::new(purge_id)
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .icon(LucideIcon::Trash)
                                    .tooltip(purge_tip)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_purge_confirm_dialog(
                                            item_purge.clone(),
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    ),
            );
        }

        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scrollbar()
            .child(list)
    }
}

impl Render for ExplorerPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_trash = self.filter == ExplorerFilter::Trash;
        let upload_files_label = tr(cx, TextKey::ActionUploadFiles);
        let upload_folder_label = tr(cx, TextKey::ActionUploadFolder);
        let new_folder_label = tr(cx, TextKey::ActionNewFolder);

        let body = if is_trash {
            if self.trashed_items.is_empty() {
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .p_8()
                    .gap_3()
                    .child(
                        div()
                            .p_4()
                            .rounded(cx.theme().radius_lg)
                            .bg(cx.theme().muted)
                            .child(
                                Icon::new(LucideIcon::Trash)
                                    .large()
                                    .text_color(cx.theme().muted_foreground),
                            ),
                    )
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child(tr(cx, TextKey::TrashEmptyTitle)),
                    )
                    .child(
                        div()
                            .max_w(px(460.0))
                            .text_sm()
                            .text_center()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr(cx, TextKey::TrashEmptyBody)),
                    )
                    .into_any_element()
            } else {
                self.render_trash_view(cx).into_any_element()
            }
        } else if self.nodes.is_empty() {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .p_8()
                .gap_3()
                .child(
                    div()
                        .p_4()
                        .rounded(cx.theme().radius_lg)
                        .bg(cx.theme().muted)
                        .child(
                            Icon::new(LucideIcon::ShieldCheck)
                                .large()
                                .text_color(cx.theme().primary),
                        ),
                )
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(cx.theme().foreground)
                        .child(tr(cx, TextKey::ExplorerEmptyVaultTitle)),
                )
                .child(
                    div()
                        .max_w(px(460.0))
                        .text_sm()
                        .text_center()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr(cx, TextKey::ExplorerEmptyVaultBody)),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("empty-upload-files")
                                .small()
                                .primary()
                                .disabled(!self.telegram_connected)
                                .when(self.telegram_connected, |b| b.cursor_pointer())
                                .icon(LucideIcon::Upload)
                                .label(upload_files_label)
                                .on_click(cx.listener(|this, _, _, cx| this.pick_upload_files(cx))),
                        )
                        .child(
                            Button::new("empty-new-folder")
                                .small()
                                .outline()
                                .cursor_pointer()
                                .icon(LucideIcon::FolderPlus)
                                .label(new_folder_label)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_new_folder_dialog(window, cx);
                                })),
                        ),
                )
                .into_any_element()
        } else if self.view_mode == ViewMode::Gallery {
            self.render_gallery_view(cx).into_any_element()
        } else {
            self.render_table_view(cx).into_any_element()
        };

        v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .bg(cx.theme().background)
            .child(
                h_flex()
                    .w_full()
                    .px_4()
                    .py_2p5()
                    .gap_3()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(if is_trash {
                        v_flex()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .child(
                                        Icon::new(LucideIcon::Trash)
                                            .small()
                                            .text_color(cx.theme().muted_foreground),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(cx.theme().foreground)
                                            .child(tr(cx, TextKey::NavTrash)),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(tr(cx, TextKey::TrashInfoBanner)),
                            )
                            .into_any_element()
                    } else {
                        self.render_breadcrumbs(cx).into_any_element()
                    })
                    .child(
                        h_flex()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .w(px(210.0))
                                    .min_w_0()
                                    .child(Input::new(&self.search_input)),
                            )
                            .when(is_trash, |this| {
                                let has_items = !self.trashed_items.is_empty();
                                this.child(
                                    Button::new("trash-empty-all")
                                        .small()
                                        .danger()
                                        .disabled(!has_items)
                                        .when(has_items, |b| b.cursor_pointer())
                                        .icon(LucideIcon::Trash)
                                        .label(tr(cx, TextKey::ActionEmptyTrash))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.open_empty_trash_dialog(window, cx);
                                        })),
                                )
                            })
                            .when(!is_trash, |this| {
                                this.child(
                                    h_flex()
                                        .gap_1()
                                        .child(
                                            Button::new("view-mode-table")
                                                .xsmall()
                                                .outline()
                                                .cursor_pointer()
                                                .selected(self.view_mode == ViewMode::Table)
                                                .icon(LucideIcon::List)
                                                .tooltip(tr(cx, TextKey::ExplorerViewTable))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.view_mode = ViewMode::Table;
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Button::new("view-mode-gallery")
                                                .xsmall()
                                                .outline()
                                                .cursor_pointer()
                                                .selected(self.view_mode == ViewMode::Gallery)
                                                .icon(LucideIcon::LayoutGrid)
                                                .tooltip(tr(cx, TextKey::ExplorerViewGallery))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.view_mode = ViewMode::Gallery;
                                                    cx.notify();
                                                })),
                                        ),
                                )
                                .child(
                                    Button::new("explorer-new-folder")
                                        .small()
                                        .outline()
                                        .cursor_pointer()
                                        .icon(LucideIcon::FolderPlus)
                                        .tooltip(new_folder_label)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.open_new_folder_dialog(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("explorer-upload-files")
                                        .small()
                                        .primary()
                                        .disabled(!self.telegram_connected)
                                        .when(self.telegram_connected, |b| b.cursor_pointer())
                                        .icon(LucideIcon::Upload)
                                        .label(upload_files_label)
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.pick_upload_files(cx)
                                            }),
                                        ),
                                )
                                .child(
                                    Button::new("explorer-upload-folder")
                                        .small()
                                        .disabled(!self.telegram_connected)
                                        .when(self.telegram_connected, |b| b.cursor_pointer())
                                        .icon(LucideIcon::FolderUp)
                                        .label(upload_folder_label)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.pick_upload_folder(cx)
                                        })),
                                )
                            }),
                    ),
            )
            .child(body)
    }
}

fn detail_row(label: &str, value: String, cx: &gpui_kit::App) -> impl IntoElement {
    h_flex()
        .w_full()
        .gap_3()
        .justify_between()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(cx.theme().muted_foreground)
                .child(label.to_owned()),
        )
        .child(
            div()
                .max_w(px(320.0))
                .text_xs()
                .font_family(cx.theme().mono_font_family.clone())
                .text_color(cx.theme().foreground)
                .truncate()
                .child(value),
        )
}

/// Menghitung `(folder, file, total byte file)` dari node yang sedang tampil.
fn summarize_visible_nodes(nodes: &[NodeRecord]) -> (usize, usize, u64) {
    nodes
        .iter()
        .fold((0, 0, 0), |(folders, files, bytes), node| match node.kind {
            NodeKind::Folder => (folders + 1, files, bytes),
            NodeKind::File => (folders, files + 1, bytes + node.size_bytes),
        })
}

fn blake3_hex(bytes: &[u8; 32]) -> String {
    let mut s = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_blake3_digest_as_lowercase_64_hex() {
        let mut bytes = [0u8; 32];
        bytes[0] = 0xab;
        bytes[31] = 0x0f;
        let hex = blake3_hex(&bytes);
        assert_eq!(hex.len(), 64);
        assert!(hex.starts_with("ab"));
        assert!(hex.ends_with("0f"));
    }

    #[test]
    fn summarizes_visible_folders_files_and_bytes() {
        let node = |kind, size_bytes| NodeRecord {
            id: String::new(),
            parent_id: None,
            name: String::new(),
            kind,
            size_bytes,
            mime_type: None,
            blake3_hash: None,
            created_at: 0,
            modified_at: 0,
            deleted_at: None,
        };
        assert_eq!(summarize_visible_nodes(&[]), (0, 0, 0));
        let nodes = [
            node(NodeKind::Folder, 0),
            node(NodeKind::File, 100),
            node(NodeKind::File, 25),
        ];
        assert_eq!(summarize_visible_nodes(&nodes), (1, 2, 125));
    }

    #[test]
    fn explorer_filters_have_unique_element_ids() {
        let ids: std::collections::HashSet<&str> =
            ExplorerFilter::ALL.iter().map(|f| f.element_id()).collect();
        assert_eq!(ids.len(), ExplorerFilter::ALL.len());
    }
}
