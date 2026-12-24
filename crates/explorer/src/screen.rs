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

/// ponytail: baru Windows; tambahkan IOKit (macOS) dan D-Bus (Linux) saat aplikasi
/// dibangun untuk keduanya.
#[cfg(not(target_os = "windows"))]
fn request(_: bool) {}

#[cfg(test)]
pub(crate) fn is_held() -> bool {
    HOLDERS.get() > 0
}
