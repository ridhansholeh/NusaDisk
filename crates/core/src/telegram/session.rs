//! Sesi MTProto yang tersimpan terenkripsi di disk.

use std::collections::HashMap;
use std::sync::Mutex;

use grammers_session::types::{DcOption, PeerInfo, UpdateState, UpdatesState};
use grammers_session::{BoxFuture as SessionBoxFuture, Session, SessionData};
use zeroize::Zeroizing;

use crate::security::{protect_secret, unprotect_secret};

use super::*;

const SESSION_DPAPI_ENTROPY: &[u8] = b"nusadisk-telegram-session-v1";

#[derive(Serialize, Deserialize)]
pub(super) struct SerializableSession {
    pub(super) home_dc: i32,
    pub(super) dc_options: HashMap<i32, DcOption>,
    peer_infos: HashMap<PeerId, PeerInfo>,
    updates_state: UpdatesState,
}

impl Default for SerializableSession {
    fn default() -> Self {
        let data = SessionData::default();
        Self {
            home_dc: data.home_dc,
            dc_options: data.dc_options,
            peer_infos: data.peer_infos,
            updates_state: data.updates_state,
        }
    }
}

#[derive(Debug)]
pub(super) struct DpapiSessionError(String);

impl fmt::Display for DpapiSessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DpapiSessionError {}

/// Implementasi `grammers_session::Session` in-memory yang dapat diekspor &
/// dipulihkan dalam bentuk terenkripsi Windows DPAPI.
pub(super) struct DpapiSession(Mutex<SerializableSession>);

impl DpapiSession {
    pub(super) fn new_empty() -> Self {
        Self(Mutex::new(SerializableSession::default()))
    }

    pub(super) fn load_or_default(path: &Path) -> Result<Self, TelegramError> {
        if !path.exists() {
            return Ok(Self(Mutex::new(SerializableSession::default())));
        }
        let encrypted = std::fs::read(path)?;
        let plaintext = unprotect_secret(&encrypted, Some(SESSION_DPAPI_ENTROPY))?;
        let parsed: SerializableSession = serde_json::from_slice(plaintext.as_slice())
            .map_err(|err| TelegramError::Transport(format!("corrupt session data: {err}")))?;
        Ok(Self(Mutex::new(parsed)))
    }

    pub(super) fn save_dpapi(&self, path: &Path) -> Result<(), TelegramError> {
        let json = {
            let guard = self
                .0
                .lock()
                .map_err(|_| TelegramError::Transport("session mutex poisoned".to_owned()))?;
            Zeroizing::new(
                serde_json::to_vec(&*guard)
                    .map_err(|err| TelegramError::Transport(err.to_string()))?,
            )
        };
        let encrypted = protect_secret(json.as_slice(), Some(SESSION_DPAPI_ENTROPY))?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp_path = path.with_extension("dpapi.tmp");
        std::fs::write(&tmp_path, encrypted)?;
        std::fs::rename(&tmp_path, path)?;
        Ok(())
    }

    pub(super) fn lock_state(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, SerializableSession>, DpapiSessionError> {
        self.0
            .lock()
            .map_err(|_| DpapiSessionError("session lock poisoned".to_owned()))
    }
}

impl Session for DpapiSession {
    type Error = DpapiSessionError;

    fn home_dc_id(&self) -> Result<i32, Self::Error> {
        Ok(self.lock_state()?.home_dc)
    }

    fn set_home_dc_id(&self, dc_id: i32) -> SessionBoxFuture<'_, Result<(), Self::Error>> {
        Box::pin(async move {
            self.lock_state()?.home_dc = dc_id;
            Ok(())
        })
    }

    fn dc_option(&self, dc_id: i32) -> Result<Option<DcOption>, Self::Error> {
        Ok(self.lock_state()?.dc_options.get(&dc_id).cloned())
    }

    fn set_dc_option(&self, dc_option: &DcOption) -> SessionBoxFuture<'_, Result<(), Self::Error>> {
        let dc_option = dc_option.clone();
        Box::pin(async move {
            self.lock_state()?
                .dc_options
                .insert(dc_option.id, dc_option);
            Ok(())
        })
    }

    fn peer(&self, peer: PeerId) -> SessionBoxFuture<'_, Result<Option<PeerInfo>, Self::Error>> {
        Box::pin(async move { Ok(self.lock_state()?.peer_infos.get(&peer).cloned()) })
    }

    fn cache_peer(&self, peer: PeerInfo) -> SessionBoxFuture<'_, Result<(), Self::Error>> {
        Box::pin(async move {
            let mut state = self.lock_state()?;
            state
                .peer_infos
                .entry(peer.id())
                .or_insert_with(|| peer.clone())
                .extend_info(&peer);
            Ok(())
        })
    }

    fn updates_state(&self) -> SessionBoxFuture<'_, Result<UpdatesState, Self::Error>> {
        Box::pin(async move { Ok(self.lock_state()?.updates_state.clone()) })
    }

    fn set_update_state(
        &self,
        update: UpdateState,
    ) -> SessionBoxFuture<'_, Result<(), Self::Error>> {
        Box::pin(async move {
            let mut state = self.lock_state()?;
            match update {
                UpdateState::All(all) => state.updates_state = all,
                UpdateState::Primary { pts, date, seq } => {
                    state.updates_state.pts = pts;
                    state.updates_state.date = date;
                    state.updates_state.seq = seq;
                }
                UpdateState::Secondary { qts } => {
                    state.updates_state.qts = qts;
                }
                UpdateState::Channel { id, pts } => {
                    if let Some(ch) = state.updates_state.channels.iter_mut().find(|c| c.id == id) {
                        ch.pts = pts;
                    } else {
                        state
                            .updates_state
                            .channels
                            .push(grammers_session::types::ChannelState { id, pts });
                    }
                }
            }
            Ok(())
        })
    }
}
