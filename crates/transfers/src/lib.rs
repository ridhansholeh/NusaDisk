//! Fitur Transfer Queue untuk NusaDisk.
//!
//! Menampilkan antrean upload/download persisten (`transfer_jobs`) lengkap
//! dengan progress bar, status `FLOOD_WAIT`, kontrol jeda/lanjut/batal,
//! tombol bersihkan selesai, serta feedback live ping Tokio ↔ GPUI.

use std::rc::Rc;

use gpui_kit::{
    Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Window,
    assets::IconName as LucideIcon,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        progress::Progress,
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px,
};
use nusadisk_core::{
    EngineCommand,
    db::{TransferDirection, TransferStatus},
    transfer::TransferJobView,
};
use nusadisk_shared::{TextKey, format_bytes, tr};

type CommandSink = Rc<dyn Fn(EngineCommand)>;

/// Panel antrean transfer yang ditempatkan di bagian bawah workspace.
pub struct TransferPanel {
    last_pong: Option<(u64, u64)>,
    jobs: Vec<TransferJobView>,
    send_command: CommandSink,
}

impl TransferPanel {
    pub fn new(send_command: CommandSink, _cx: &mut Context<Self>) -> Self {
        Self {
            last_pong: None,
            jobs: Vec::new(),
            send_command,
        }
    }

    pub fn record_pong(&mut self, seq: u64, uptime_ms: u64, cx: &mut Context<Self>) {
        self.last_pong = Some((seq, uptime_ms));
        cx.notify();
    }

    pub fn on_queue_updated(&mut self, jobs: Vec<TransferJobView>, cx: &mut Context<Self>) {
        self.jobs = jobs;
        cx.notify();
    }

    fn status_label(status: TransferStatus, cx: &gpui_kit::App) -> &'static str {
        match status {
            TransferStatus::Queued => tr(cx, TextKey::TransferStatusQueued),
            TransferStatus::Running => tr(cx, TextKey::TransferStatusRunning),
            TransferStatus::Paused => tr(cx, TextKey::TransferStatusPaused),
            TransferStatus::WaitingFlood => tr(cx, TextKey::TransferStatusFloodWait),
            TransferStatus::Completed => tr(cx, TextKey::TransferStatusCompleted),
            TransferStatus::Failed => tr(cx, TextKey::TransferStatusFailed),
            TransferStatus::Cancelled => tr(cx, TextKey::TransferStatusCancelled),
        }
    }
}

