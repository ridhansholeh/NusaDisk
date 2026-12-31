//! Isi dialog "Riwayat Versi" untuk satu file.

use nusadisk_shared::{current_locale, format_unix_timestamp};

use super::*;

pub(crate) struct VersionList {
    panel: WeakEntity<ExplorerPanel>,
    pub(crate) node: NodeRecord,
    /// `None` sampai mesin menjawab.
    versions: Option<Vec<NodeRecord>>,
}

impl VersionList {
    pub(crate) fn new(panel: WeakEntity<ExplorerPanel>, node: NodeRecord) -> Self {
        Self {
            panel,
            node,
            versions: None,
        }
    }

    pub(crate) fn set_versions(&mut self, versions: Vec<NodeRecord>, cx: &mut Context<Self>) {
        self.versions = Some(versions);
        cx.notify();
    }

    fn render_row(&self, node: &NodeRecord, cx: &Context<Self>) -> gpui_kit::Div {
        h_flex()
            .w_full()
            .h(px(40.0))
            .flex_none()
            .px_2()
            .gap_3()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_sm()
            .text_color(cx.theme().foreground)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(format_unix_timestamp(node.modified_at, current_locale(cx))),
            )
            .child(
                div()
                    .w(px(84.0))
                    .flex_none()
                    .text_xs()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_color(cx.theme().muted_foreground)
                    .child(format_bytes(node.size_bytes)),
            )
    }

    fn render_version(
        &self,
        version: &NodeRecord,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let online = self
            .panel
            .upgrade()
            .is_some_and(|panel| panel.read(cx).telegram_connected);
        let (download, version_id) = (version.clone(), version.id.clone());
        self.render_row(version, cx).child(
            h_flex()
                .w(ACTIONS_WIDTH)
                .flex_none()
                .gap_1()
                .justify_end()
                .child(
                    Button::new(SharedString::from(format!("ver-dl-{}", version.id)))
                        .xsmall()
                        .ghost()
                        .disabled(!online)
                        .when(online, |b| b.cursor_pointer())
                        .icon(LucideIcon::Download)
                        .tooltip(tr(cx, TextKey::ActionDownload))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let nodes = vec![download.clone()];
                            let _ = this
                                .panel
                                .update(cx, |panel, cx| panel.pick_download(nodes, window, cx));
                        })),
                )
                .child(
                    Button::new(SharedString::from(format!("ver-restore-{}", version.id)))
                        .debug_selector(|| format!("restore-{}", version.id))
                        .xsmall()
                        .outline()
                        .cursor_pointer()
                        .icon(LucideIcon::Undo2)
                        .label(tr(cx, TextKey::ActionRestore))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let (node_id, version_id) = (this.node.id.clone(), version_id.clone());
                            let _ = this.panel.update(cx, |panel, _| {
                                (panel.send_command)(EngineCommand::RestoreVersion {
                                    node_id,
                                    version_id,
                                });
                            });
                            window.close_dialog(cx);
                        })),
                ),
        )
    }
}

const ACTIONS_WIDTH: Pixels = px(132.0);

impl Render for VersionList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.render_row(&self.node, cx).child(
            div()
                .w(ACTIONS_WIDTH)
                .flex_none()
                .text_xs()
                .text_right()
                .text_color(cx.theme().muted_foreground)
                .child(tr(cx, TextKey::VersionsCurrent)),
        );
        let versions = self.versions.as_deref().unwrap_or_default();
        let rows: Vec<_> = versions
            .iter()
            .map(|version| self.render_version(version, cx))
            .collect();
        let note = match &self.versions {
            None => None,
            Some(versions) if versions.is_empty() => Some(TextKey::VersionsEmpty),
            Some(_) => Some(TextKey::VersionsNote),
        };
        v_flex()
            .debug_selector(|| "version-list".to_owned())
            .gap_3()
            .py_2()
            .child(v_flex().child(current).children(rows))
            .children(note.map(|note| {
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr(cx, note))
            }))
    }
}
