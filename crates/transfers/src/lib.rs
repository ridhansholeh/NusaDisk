//! Fitur Transfer Queue untuk NusaDisk.
//!
//! Fase 0 menampilkan header antrean, pesan kosong terlokalisasi, dan bukti
//! komunikasi langsung (live ping-pong) antara UI GPUI dan background Tokio
//! engine di `nusadisk-core`.

use gpui_kit::{
    Context, IntoElement, ParentElement as _, Render, Styled as _, Window,
    assets::IconName as LucideIcon,
    component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex},
    div, px,
};
use nusadisk_shared::{TextKey, tr};

/// Panel antrean transfer yang ditempatkan di bagian bawah workspace.
pub struct TransferPanel {
    last_pong: Option<(u64, u64)>,
}

impl TransferPanel {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self { last_pong: None }
    }

    pub fn record_pong(&mut self, seq: u64, uptime_ms: u64, cx: &mut Context<Self>) {
        self.last_pong = Some((seq, uptime_ms));
        cx.notify();
    }
}

impl Render for TransferPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = tr(cx, TextKey::TransferQueueTitle);
        let empty = tr(cx, TextKey::TransferQueueEmpty);
        let waiting = tr(cx, TextKey::TransferPingWaiting);

        let bridge_feedback = match self.last_pong {
            Some((seq, uptime_ms)) => format!("Pong #{seq} · uptime {uptime_ms} ms"),
            None => waiting.to_string(),
        };

        v_flex()
            .w_full()
            .h(px(124.0))
            .flex_shrink_0()
            .border_t_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().sidebar)
            .child(
                h_flex()
                    .w_full()
                    .px_4()
                    .py_2()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Icon::new(LucideIcon::Activity)
                                    .small()
                                    .text_color(cx.theme().primary),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(cx.theme().foreground)
                                    .child(title),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(if self.last_pong.is_some() {
                                cx.theme().primary
                            } else {
                                cx.theme().muted_foreground
                            })
                            .child(bridge_feedback),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .px_4()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(empty),
            )
    }
}
