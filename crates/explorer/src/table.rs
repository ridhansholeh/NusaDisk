//! Tampilan tabel.

use gpui_kit::{ClickEvent, Pixels};
use nusadisk_shared::{current_locale, format_unix_timestamp};

use super::*;

// Lebar kolom di judul dan baris. Kolom nama memakai sisanya, yang di jendela
// terkecil tinggal sekitar 150 px.
const MODIFIED_WIDTH: Pixels = px(128.0);
const SIZE_WIDTH: Pixels = px(84.0);
const TYPE_WIDTH: Pixels = px(64.0);
const ACTIONS_WIDTH: Pixels = px(178.0);

impl ExplorerPanel {
    /// Baris tetap di atas daftar: aksi massal selama ada item terpilih, selain
    /// itu pilihan urutan. Tingginya sama agar daftar tidak bergeser.
    pub(super) fn render_list_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let count = self.selected_ids.len();
        let all = count > 0 && count == self.nodes.len();
        let select_all_label = tr(cx, TextKey::ActionSelectAll);
        let header = h_flex()
            .w_full()
            .h(px(36.0))
            .flex_none()
            .px_4()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted)
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .child(
                div().w(px(28.0)).flex_none().child(
                    Checkbox::new("pick-all")
                        .debug_selector(|| "pick-all".to_owned())
                        .small()
                        .cursor_pointer()
                        .checked(all)
                        .indeterminate(count > 0 && !all)
                        .tooltip(select_all_label)
                        .accessibility_label(select_all_label)
                        .on_mouse_down(MouseButton::Left, cx.listener(Self::take_focus))
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            if *checked {
                                this.select_all(cx);
                            } else {
                                this.clear_selection(cx);
                            }
                        })),
                ),
            );
        if count == 0 && self.view_mode == ViewMode::Gallery {
            header
                .gap_4()
                .child(self.sort_header(SortKey::Name, TextKey::ExplorerColName, cx))
                .child(self.sort_header(SortKey::Modified, TextKey::ExplorerColModified, cx))
                .child(self.sort_header(SortKey::Size, TextKey::ExplorerColSize, cx))
                .child(self.sort_header(SortKey::Type, TextKey::ExplorerColType, cx))
        } else if count == 0 {
            header
                .text_color(cx.theme().muted_foreground)
                .child(h_flex().flex_1().min_w_0().child(self.sort_header(
                    SortKey::Name,
                    TextKey::ExplorerColName,
                    cx,
                )))
                .child(
                    h_flex()
                        .debug_selector(|| "col-modified".to_owned())
                        .w(MODIFIED_WIDTH)
                        .flex_none()
                        .child(self.sort_header(
                            SortKey::Modified,
                            TextKey::ExplorerColModified,
                            cx,
                        )),
                )
                .child(h_flex().w(SIZE_WIDTH).flex_none().child(self.sort_header(
                    SortKey::Size,
                    TextKey::ExplorerColSize,
                    cx,
                )))
                .child(h_flex().w(TYPE_WIDTH).flex_none().child(self.sort_header(
                    SortKey::Type,
                    TextKey::ExplorerColType,
                    cx,
                )))
                .child(
                    div()
                        .w(ACTIONS_WIDTH)
                        .flex_none()
                        .child(tr(cx, TextKey::ExplorerColActions)),
                )
        } else {
            header
                .gap_2()
                .child(
                    div()
                        .debug_selector(|| "bulk-count".to_owned())
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(format!(
                            "{count} {}",
                            tr(cx, TextKey::ExplorerSelectedCount)
                        )),
                )
                .child(
                    Button::new("bulk-download")
                        .debug_selector(|| "bulk-download".to_owned())
                        .xsmall()
                        .outline()
                        .disabled(!self.telegram_connected)
                        .when(self.telegram_connected, |b| b.cursor_pointer())
                        .icon(LucideIcon::Download)
                        .label(tr(cx, TextKey::ActionDownload))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.pick_download(this.selected_nodes(), window, cx);
                        })),
                )
                .child(
                    Button::new("bulk-move")
                        .debug_selector(|| "bulk-move".to_owned())
                        .xsmall()
                        .primary()
                        .cursor_pointer()
                        .icon(LucideIcon::FolderInput)
                        .label(tr(cx, TextKey::ActionMoveTo))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_move_dialog(this.selected_nodes(), window, cx);
                        })),
                )
                .child(
                    Button::new("bulk-delete")
                        .debug_selector(|| "bulk-delete".to_owned())
                        .xsmall()
                        .outline()
                        .cursor_pointer()
                        .icon(LucideIcon::Trash)
                        .label(tr(cx, TextKey::ActionDelete))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_delete_dialog(this.selected_nodes(), window, cx);
                        })),
                )
                .child(
                    Button::new("bulk-clear")
                        .debug_selector(|| "bulk-clear".to_owned())
                        .xsmall()
                        .ghost()
                        .cursor_pointer()
                        .icon(LucideIcon::X)
                        .label(tr(cx, TextKey::ActionClearSelection))
                        .on_click(cx.listener(|this, _, _, cx| this.clear_selection(cx))),
                )
        }
    }

    pub(super) fn render_table_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let selected: Rc<[NodeRecord]> = self.selected_nodes().into();
        let locale = current_locale(cx);
        let mut list = v_flex().w_full().min_h_0();

        for node in &self.nodes {
            let is_folder = node.kind == NodeKind::Folder;
            let row_id = SharedString::from(format!("node-row-{}", node.id));
            let dl_id = SharedString::from(format!("node-dl-{}", node.id));
            let rn_id = SharedString::from(format!("node-rn-{}", node.id));
            let dt_id = SharedString::from(format!("node-dt-{}", node.id));
            let del_id = SharedString::from(format!("node-del-{}", node.id));
            let node_main = node.clone();
            let node_mv = node.clone();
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
                    .when(self.selected_ids.contains(&node.id), |row| {
                        row.bg(cx.theme().primary.opacity(0.1))
                    })
                    .hover(|s| s.bg(cx.theme().accent))
                    .map(|row| {
                        if is_folder {
                            self.folder_drop_target(
                                row,
                                Some(node.id.clone()),
                                node.name.clone(),
                                cx,
                            )
                        } else {
                            row
                        }
                    })
                    .child(
                        div()
                            .w(px(28.0))
                            .flex_none()
                            .child(self.render_node_checkbox(node, cx)),
                    )
                    .child(
                        h_flex()
                            .id(SharedString::from(format!("node-main-{}", node.id)))
                            .debug_selector(|| format!("drag-{}", node.id))
                            .on_drag(self.dragged_with(node, &selected), new_drag_preview)
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                                this.click_node(&node_main, event.modifiers(), window, cx);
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
                                    .debug_selector(|| format!("modified-{}", node.id))
                                    .w(MODIFIED_WIDTH)
                                    .flex_none()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format_unix_timestamp(node.modified_at, locale)),
                            )
                            .child(
                                div()
                                    .w(SIZE_WIDTH)
                                    .flex_none()
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_color(cx.theme().muted_foreground)
                                    .child(size_text),
                            )
                            .child(
                                div()
                                    .w(TYPE_WIDTH)
                                    .flex_none()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(type_text),
                            ),
                    )
                    .child(
                        h_flex()
                            .w(ACTIONS_WIDTH)
                            .flex_none()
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
                                            this.open_in_drive(&node_drv);
                                        })),
                                )
                            })
                            .child(
                                Button::new(dl_id)
                                    .xsmall()
                                    .ghost()
                                    .disabled(!self.telegram_connected)
                                    .when(self.telegram_connected, |b| b.cursor_pointer())
                                    .icon(LucideIcon::Download)
                                    .tooltip(tr(cx, TextKey::ActionDownload))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.pick_download(vec![node_dl.clone()], window, cx);
                                    })),
                            )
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
                                Button::new(SharedString::from(format!("node-mv-{}", node.id)))
                                    .debug_selector(|| format!("move-{}", node.id))
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .icon(LucideIcon::FolderInput)
                                    .tooltip(tr(cx, TextKey::ActionMoveTo))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_move_dialog(vec![node_mv.clone()], window, cx);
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
                                        this.open_delete_dialog(vec![node_del.clone()], window, cx);
                                    })),
                            ),
                    )
                    .context_menu(Self::node_menu(cx.entity().downgrade(), node.clone())),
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
