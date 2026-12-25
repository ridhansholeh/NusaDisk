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
