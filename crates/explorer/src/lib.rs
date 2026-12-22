//! Fitur Explorer untuk NusaDisk (toolbar, kategori, dan tampilan isi vault).
//!
//! Fase 0 menampilkan toolbar dan empty state terlokalisasi. Pada Fase 2,
//! crate ini diperluas dengan Folder `Tree`, `DataTable` virtual, Galeri
//! Thumbnail WebP terenkripsi, dan native file/folder picker (`rfd`).

use gpui_kit::{
    Context, IntoElement, ParentElement as _, Render, Styled as _, Window,
    assets::IconName as LucideIcon,
    component::{
        ActiveTheme as _, Icon, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        notification::Notification,
        v_flex,
    },
    div,
};
use nusadisk_shared::{ExplorerFilter, TextKey, tr};

/// Panel utama Explorer yang dimiliki sebagai `Entity<ExplorerPanel>`.
pub struct ExplorerPanel {
    filter: ExplorerFilter,
}

impl ExplorerPanel {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self {
            filter: ExplorerFilter::All,
        }
    }

    pub fn filter(&self) -> ExplorerFilter {
        self.filter
    }

    pub fn set_filter(&mut self, filter: ExplorerFilter, cx: &mut Context<Self>) {
        if self.filter != filter {
            self.filter = filter;
            cx.notify();
        }
    }

    fn filter_icon(filter: ExplorerFilter) -> LucideIcon {
        match filter {
            ExplorerFilter::All => LucideIcon::FolderOpen,
            ExplorerFilter::Photos => LucideIcon::Image,
            ExplorerFilter::Videos => LucideIcon::Video,
            ExplorerFilter::IsoArchives => LucideIcon::Archive,
        }
    }
}

impl Render for ExplorerPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = tr(cx, self.filter.label_key());
        let description = tr(cx, self.filter.description_key());
        let phase_note = tr(cx, TextKey::ExplorerPhaseNote);
        let empty_title = tr(cx, TextKey::ExplorerEmptyTitle);
        let empty_body = tr(cx, TextKey::ExplorerEmptyBody);
        let upload_files_label = tr(cx, TextKey::ActionUploadFiles);
        let upload_folder_label = tr(cx, TextKey::ActionUploadFolder);
        let notif_title = tr(cx, TextKey::NotificationPhaseOneTitle);
        let notif_body = tr(cx, TextKey::NotificationPhaseOneBody);

        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(cx.theme().background)
            .child(
                h_flex()
                    .w_full()
                    .px_4()
                    .py_3()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        v_flex()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        Icon::new(Self::filter_icon(self.filter))
                                            .small()
                                            .text_color(cx.theme().primary),
                                    )
                                    .child(
                                        div()
                                            .text_base()
                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                            .text_color(cx.theme().foreground)
                                            .child(title),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(description),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("explorer-upload-files")
                                    .small()
                                    .primary()
                                    .icon(LucideIcon::Upload)
                                    .label(upload_files_label)
                                    .on_click(move |_, window, cx| {
                                        window.push_notification(
                                            Notification::info(notif_body).title(notif_title),
                                            cx,
                                        );
                                    }),
                            )
                            .child(
                                Button::new("explorer-upload-folder")
                                    .small()
                                    .icon(LucideIcon::FolderPlus)
                                    .label(upload_folder_label)
                                    .on_click(move |_, window, cx| {
                                        window.push_notification(
                                            Notification::info(notif_body).title(notif_title),
                                            cx,
                                        );
                                    }),
                            ),
                    ),
            )
            .child(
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
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child(empty_title),
                    )
                    .child(
                        div()
                            .max_w(gpui_kit::px(460.0))
                            .text_sm()
                            .text_center()
                            .text_color(cx.theme().muted_foreground)
                            .child(empty_body),
                    )
                    .child(
                        div()
                            .px_3()
                            .py_1()
                            .rounded(cx.theme().radius_full())
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().accent)
                            .text_xs()
                            .text_color(cx.theme().accent_foreground)
                            .child(phase_note),
                    ),
            )
    }
}
