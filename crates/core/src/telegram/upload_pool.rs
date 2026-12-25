//! Koneksi unggah paralel dan percobaan ulang tiap part.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use grammers_client::Client;
use grammers_mtproto::{mtp, transport as mtp_transport};
use grammers_mtsender::{InvocationError, Sender, ServerAddr};
use grammers_tl_types as tl;
use tokio::sync::Mutex as AsyncMutex;

use crate::vault::{MAX_UPLOAD_CONNECTIONS, MIN_UPLOAD_CONNECTIONS};

use super::*;

type RawUploadSender = Sender<mtp_transport::Abridged, mtp::Encrypted>;
const RAW_UPLOAD_IDLE_TIMEOUT: Duration = Duration::from_secs(45);

struct UploadSlot {
    sender: Option<RawUploadSender>,
    last_used: Instant,
}

/// Pool koneksi TCP MTProto khusus upload (`SaveBigFilePart` / `SaveFilePart`)
/// dengan `compression_threshold(None)` agar ciphertext entropi penuh tidak
/// dibebani kompresi Gzip level 9 yang sia-sia.
pub(super) struct RawUploadPool {
    api_id: i32,
    session: Arc<DpapiSession>,
    desired_connections: AtomicUsize,
    slots: Vec<Arc<AsyncMutex<UploadSlot>>>,
    next_slot: AtomicUsize,
}

impl RawUploadPool {
    pub(super) fn new(api_id: i32, session: Arc<DpapiSession>, initial_connections: usize) -> Self {
        let clamped = initial_connections.clamp(MIN_UPLOAD_CONNECTIONS, MAX_UPLOAD_CONNECTIONS);
        let slots = (0..MAX_UPLOAD_CONNECTIONS)
            .map(|_| {
                Arc::new(AsyncMutex::new(UploadSlot {
                    sender: None,
                    last_used: Instant::now(),
                }))
            })
            .collect();
        Self {
            api_id,
            session,
            desired_connections: AtomicUsize::new(clamped),
            slots,
            next_slot: AtomicUsize::new(0),
        }
    }

    pub(super) fn set_connections(&self, count: usize) {
        let clamped = count.clamp(MIN_UPLOAD_CONNECTIONS, MAX_UPLOAD_CONNECTIONS);
        self.desired_connections.store(clamped, Ordering::Release);
    }

    pub(super) fn connection_count(&self) -> usize {
        self.desired_connections
            .load(Ordering::Acquire)
            .clamp(MIN_UPLOAD_CONNECTIONS, MAX_UPLOAD_CONNECTIONS)
    }

    fn home_dc_endpoint(&self) -> Option<(SocketAddr, [u8; 256])> {
        let state = self.session.lock_state().ok()?;
        let dc = state.dc_options.get(&state.home_dc)?;
        if dc.ipv4.port() == 0 {
            return None;
        }
        let auth_key = dc.auth_key?;
        Some((SocketAddr::V4(dc.ipv4), auth_key))
    }

    async fn connect_sender(&self) -> Result<RawUploadSender, InvocationError> {
        let (address, auth_key) = self.home_dc_endpoint().ok_or(InvocationError::Dropped(
            "missing home DC auth key for raw upload",
        ))?;
        let mtp = mtp::Encrypted::build()
            .compression_threshold(None)
            .finish(auth_key);
        let mut sender = Sender::connect(
            mtp_transport::Abridged::new(),
            mtp,
            ServerAddr::Tcp { address },
        )
        .await
        .map_err(InvocationError::Io)?;
        let params = nusadisk_connection_params();
        let init = tl::functions::InvokeWithLayer {
            layer: tl::LAYER,
            query: tl::functions::InitConnection {
                api_id: self.api_id,
                device_model: params.device_model,
                system_version: params.system_version,
                app_version: params.app_version,
                system_lang_code: params.system_lang_code,
                lang_pack: String::new(),
                lang_code: params.lang_code,
                proxy: None,
                params: None,
                query: tl::functions::help::GetConfig {},
            },
        };
        let _ = sender.invoke(&init).await?;
        Ok(sender)
    }

    async fn acquire_slot(&self) -> tokio::sync::OwnedMutexGuard<UploadSlot> {
        let active = self.connection_count();
        let start = self.next_slot.fetch_add(1, Ordering::Relaxed) % active;
        for offset in 0..active {
            let idx = (start + offset) % active;
            if let Ok(guard) = Arc::clone(&self.slots[idx]).try_lock_owned() {
                return guard;
            }
        }
        Arc::clone(&self.slots[start]).lock_owned().await
    }

    async fn invoke_part<R: tl::RemoteCall>(&self, req: &R) -> Result<R::Return, InvocationError> {
        let mut slot = self.acquire_slot().await;
        if slot.sender.is_some()
            && slot.last_used.elapsed() >= RAW_UPLOAD_IDLE_TIMEOUT
            && let Some(mut old) = slot.sender.take()
        {
            let _ = old.disconnect().await;
        }
        if slot.sender.is_none() {
            let fresh = self.connect_sender().await?;
            slot.sender = Some(fresh);
        }
        let res = slot
            .sender
            .as_mut()
            .expect("upload sender initialized")
            .invoke(req)
            .await;
        match res {
            Ok(val) => {
                slot.last_used = Instant::now();
                Ok(val)
            }
            Err(err) => {
                if !matches!(err, InvocationError::Rpc(_))
                    && let Some(mut dead) = slot.sender.take()
                {
                    let _ = dead.disconnect().await;
                }
                Err(err)
            }
        }
    }