impl Render for TransferPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = tr(cx, TextKey::TransferQueueTitle);
        let empty = tr(cx, TextKey::TransferQueueEmpty);
        let waiting = tr(cx, TextKey::TransferPingWaiting);

        let active_count = self
            .jobs
            .iter()
            .filter(|j| {
                matches!(
                    j.status,
                    TransferStatus::Queued | TransferStatus::Running | TransferStatus::WaitingFlood
                )
            })
            .count();
        let total_speed_bps: u64 = self
            .jobs
            .iter()
            .filter(|j| j.status == TransferStatus::Running)
            .map(|j| j.speed_bps)
            .sum();
        let has_finished = self.jobs.iter().any(|j| {
            matches!(
                j.status,
                TransferStatus::Completed | TransferStatus::Cancelled | TransferStatus::Failed
            )
        });

        let bridge_feedback = match self.last_pong {
            Some((seq, uptime_ms)) => format!("Pong #{seq} · {uptime_ms} ms"),
            None => waiting.to_string(),
        };

        let content = if self.jobs.is_empty() {
            div()
                .flex_1()
                .flex()
                .items_center()
                .px_4()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(empty)
                .into_any_element()
        } else {
            let mut rows = v_flex().w_full();
            for job in &self.jobs {
                let percent = if job.bytes_total == 0 {
                    if job.status == TransferStatus::Completed {
                        100.0
                    } else {
                        0.0
                    }
                } else {
                    ((job.bytes_done as f64 / job.bytes_total as f64) * 100.0) as f32
                };

                let badge_color = match job.status {
                    TransferStatus::Completed => cx.theme().success,
                    TransferStatus::Failed => cx.theme().danger,
                    TransferStatus::WaitingFlood => cx.theme().warning,
                    TransferStatus::Running => cx.theme().primary,
                    _ => cx.theme().muted_foreground,
                };
                let status_text = match (job.status, job.error_message.as_deref()) {
                    (TransferStatus::WaitingFlood, Some(msg)) => msg.to_owned(),
                    (TransferStatus::Failed, Some(msg)) => {
                        format!("{}: {msg}", Self::status_label(TransferStatus::Failed, cx))
                    }
                    (status, _) => Self::status_label(status, cx).to_owned(),
                };
                let dir_icon = match job.direction {
                    TransferDirection::Upload => LucideIcon::Upload,
                    TransferDirection::Download => LucideIcon::Download,
                };

                let can_pause = matches!(
                    job.status,
                    TransferStatus::Queued | TransferStatus::Running | TransferStatus::WaitingFlood
                );
                let can_resume =
                    matches!(job.status, TransferStatus::Paused | TransferStatus::Failed);
                let can_cancel = !matches!(
                    job.status,
                    TransferStatus::Completed | TransferStatus::Cancelled
                );

                let id_pause = job.id.clone();
                let id_resume = job.id.clone();
                let id_cancel = job.id.clone();

                let size_summary = format!(
                    "{} / {}",
                    format_bytes(job.bytes_done),
                    format_bytes(job.bytes_total)
                );
                let speed_text = if job.status == TransferStatus::Running && job.speed_bps > 0 {
                    format!("{}/s", format_bytes(job.speed_bps))
                } else {
                    "—".to_owned()
                };

                rows = rows.child(
                    h_flex()
                        .id(SharedString::from(format!("tx-row-{}", job.id)))
                        .w_full()
                        .px_4()
                        .py_1p5()
                        .gap_3()
                        .items_center()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(Icon::new(dir_icon).xsmall().text_color(cx.theme().primary))
                        .child(
                            div()
                                .w(px(190.0))
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().foreground)
                                .truncate()
                                .child(job.name.clone()),
                        )
                        .child(
                            div().flex_1().min_w(px(100.0)).child(
                                Progress::new(SharedString::from(format!("tx-prog-{}", job.id)))
                                    .value(percent)
                                    .loading(
                                        job.status == TransferStatus::Running && percent == 0.0,
                                    ),
                            ),
                        )
                        .child(
                            div()
                                .w(px(130.0))
                                .text_xs()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_color(cx.theme().muted_foreground)
                                .child(size_summary),
                        )
                        .child(
                            div()
                                .w(px(88.0))
                                .text_xs()
                                .text_right()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_color(
                                    if job.status == TransferStatus::Running && job.speed_bps > 0 {
                                        cx.theme().primary
                                    } else {
                                        cx.theme().muted_foreground
                                    },
                                )
                                .child(speed_text),
                        )
                        .child(
                            div()
                                .w(px(110.0))
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(badge_color)
                                .truncate()
                                .child(status_text),
                        )
                        .child(
                            h_flex()
                                .w(px(76.0))
                                .gap_1()
                                .justify_end()
                                .when(can_pause, |this| {
                                    this.child(
                                        Button::new(SharedString::from(format!(
                                            "tx-pause-{}",
                                            job.id
                                        )))
                                        .xsmall()
                                        .ghost()
                                        .cursor_pointer()
                                        .icon(LucideIcon::Pause)
                                        .tooltip(tr(cx, TextKey::ActionPause))
                                        .on_click(
                                            cx.listener(move |this, _, _, _| {
                                                (this.send_command)(EngineCommand::PauseTransfer {
                                                    job_id: id_pause.clone(),
                                                });
                                            }),
                                        ),
                                    )
                                })
                                .when(can_resume, |this| {
                                    this.child(
                                        Button::new(SharedString::from(format!(
                                            "tx-resume-{}",
                                            job.id
                                        )))
                                        .xsmall()
                                        .ghost()
                                        .cursor_pointer()
                                        .icon(LucideIcon::Play)
                                        .tooltip(tr(cx, TextKey::ActionResume))
                                        .on_click(
                                            cx.listener(move |this, _, _, _| {
                                                (this.send_command)(
                                                    EngineCommand::ResumeTransfer {
                                                        job_id: id_resume.clone(),
                                                    },
                                                );
                                            }),
                                        ),
                                    )
                                })
                                .when(can_cancel, |this| {
                                    this.child(
                                        Button::new(SharedString::from(format!(
                                            "tx-cancel-{}",
                                            job.id
                                        )))
                                        .xsmall()
                                        .ghost()
                                        .cursor_pointer()
                                        .icon(LucideIcon::X)
                                        .tooltip(tr(cx, TextKey::ActionCancelTransfer))
                                        .on_click(
                                            cx.listener(move |this, _, _, _| {
                                                (this.send_command)(
                                                    EngineCommand::CancelTransfer {
                                                        job_id: id_cancel.clone(),
                                                    },
                                                );
                                            }),
                                        ),
                                    )
                                }),
                        ),
                );
            }

            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scrollbar()
                .child(rows)
                .into_any_element()
        };

        v_flex()
            .size_full()
            .min_h_0()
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
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(cx.theme().foreground)
                                    .child(title),
                            )
                            .when(active_count > 0, |this| {
                                let label = if total_speed_bps > 0 {
                                    format!(
                                        "({active_count} {} · {}/s)",
                                        tr(cx, TextKey::TransferSummaryActive),
                                        format_bytes(total_speed_bps)
                                    )
                                } else {
                                    format!(
                                        "({active_count} {})",
                                        tr(cx, TextKey::TransferSummaryActive)
                                    )
                                };
                                this.child(
                                    div()
                                        .text_xs()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_color(cx.theme().primary)
                                        .child(label),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_3()
                            .when(has_finished, |this| {
                                this.child(
                                    Button::new("tx-clear-finished")
                                        .xsmall()
                                        .ghost()
                                        .cursor_pointer()
                                        .label(tr(cx, TextKey::ActionClearFinished))
                                        .on_click(cx.listener(|this, _, _, _| {
                                            (this.send_command)(
                                                EngineCommand::ClearFinishedTransfers,
                                            );
                                        })),
                                )
                            })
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
                    ),
            )
            .child(content)
    }
}
