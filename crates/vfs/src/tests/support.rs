//! Vault dan Telegram tiruan untuk tes yang memasang drive sungguhan.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use nusadisk_core::db::{TransferDirection, TransferStatus, VaultDb};
use nusadisk_core::staging::{ClaimOutcome, upload_staged_file};
use nusadisk_core::telegram::{MockBlobTransport, TelegramChannelInfo};
use nusadisk_core::vault::VaultState;
use nusadisk_core::{EngineCommand, EngineEvent, EngineHandle, VaultReadHandle};

/// Vault terbuka dengan Telegram tiruan.
pub(crate) fn open_vault(dir: &Path) -> (EngineHandle, Arc<MockBlobTransport>) {
    let engine = EngineHandle::start_with_data_dir(dir.to_owned()).unwrap();
    let events = engine.events();
    engine
        .send(EngineCommand::InitializeVault {
            passphrase: "hanya-untuk-tes".to_owned(),
            channel: Some(TelegramChannelInfo {
                channel_id: 7,
                access_hash: 1,
                title: "Uji".to_owned(),
            }),
        })
        .unwrap();
    while !matches!(
        events.recv_blocking().unwrap(),
        EngineEvent::VaultStateChanged(VaultState::Unlocked { .. })
    ) {}
    let telegram = Arc::new(MockBlobTransport::new());
    while engine.read_handle().session().is_none() {
        std::thread::sleep(Duration::from_millis(10));
    }
    let session = engine.read_handle().session().unwrap();
    session.transport.set_fallback(Some(telegram.clone()));
    (engine, telegram)
}

/// Menggantikan worker engine: mengunggah semua yang ada di antrean.
pub(crate) async fn upload_queue(handle: &VaultReadHandle, telegram: &MockBlobTransport) {
    let db = VaultDb::open(handle.db_path()).unwrap();
    let session = handle.session().unwrap();
    for job in db.list_transfer_jobs(100).unwrap() {
        if job.status != TransferStatus::Queued {
            continue;
        }
        assert_eq!(job.direction, TransferDirection::Upload);
        let id = job.node_id.as_deref().unwrap();
        let claim = handle.staging().claim(&db, &session.root_key, id).unwrap();
        let ClaimOutcome::Ready(claim) = claim else {
            continue;
        };
        let set = |status| {
            let (done, total) = (job.bytes_done, job.bytes_total);
            db.update_transfer_job(&job.id, status, done, total, None, None, 1)
                .unwrap();
        };
        set(TransferStatus::Running);
        let done = upload_staged_file(
            handle.db_path(),
            handle.staging(),
            telegram,
            &session.root_key,
            session.channel.as_ref().unwrap(),
            &claim,
            1,
            Arc::new(|_| {}),
            Arc::new(|| false),
        )
        .await;
        set(if done.is_ok() {
            TransferStatus::Completed
        } else {
            TransferStatus::Failed
        });
    }
}

pub(crate) fn db_jobs(handle: &VaultReadHandle) -> Vec<nusadisk_core::db::TransferJobRecord> {
    let db = VaultDb::open(handle.db_path()).unwrap();
    db.list_transfer_jobs(100).unwrap()
}

pub(crate) fn pause(handle: &VaultReadHandle, id: &str) {
    let db = VaultDb::open(handle.db_path()).unwrap();
    db.update_transfer_job(id, TransferStatus::Paused, 0, 0, None, None, 1)
        .unwrap();
}

pub(crate) fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    for _ in 0..1200 {
        if ready() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("tidak terjadi: {what}");
}
