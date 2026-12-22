//! NusaDisk core engine.
//!
//! Fase 0 menyediakan Runtime Tokio terisolasi (`EngineHandle`) dengan saluran
//! perintah dan event bertipe agar UI GPUI dapat berkomunikasi secara asinkron
//! tanpa memblokir render thread. Modul MTProto (`grammers`), kriptografi
//! `NDKB` v1, SQLite WAL, packfile, thumbnail WebP, dan DPAPI ditambahkan pada
//! Fase 1–3.

use std::thread::{self, JoinHandle};
use std::time::Instant;

use async_channel::{Receiver, Sender, bounded, unbounded};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{debug, info, warn};

/// Kapasitas default channel perintah dari UI ke engine.
const COMMAND_CHANNEL_CAPACITY: usize = 64;

/// Perintah yang dikirim dari antarmuka desktop ke engine background.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineCommand {
    /// Pemeriksaan hidup (liveness) untuk memverifikasi bridge Tokio ↔ GPUI.
    Ping { seq: u64 },
    /// Minta snapshot status engine terkini.
    QueryStatus,
    /// Hentikan loop engine secara rapi.
    Shutdown,
}

/// Snapshot status ringkas engine untuk ditampilkan di antarmuka.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineStatus {
    pub channel_connected: bool,
    pub active_bot_workers: usize,
    pub index_synced: bool,
    pub engine_ready: bool,
}

impl Default for EngineStatus {
    fn default() -> Self {
        Self {
            channel_connected: false,
            active_bot_workers: 0,
            index_synced: false,
            engine_ready: true,
        }
    }
}

/// Event yang dipancarkan oleh engine background ke antarmuka desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineEvent {
    /// Balasan atas [`EngineCommand::Ping`].
    Pong { seq: u64, uptime_ms: u64 },
    /// Balasan atas [`EngineCommand::QueryStatus`].
    Status(EngineStatus),
    /// Menandakan loop engine telah berhenti dengan rapi.
    ShutdownComplete,
}

/// Error yang dihasilkan saat berinteraksi dengan [`EngineHandle`].
#[derive(Debug, Error)]
pub enum EngineError {
    #[error("failed to spawn core Tokio runtime thread: {0}")]
    ThreadSpawn(#[source] std::io::Error),
    #[error("failed to initialize core Tokio runtime: {0}")]
    RuntimeInit(#[source] std::io::Error),
    #[error("core engine command channel is closed")]
    ChannelClosed,
}

/// Handle thread-safe ke background Tokio runtime milik NusaDisk.
///
/// Saat nilai ini di-drop, sinyal [`EngineCommand::Shutdown`] dikirim dan
/// thread background di-join agar tidak meninggalkan task yatim.
pub struct EngineHandle {
    command_tx: Sender<EngineCommand>,
    event_rx: Receiver<EngineEvent>,
    worker_thread: Option<JoinHandle<()>>,
}

impl EngineHandle {
    /// Menjalankan runtime Tokio multi-thread di thread khusus bernama
    /// `nusadisk-core-rt`.
    pub fn start() -> Result<Self, EngineError> {
        let (command_tx, command_rx) = bounded(COMMAND_CHANNEL_CAPACITY);
        let (event_tx, event_rx) = unbounded();

        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), std::io::Error>>(1);

        let worker_thread = thread::Builder::new()
            .name("nusadisk-core-rt".to_string())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return;
                    }
                };

                let _ = ready_tx.send(Ok(()));
                runtime.block_on(run_engine_loop(command_rx, event_tx));
            })
            .map_err(EngineError::ThreadSpawn)?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                command_tx,
                event_rx,
                worker_thread: Some(worker_thread),
            }),
            Ok(Err(err)) => {
                let _ = worker_thread.join();
                Err(EngineError::RuntimeInit(err))
            }
            Err(_) => {
                let _ = worker_thread.join();
                Err(EngineError::ChannelClosed)
            }
        }
    }

    /// Mengirim perintah ke background engine secara non-blocking.
    pub fn send(&self, command: EngineCommand) -> Result<(), EngineError> {
        self.command_tx
            .try_send(command)
            .map_err(|_| EngineError::ChannelClosed)
    }

    /// Mengembalikan clone receiver event untuk dikonsumsi oleh bridge UI.
    pub fn events(&self) -> Receiver<EngineEvent> {
        self.event_rx.clone()
    }

    /// Menghentikan background engine secara eksplisit dan menunggu thread selesai.
    pub fn shutdown(&mut self) {
        if let Some(handle) = self.worker_thread.take() {
            let _ = self.command_tx.try_send(EngineCommand::Shutdown);
            if handle.join().is_err() {
                warn!("core engine worker thread panicked during shutdown");
            }
        }
    }
}

impl Drop for EngineHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn run_engine_loop(command_rx: Receiver<EngineCommand>, event_tx: Sender<EngineEvent>) {
    let started_at = Instant::now();
    let status = EngineStatus::default();
    info!("nusadisk-core Tokio engine started");

    // Emit status awal segera setelah engine siap.
    let _ = event_tx.send(EngineEvent::Status(status.clone())).await;

    while let Ok(command) = command_rx.recv().await {
        match command {
            EngineCommand::Ping { seq } => {
                let uptime_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
                debug!(seq, uptime_ms, "core engine received ping");
                if event_tx
                    .send(EngineEvent::Pong { seq, uptime_ms })
                    .await
                    .is_err()
                {
                    break;
                }
            }
            EngineCommand::QueryStatus => {
                if event_tx
                    .send(EngineEvent::Status(status.clone()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            EngineCommand::Shutdown => {
                info!("nusadisk-core Tokio engine shutting down");
                let _ = event_tx.send(EngineEvent::ShutdownComplete).await;
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn ping_and_query_status_round_trip() {
        let mut engine = EngineHandle::start().expect("engine should start");
        let events = engine.events();

        // Status awal di-emit otomatis saat startup.
        let initial = events
            .recv_blocking()
            .expect("should receive initial status");
        assert_eq!(initial, EngineEvent::Status(EngineStatus::default()));

        engine
            .send(EngineCommand::Ping { seq: 42 })
            .expect("ping command should send");
        let pong = events.recv_blocking().expect("should receive pong");
        match pong {
            EngineEvent::Pong { seq, uptime_ms } => {
                assert_eq!(seq, 42);
                assert!(uptime_ms < Duration::from_secs(30).as_millis() as u64);
            }
            other => panic!("expected Pong event, got {other:?}"),
        }

        engine
            .send(EngineCommand::QueryStatus)
            .expect("query status should send");
        let queried = events.recv_blocking().expect("should receive status");
        assert!(matches!(queried, EngineEvent::Status(s) if s.engine_ready));

        engine.shutdown();
        let shutdown = events
            .recv_blocking()
            .expect("should receive shutdown complete");
        assert_eq!(shutdown, EngineEvent::ShutdownComplete);
    }
}
