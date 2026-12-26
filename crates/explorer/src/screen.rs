//! Menahan layar agar tidak mati sendiri.
//!
//! `prevent_idle_sleep` milik GPUI hanya mencegah komputer tidur; layarnya tetap mati.

use std::cell::Cell;
use std::marker::PhantomData;

#[cfg(target_os = "linux")]
const PORTAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

thread_local! {
    static HOLDERS: Cell<usize> = const { Cell::new(0) };
}

/// Selama masih ada yang memegangnya, layar tetap menyala.
///
/// Windows mencatat permintaan ini per thread, jadi tidak boleh pindah thread.
pub(crate) struct ScreenOn(PhantomData<*const ()>);

impl ScreenOn {
    pub(crate) fn new() -> Self {
        HOLDERS.set(HOLDERS.get() + 1);
        request(true);
        Self(PhantomData)
    }
}

impl Drop for ScreenOn {
    fn drop(&mut self) {
        // Pemutar lama bisa baru dilepas setelah yang baru mulai.
        HOLDERS.set(HOLDERS.get() - 1);
        if HOLDERS.get() == 0 {
            request(false);
        }
    }
}

#[cfg(target_os = "windows")]
fn request(on: bool) {
    use windows_sys::Win32::System::Power::{
        ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
    };
    let needed = match on {
        true => ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED,
        false => 0,
    };
    // Kegagalan tidak perlu mengganggu pemutaran.
    unsafe { SetThreadExecutionState(ES_CONTINUOUS | needed) };
}

/// Dikirim ke satu thread, supaya permintaan dan pembatalannya tidak saling mendahului.
#[cfg(target_os = "linux")]
fn request(on: bool) {
    use std::sync::LazyLock;

    use async_channel::{Sender, unbounded};

    static REQUESTS: LazyLock<Sender<bool>> = LazyLock::new(|| {
        let (sender, receiver) = unbounded();
        std::thread::spawn(move || {
            async_io::block_on(async move {
                let mut held: Option<ashpd::zbus::Connection> = None;
                while let Ok(on) = receiver.recv().await {
                    match (on, held.take()) {
                        (true, None) => held = keep_screen_on().await,
                        (true, unchanged) => held = unchanged,
                        (false, connection) => release_screen(connection).await,
                    }
                }
            });
        });
        sender
    });
    let _ = REQUESTS.try_send(on);
}

/// Koneksi sendiri untuk tiap permintaan: portal membatalkannya begitu koneksinya
/// ditutup, juga bila portal macet dan baru mengabulkannya belakangan.
#[cfg(target_os = "linux")]
async fn keep_screen_on() -> Option<ashpd::zbus::Connection> {
    use std::pin::pin;

    use ashpd::desktop::inhibit::{InhibitFlags, InhibitOptions, InhibitProxy};
    use futures_util::future::{Either, select};

    let connection = match ashpd::zbus::Connection::session().await {
        Ok(connection) => connection,
        Err(err) => {
            tracing::warn!(%err, "failed to reach the session bus");
            return None;
        }
    };
    let portal_connection = connection.clone();
    let inhibit = pin!(async move {
        let options = InhibitOptions::default().set_reason("NusaDisk");
        let portal = InhibitProxy::with_connection(portal_connection).await?;
        portal.inhibit(None, InhibitFlags::IDLE, options).await
    });
    let failure = match select(inhibit, async_io::Timer::after(PORTAL_TIMEOUT)).await {
        Either::Left((Ok(_), _)) => return Some(connection),
        Either::Left((Err(err), _)) => err.to_string(),
        Either::Right(_) => "no answer from the desktop portal".to_owned(),
    };
    tracing::warn!(failure, "failed to keep the screen on");
    release_screen(Some(connection)).await;
    None
}

#[cfg(target_os = "linux")]
async fn release_screen(connection: Option<ashpd::zbus::Connection>) {
    if let Some(connection) = connection
        && let Err(err) = connection.close().await
    {
        tracing::warn!(%err, "failed to release the screen");
    }
}

/// ponytail: tambahkan IOKit saat aplikasi dibangun untuk macOS.
#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn request(_: bool) {}

#[cfg(test)]
pub(crate) fn is_held() -> bool {
    HOLDERS.get() > 0
}
