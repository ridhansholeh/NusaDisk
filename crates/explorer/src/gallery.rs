//! Tampilan galeri.

use gpui_kit::{ClickEvent, img};

use nusadisk_shared::{current_locale, format_month};

use super::*;

impl ExplorerPanel {
    pub(super) fn render_gallery_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let selected: Rc<[NodeRecord]> = self.selected_nodes().into();
        let mut grid = h_flex().w_full().p_4().gap_3().flex_wrap().items_start();
        let by_month = self.gallery_sort.key == SortKey::Modified;
        let mut month = String::new();
        for node in &self.nodes {
            let is_folder = node.kind == NodeKind::Folder;
            if by_month && !is_folder {
                let next = format_month(node.modified_at, current_locale(cx));
                if next != month {
                    month.clone_from(&next);
                    // Selebar baris, jadi kartu berikutnya turun ke bawahnya.
                    grid = grid.child(
                        div()
                            .debug_selector(|| format!("month-{next}"))
                            .w_full()
                            .pt_1()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child(next),
                    );
                }
            }
            let card_id = SharedString::from(format!("gal-{}", node.id));
            let is_selected = self.selected_ids.contains(&node.id);
            let node_open = node.clone();
            let node_mv = node.clone();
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
                    .id(card_id.clone())
                    .group(card_id.clone())
                    .relative()
                    .w(px(164.0))
                    .gap_2()
                    .p_2()
                    .rounded(cx.theme().radius_lg)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().popover)
                    .when(is_selected, |card| {
                        card.border_color(cx.theme().primary)
                            .bg(cx.theme().primary.opacity(0.1))
                    })
                    .hover(|s| s.border_color(cx.theme().primary))
                    .map(|card| {
                        if is_folder {
                            self.folder_drop_target(
                                card,
                                Some(node.id.clone()),
                                node.name.clone(),
                                cx,
                            )
                        } else {
                            card
                        }
                    })
                    .child(
                        v_flex()
                            .id(SharedString::from(format!("gal-open-{}", node.id)))
                            .debug_selector(|| format!("drag-{}", node.id))
                            .on_drag(self.dragged_with(node, &selected), new_drag_preview)
                            .w_full()
                            .gap_2()
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                                this.click_node(&node_open, event.modifiers(), window, cx);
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
                        div()
                            .absolute()
                            .top(px(12.0))
                            .left(px(12.0))
                            .when(self.selected_ids.is_empty(), |corner| {
                                corner.invisible().group_hover(card_id, |s| s.visible())
                            })
                            // Kartu di bawahnya tidak boleh ikut terklik atau tertarik.
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(
                                self.render_node_checkbox(node, cx)
                                    .p_1()
                                    .rounded(cx.theme().radius)
                                    .bg(cx.theme().popover),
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
                                                this.open_in_drive(&node_drv);
                                            })),
                                        )
                                    })
                                    .child(
                                        Button::new(SharedString::from(format!("gdl-{}", node.id)))
                                            .xsmall()
                                            .ghost()
                                            .disabled(!self.telegram_connected)
                                            .when(self.telegram_connected, |b| b.cursor_pointer())
                                            .icon(LucideIcon::Download)
                                            .tooltip(tr(cx, TextKey::ActionDownload))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.pick_download(
                                                    vec![node_dl.clone()],
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!("gmv-{}", node.id)))
                                            .debug_selector(|| format!("move-{}", node.id))
                                            .xsmall()
                                            .ghost()
                                            .cursor_pointer()
                                            .icon(LucideIcon::FolderInput)
                                            .tooltip(tr(cx, TextKey::ActionMoveTo))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.open_move_dialog(
                                                    vec![node_mv.clone()],
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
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
                                                    vec![node_del.clone()],
                                                    window,
                                                    cx,
                                                );
                                            }),
                                        ),
                                    ),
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
            .child(grid)
    }
}
