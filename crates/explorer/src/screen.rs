//! Menahan layar agar tidak mati sendiri.
//!
//! `prevent_idle_sleep` milik GPUI hanya mencegah komputer tidur; layarnya tetap mati.

use std::cell::Cell;
use std::marker::PhantomData;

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

    use ashpd::desktop::inhibit::{InhibitFlags, InhibitOptions, InhibitProxy};
    use async_channel::{Sender, unbounded};

    static REQUESTS: LazyLock<Sender<bool>> = LazyLock::new(|| {
        let (sender, receiver) = unbounded();
        std::thread::spawn(move || {
            async_io::block_on(async move {
                let mut held = None;
                while let Ok(on) = receiver.recv().await {
                    let result = match (on, held.take()) {
                        (true, None) => async {
                            let options = InhibitOptions::default().set_reason("NusaDisk");
                            let portal = InhibitProxy::new().await?;
                            portal.inhibit(None, InhibitFlags::IDLE, options).await
                        }
                        .await
                        .map(|request| held = Some(request)),
                        (false, Some(request)) => request.close().await,
                        (_, unchanged) => {
                            held = unchanged;
                            Ok(())
                        }
                    };
                    if let Err(err) = result {
                        tracing::warn!(%err, on, "failed to change the screen inhibitor");
                    }
                }
            });
        });
        sender
    });
    let _ = REQUESTS.try_send(on);
}

/// ponytail: tambahkan IOKit saat aplikasi dibangun untuk macOS.
#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn request(_: bool) {}

#[cfg(test)]
pub(crate) fn is_held() -> bool {
    HOLDERS.get() > 0
}