    pub(super) async fn shutdown(&self) {
        for slot in &self.slots {
            let mut guard = slot.lock().await;
            if let Some(mut sender) = guard.sender.take() {
                let _ = sender.disconnect().await;
            }
        }
    }
}

pub(super) async fn sleep_interruptible(
    seconds: u64,
    abort_cb: &Arc<dyn Fn() -> bool + Send + Sync>,
) -> bool {
    let total_ms = seconds.saturating_mul(1000);
    let mut waited_ms = 0u64;
    while waited_ms < total_ms {
        if abort_cb() {
            return false;
        }
        let step = (total_ms - waited_ms).min(250);
        tokio::time::sleep(Duration::from_millis(step)).await;
        waited_ms = waited_ms.saturating_add(step);
    }
    !abort_cb()
}

/// Mengenali seluruh varian RPC error flood/slowmode Telegram (termasuk
/// `FLOOD_PREMIUM_WAIT` kode 420 yang sering muncul pada upload paralel).
pub(crate) fn extract_flood_wait_secs(rpc: &grammers_mtsender::RpcError) -> Option<u64> {
    if rpc.name == "FLOOD_WAIT"
        || rpc.name == "FLOOD_PREMIUM_WAIT"
        || rpc.name == "SLOWMODE_WAIT"
        || rpc.name.starts_with("FLOOD_WAIT")
        || (rpc.code == 420 && rpc.name.contains("FLOOD"))
    {
        Some(u64::from(rpc.value.unwrap_or(1)).max(1))
    } else {
        None
    }
}

pub(super) async fn invoke_upload_part_with_retry<R, F>(
    upload_pool: &RawUploadPool,
    client: &Client,
    make_req: F,
    part_idx: i32,
    abort_cb: &Arc<dyn Fn() -> bool + Send + Sync>,
) -> Result<(), TelegramError>
where
    R: tl::RemoteCall<Return = bool>,
    F: Fn() -> R,
{
    const PART_RETRY_BACKOFF_MS: [u64; 3] = [500, 1500, 3000];
    const MAX_FLOOD_RETRIES: usize = 12;
    let mut attempt = 0usize;
    let mut flood_retries = 0usize;
    let mut last_err;

    loop {
        if abort_cb() {
            return Err(TelegramError::Cancelled);
        }
        let req = make_req();
        let use_raw_pool =
            upload_pool.home_dc_endpoint().is_some() && attempt < PART_RETRY_BACKOFF_MS.len();
        let outcome = if use_raw_pool {
            upload_pool.invoke_part(&req).await
        } else {
            client.invoke(&req).await
        };
        match outcome {
            Ok(true) => return Ok(()),
            Ok(false) => {
                last_err = Some(TelegramError::Transport(
                    "server rejected uploaded file part".to_owned(),
                ));
            }
            Err(InvocationError::Rpc(ref rpc)) => {
                if let Some(wait) = extract_flood_wait_secs(rpc) {
                    if wait > 30 || flood_retries >= MAX_FLOOD_RETRIES {
                        return Err(TelegramError::FloodWait { seconds: wait });
                    }
                    flood_retries += 1;
                    warn!(
                        part = part_idx,
                        rpc = %rpc.name,
                        wait,
                        flood_retries,
                        "upload part hit flood wait; sleeping"
                    );
                    if !sleep_interruptible(wait.saturating_add(1), abort_cb).await {
                        return Err(TelegramError::Cancelled);
                    }
                    continue;
                }
                let mapped = map_invocation_error(InvocationError::Rpc(rpc.clone()));
                let retryable = is_transient_upload_error(&mapped.to_string());
                last_err = Some(mapped);
                if !retryable {
                    break;
                }
            }
            Err(err) => {
                let mapped = map_invocation_error(err);
                let retryable = is_transient_upload_error(&mapped.to_string());
                last_err = Some(mapped);
                if !retryable {
                    break;
                }
            }
        }
        if let Some(&backoff_ms) = PART_RETRY_BACKOFF_MS.get(attempt) {
            attempt += 1;
            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
        } else {
            break;
        }
    }

    Err(last_err
        .unwrap_or_else(|| TelegramError::Transport(format!("upload part {part_idx} failed"))))
}

pub(super) fn is_transient_upload_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("read 0 bytes")
        || lower.contains("connection reset")
        || lower.contains("connection aborted")
        || lower.contains("broken pipe")
        || lower.contains("timed out")
        || lower.contains("dropped")
        || lower.contains("io failed")
        || lower.contains("unexpected eof")
        || lower.contains("eof")
        || lower.contains("bad status")
        || lower.contains("429")
        || lower.contains("missing home dc")
}
