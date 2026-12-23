//! Fitur Transfer Queue untuk NusaDisk.
//!
//! Menampilkan antrean upload/download persisten (`transfer_jobs`) lengkap
//! dengan progress bar, status `FLOOD_WAIT`, kontrol jeda/lanjut/batal,
//! serta tombol bersihkan selesai.

use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::{
    Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Task, Window,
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
use nusadisk_shared::{TextKey, compute_eta_secs, current_locale, format_bytes, format_eta, tr};

type CommandSink = Rc<dyn Fn(EngineCommand)>;

/// Panel antrean transfer yang ditempatkan di bagian bawah workspace.
pub struct TransferPanel {
    jobs: Vec<TransferJobView>,
    send_command: CommandSink,
    _flood_tick_task: Option<Task<()>>,
}

impl TransferPanel {
    pub fn new(send_command: CommandSink, _cx: &mut Context<Self>) -> Self {
        Self {
            jobs: Vec::new(),
            send_command,
            _flood_tick_task: None,
        }
    }

    pub fn on_queue_updated(&mut self, jobs: Vec<TransferJobView>, cx: &mut Context<Self>) {
        let has_flood = jobs
            .iter()
            .any(|j| j.status == TransferStatus::WaitingFlood);
        self.jobs = jobs;
        if has_flood {
            if self._flood_tick_task.is_none() {
                self._flood_tick_task = Some(cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor().timer(Duration::from_secs(1)).await;
                        let keep = this.update(cx, |panel, cx| {
                            let still_waiting = panel
                                .jobs
                                .iter()
                                .any(|j| j.status == TransferStatus::WaitingFlood);
                            if still_waiting {
                                cx.notify();
                            } else {
                                panel._flood_tick_task = None;
                            }
                            still_waiting
                        });
                        if !matches!(keep, Ok(true)) {
                            break;
                        }
                    }
                }));
            }
        } else {
            self._flood_tick_task = None;
        }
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
        let locale = current_locale(cx);
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
            .unwrap_or(0);

        let summary = summarize_jobs(&self.jobs);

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
                    (TransferStatus::WaitingFlood, msg_opt) => {
                        if let Some(rem) = remaining_flood_wait_secs(job, now_unix) {
                            if rem >= 60 {
                                format!("FLOOD_WAIT {}", format_eta(rem, locale))
                            } else {
                                format!("FLOOD_WAIT {rem}s")
                            }
                        } else {
                            msg_opt
                                .unwrap_or_else(|| {
                                    Self::status_label(TransferStatus::WaitingFlood, cx)
                                })
                                .to_owned()
                        }
                    }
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
                let eta_text = if job.status == TransferStatus::Running {
                    compute_eta_secs(job.bytes_done, job.bytes_total, job.speed_bps)
                        .map(|secs| format!("~{}", format_eta(secs, locale)))
                        .unwrap_or_else(|| "—".to_owned())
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
                                .w(px(72.0))
                                .text_xs()
                                .text_right()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_color(cx.theme().muted_foreground)
                                .child(eta_text),
                        )
                        .child(
                            div()
                                .w(px(124.0))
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
                            .when(summary.active_count > 0, |this| {
                                let label = if summary.total_speed_bps > 0 {
                                    let eta_opt = compute_eta_secs(
                                        0,
                                        summary.total_remaining_bytes,
                                        summary.total_speed_bps,
                                    );
                                    if let Some(secs) = eta_opt {
                                        format!(
                                            "({} {} · {}/s · ~{})",
                                            summary.active_count,
                                            tr(cx, TextKey::TransferSummaryActive),
                                            format_bytes(summary.total_speed_bps),
                                            format_eta(secs, locale)
                                        )
                                    } else {
                                        format!(
                                            "({} {} · {}/s)",
                                            summary.active_count,
                                            tr(cx, TextKey::TransferSummaryActive),
                                            format_bytes(summary.total_speed_bps)
                                        )
                                    }
                                } else {
                                    format!(
                                        "({} {})",
                                        summary.active_count,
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
                    .child(h_flex().gap_3().when(summary.has_finished, |this| {
                        this.child(
                            Button::new("tx-clear-finished")
                                .xsmall()
                                .ghost()
                                .cursor_pointer()
                                .label(tr(cx, TextKey::ActionClearFinished))
                                .on_click(cx.listener(|this, _, _, _| {
                                    (this.send_command)(EngineCommand::ClearFinishedTransfers);
                                })),
                        )
                    })),
            )
            .child(content)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TransferSummary {
    active_count: usize,
    total_speed_bps: u64,
    total_remaining_bytes: u64,
    has_finished: bool,
}

fn summarize_jobs(jobs: &[TransferJobView]) -> TransferSummary {
    let is_active = |status: TransferStatus| {
        matches!(
            status,
            TransferStatus::Queued | TransferStatus::Running | TransferStatus::WaitingFlood
        )
    };
    let active_count = jobs.iter().filter(|j| is_active(j.status)).count();
    let total_speed_bps = jobs
        .iter()
        .filter(|j| j.status == TransferStatus::Running)
        .map(|j| j.speed_bps)
        .sum();
    let total_remaining_bytes = jobs
        .iter()
        .filter(|j| is_active(j.status))
        .map(|j| j.bytes_total.saturating_sub(j.bytes_done))
        .sum();
    let has_finished = jobs.iter().any(|j| {
        matches!(
            j.status,
            TransferStatus::Completed | TransferStatus::Cancelled | TransferStatus::Failed
        )
    });
    TransferSummary {
        active_count,
        total_speed_bps,
        total_remaining_bytes,
        has_finished,
    }
}

fn parse_flood_wait_total_secs(job: &TransferJobView) -> Option<u64> {
    if let Some(secs) = job.flood_wait_secs {
        return Some(secs);
    }
    let msg = job.error_message.as_deref()?;
    msg.strip_prefix("FLOOD_WAIT ")?
        .strip_suffix('s')?
        .trim()
        .parse::<u64>()
        .ok()
}

fn remaining_flood_wait_secs(job: &TransferJobView, now_unix: i64) -> Option<u64> {
    let total = parse_flood_wait_total_secs(job)?;
    let elapsed = now_unix.saturating_sub(job.updated_at).max(0) as u64;
    Some(total.saturating_sub(elapsed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_job(id: &str, status: TransferStatus, speed_bps: u64) -> TransferJobView {
        TransferJobView {
            id: id.to_owned(),
            direction: TransferDirection::Upload,
            name: format!("{id}.bin"),
            status,
            bytes_total: 1000,
            bytes_done: 500,
            speed_bps,
            flood_wait_secs: None,
            error_message: None,
            updated_at: 0,
        }
    }

    #[test]
    fn summarizes_active_speed_and_finished_jobs() {
        let empty: Vec<TransferJobView> = Vec::new();
        assert_eq!(
            summarize_jobs(&empty),
            TransferSummary {
                active_count: 0,
                total_speed_bps: 0,
                total_remaining_bytes: 0,
                has_finished: false,
            }
        );

        let jobs = vec![
            sample_job("a", TransferStatus::Running, 2_000_000),
            sample_job("b", TransferStatus::Running, 1_500_000),
            sample_job("c", TransferStatus::Queued, 500_000),
            sample_job("d", TransferStatus::Paused, 900_000),
            sample_job("e", TransferStatus::Completed, 0),
        ];
        assert_eq!(
            summarize_jobs(&jobs),
            TransferSummary {
                active_count: 3,
                total_speed_bps: 3_500_000,
                total_remaining_bytes: 1500,
                has_finished: true,
            }
        );
    }

    #[test]
    fn parses_and_counts_down_flood_wait_remaining_seconds() {
        let mut job = sample_job("f", TransferStatus::WaitingFlood, 0);
        job.updated_at = 1_000;
        job.error_message = Some("FLOOD_WAIT 90s".to_owned());
        assert_eq!(remaining_flood_wait_secs(&job, 1_000), Some(90));
        assert_eq!(remaining_flood_wait_secs(&job, 1_025), Some(65));
        assert_eq!(remaining_flood_wait_secs(&job, 1_200), Some(0));

        job.flood_wait_secs = Some(15);
        assert_eq!(remaining_flood_wait_secs(&job, 1_005), Some(10));
    }
}
