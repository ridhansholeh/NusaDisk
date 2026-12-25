//! Tampilan Sampah.

use nusadisk_shared::{current_locale, format_unix_timestamp};

use super::*;

impl ExplorerPanel {
    pub(super) fn render_trash_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
            let node_purge = item.node.clone();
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
                    .debug_selector(|| format!("trash-{}", item.node.id))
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
                                            node_purge.clone(),
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    )
                    .context_menu(Self::trash_menu(cx.entity().downgrade(), item.node.clone())),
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
