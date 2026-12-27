//! Wrapper keamanan kredensial lokal berbasis **Windows DPAPI**
//! (`CryptProtectData` / `CryptUnprotectData`), terikat akun pengguna Windows.
//! Di Linux rahasia dienkripsi dengan kunci acak yang disimpan di Secret Service
//! (GNOME Keyring, KWallet, KeePassXC).
//!
//! Digunakan untuk melindungi sesi MTProto (`grammers-session`) dan bot token
//! pada tabel `bot_workers`.

#[cfg(any(test, target_os = "linux"))]
use chacha20poly1305::{
    Key, XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use thiserror::Error;
use zeroize::Zeroizing;

/// Dikenali UI untuk diterjemahkan, karena galat engine tiba di sana sebagai teks.
pub const SECRET_STORE_UNAVAILABLE: &str =
    "no password manager is available; install and unlock GNOME Keyring, KWallet, or KeePassXC";

/// Error yang dihasilkan saat memproteksi atau membuka rahasia via DPAPI.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SecurityError {
    #[error("Windows DPAPI CryptProtectData failed (win32 error {0})")]
    DpapiProtectFailed(u32),
    #[error("Windows DPAPI CryptUnprotectData failed (win32 error {0})")]
    DpapiUnprotectFailed(u32),
    #[error("invalid secret encoding: {0}")]
    InvalidInput(String),
    #[error("DPAPI is only supported on Windows")]
    UnsupportedPlatform,
    #[error("{}", SECRET_STORE_UNAVAILABLE)]
    SecretStoreUnavailable(String),
    #[error("the NusaDisk key is no longer in the password manager")]
    SecretKeyMissing,
    #[error("the saved secret does not match the key in the password manager")]
    SecretUnreadable,
}

impl SecurityError {
    /// Rahasia yang tersimpan tidak akan pernah bisa dibuka lagi.
    pub fn needs_new_login(&self) -> bool {
        matches!(self, Self::SecretKeyMissing | Self::SecretUnreadable)
    }
}

#[cfg(any(test, target_os = "linux"))]
const SEAL_NONCE_LEN: usize = 24;

/// Hasilnya `nonce || ciphertext`; `aad` mengikat rahasia ke kegunaannya.
#[cfg(any(test, target_os = "linux"))]
fn seal(key: &[u8; 32], plaintext: &[u8], aad: &[u8]) -> Vec<u8> {
    let mut nonce = [0u8; SEAL_NONCE_LEN];
    rand::fill(&mut nonce);
    let ciphertext = XChaCha20Poly1305::new(&Key::from(*key))
        .encrypt(
            &XNonce::from(nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .expect("secret fits in one message");
    [&nonce[..], &ciphertext].concat()
}

#[cfg(any(test, target_os = "linux"))]
fn open(key: &[u8; 32], sealed: &[u8], aad: &[u8]) -> Result<Zeroizing<Vec<u8>>, SecurityError> {
    let (nonce, msg) = sealed
        .split_first_chunk::<SEAL_NONCE_LEN>()
        .ok_or(SecurityError::SecretUnreadable)?;
    XChaCha20Poly1305::new(&Key::from(*key))
        .decrypt(&XNonce::from(*nonce), Payload { msg, aad })
        .map(Zeroizing::new)
        .map_err(|_| SecurityError::SecretUnreadable)
}

/// Tes tidak boleh menyentuh pengelola sandi milik pengguna.
#[cfg(all(test, target_os = "linux"))]
fn device_key(_create: bool) -> Result<Zeroizing<[u8; 32]>, SecurityError> {
    Ok(Zeroizing::new([7; 32]))
}

/// `oo7` menunggu jawaban pengguna tanpa batas, padahal engine ikut menunggu.
#[cfg(all(not(test), target_os = "linux"))]
const PROMPT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Kunci perangkat dari Secret Service, diambil sekali per proses. Pemanggil
/// menunggu selama pengguna membuka pengelola sandinya, paling lama
/// [`PROMPT_TIMEOUT`].
#[cfg(all(not(test), target_os = "linux"))]
fn device_key(create: bool) -> Result<Zeroizing<[u8; 32]>, SecurityError> {
    use std::sync::{Mutex, PoisonError};
    use std::time::Instant;

    use futures_util::future::{Either, select};

    type Fetched = Result<Zeroizing<[u8; 32]>, SecurityError>;
    static LAST: Mutex<Option<(Instant, Fetched)>> = Mutex::new(None);

    let asked_at = Instant::now();
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    match last.as_ref() {
        Some((_, Ok(key))) => return Ok(key.clone()),
        // Sesi dan tiap bot meminta kunci bersamaan: satu penolakan berlaku
        // untuk semua yang sudah mengantre, tanpa bertanya lagi.
        Some((failed_at, Err(err))) if !create && *failed_at >= asked_at => {
            return Err(err.clone());
        }
        _ => {}
    }
    // Thread sendiri: pemanggil biasanya sudah berada di dalam runtime Tokio.
    let fetched = std::thread::spawn(move || {
        let fetch = std::pin::pin!(fetch_device_key(create));
        let timeout = async_io::Timer::after(PROMPT_TIMEOUT);
        match async_io::block_on(select(fetch, timeout)) {
            Either::Left((fetched, _)) => fetched,
            Either::Right(_) => Err(SecurityError::SecretStoreUnavailable(
                "no answer to the unlock prompt".into(),
            )),
        }
    })
    .join()
    .unwrap_or_else(|_| {
        Err(SecurityError::SecretStoreUnavailable(
            "worker panicked".into(),
        ))
    })
    .inspect_err(|err| tracing::warn!(?err, "device key is not available"));
    *last = Some((Instant::now(), fetched.clone()));
    fetched
}

#[cfg(all(not(test), target_os = "linux"))]
const KEY_ATTRIBUTES: [(&str, &str); 2] = [("application", "nusadisk"), ("purpose", "device-key")];

#[cfg(all(not(test), target_os = "linux"))]
fn unavailable(err: oo7::dbus::Error) -> SecurityError {
    SecurityError::SecretStoreUnavailable(err.to_string())
}

#[cfg(all(not(test), target_os = "linux"))]
async fn fetch_device_key(create: bool) -> Result<Zeroizing<[u8; 32]>, SecurityError> {
    use oo7::dbus::Service;

    let service = Service::new().await.map_err(unavailable)?;
    // Penyimpanan baru hanya boleh ditawarkan saat login. Saat membuka sesi
    // lama, penyimpanan kosong akan terbaca sebagai kunci yang hilang.
    let default = if create {
        Some(service.default_collection().await.map_err(unavailable)?)
    } else {
        service
            .with_alias(Service::DEFAULT_COLLECTION)
            .await
            .map_err(unavailable)?
    };
    if let Some(collection) = &default
        && let Some(key) = stored_key(collection).await?
    {
        return Ok(key);
    }
    // Setelah keyring bawaan diganti, kuncinya tertinggal di keyring lama. Hanya
    // keyring yang memuat kunci NusaDisk yang boleh meminta dibuka.
    for collection in service.collections().await.map_err(unavailable)? {
        let items = collection.search_items(&KEY_ATTRIBUTES).await;
        if !items.is_ok_and(|items| !items.is_empty()) {
            continue;
        }
        match stored_key(&collection).await {
            Ok(Some(key)) => return Ok(key),
            // Sandi keyring lama yang terlupa tidak boleh menghalangi login baru.
            Err(err) if !create => return Err(err),
            _ => {}
        }
    }
    let collection =
        default.ok_or_else(|| SecurityError::SecretStoreUnavailable("no open keyring".into()))?;
    if !create {
        return Err(SecurityError::SecretKeyMissing);
    }
    let mut key = Zeroizing::new([0u8; 32]);
    rand::fill(&mut key[..]);
    collection
        .create_item("NusaDisk", &KEY_ATTRIBUTES, &key[..], true, None)
        .await
        .map_err(unavailable)?;
    Ok(key)
}

/// Membuka satu keyring dan mengambil kunci NusaDisk di dalamnya, bila ada.
#[cfg(all(not(test), target_os = "linux"))]
async fn stored_key(
    collection: &oo7::dbus::Collection,
) -> Result<Option<Zeroizing<[u8; 32]>>, SecurityError> {
    collection.unlock(None).await.map_err(unavailable)?;
    if collection.is_locked().await.map_err(unavailable)? {
        return Err(SecurityError::SecretStoreUnavailable(
            "keyring is locked".into(),
        ));
    }
    for item in collection
        .search_items(&KEY_ATTRIBUTES)
        .await
        .map_err(unavailable)?
    {
        // KeePassXC meminta izin per item, terpisah dari koleksinya.
        item.unlock(None).await.map_err(unavailable)?;
        let secret = item.secret().await.map_err(unavailable)?;
        if let Ok(key) = <[u8; 32]>::try_from(secret.as_bytes()) {
            return Ok(Some(Zeroizing::new(key)));
        }
    }
    Ok(None)
}

/// Memastikan rahasia bisa disimpan sebelum pengguna mulai login.
pub fn ensure_secret_store() -> Result<(), SecurityError> {
    #[cfg(target_os = "linux")]
    device_key(true)?;
    Ok(())
}

#[cfg(windows)]
mod platform {
    use std::ptr;

    use windows_sys::Win32::Foundation::{GetLastError, LocalFree};
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };
    use zeroize::{Zeroize, Zeroizing};

    use super::SecurityError;

    struct LocalAllocGuard {
        ptr: *mut u8,
        len: usize,
        zeroize_on_drop: bool,
    }

    impl Drop for LocalAllocGuard {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                // SAFETY: `ptr` dan `len` berasal dari buffer valid keluaran
                // CryptProtectData / CryptUnprotectData sebelum dibebaskan oleh LocalFree.
                unsafe {
                    if self.zeroize_on_drop && self.len > 0 {
                        std::slice::from_raw_parts_mut(self.ptr, self.len).zeroize();
                    }
                    LocalFree(self.ptr.cast());
                }
            }
        }
    }

    fn make_input_blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
        if data.is_empty() {
            CRYPT_INTEGER_BLOB {
                cbData: 0,
                pbData: ptr::null_mut(),
            }
        } else {
            CRYPT_INTEGER_BLOB {
                cbData: u32::try_from(data.len()).unwrap_or(u32::MAX),
                pbData: data.as_ptr().cast_mut(),
            }
        }
    }

    pub fn protect_secret(
        plaintext: &[u8],
        entropy: Option<&[u8]>,
    ) -> Result<Vec<u8>, SecurityError> {
        let in_blob = make_input_blob(plaintext);
        let entropy_blob = entropy.map(make_input_blob);
        let entropy_ptr = entropy_blob.as_ref().map_or(ptr::null(), ptr::from_ref);
        let mut out_blob = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: ptr::null_mut(),
        };

        // SAFETY: Seluruh pointer valid selama pemanggilan sinkron ini, dan
        // `out_blob.pbData` dijaga oleh `LocalAllocGuard` agar selalu di-free.
        let ok = unsafe {
            CryptProtectData(
                &in_blob,
                ptr::null(),
                entropy_ptr,
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out_blob,
            )
        };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            return Err(SecurityError::DpapiProtectFailed(err));
        }

        let len = out_blob.cbData as usize;
        let _guard = LocalAllocGuard {
            ptr: out_blob.pbData,
            len,
            zeroize_on_drop: false,
        };
        if len == 0 || out_blob.pbData.is_null() {
            return Ok(Vec::new());
        }

        // SAFETY: `out_blob.pbData` valid sepanjang `len` byte.
        let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, len) };
        Ok(slice.to_vec())
    }

    pub fn unprotect_secret(
        ciphertext: &[u8],
        entropy: Option<&[u8]>,
    ) -> Result<Zeroizing<Vec<u8>>, SecurityError> {
        let in_blob = make_input_blob(ciphertext);
        let entropy_blob = entropy.map(make_input_blob);
        let entropy_ptr = entropy_blob.as_ref().map_or(ptr::null(), ptr::from_ref);
        let mut out_blob = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: ptr::null_mut(),
        };

        // SAFETY: Seluruh pointer valid selama pemanggilan sinkron ini, dan
        // `out_blob.pbData` akan di-zeroize lalu di-free oleh `LocalAllocGuard`.
        let ok = unsafe {
            CryptUnprotectData(
                &in_blob,
                ptr::null_mut(),
                entropy_ptr,
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out_blob,
            )
        };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            return Err(SecurityError::DpapiUnprotectFailed(err));
        }

        let len = out_blob.cbData as usize;
        let _guard = LocalAllocGuard {
            ptr: out_blob.pbData,
            len,
            zeroize_on_drop: true,
        };
        if len == 0 || out_blob.pbData.is_null() {
            return Ok(Zeroizing::new(Vec::new()));
        }

        // SAFETY: `out_blob.pbData` valid sepanjang `len` byte.
        let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, len) };
        Ok(Zeroizing::new(slice.to_vec()))
    }
}

/// Mengenkripsi `plaintext` untuk akun pengguna saat ini.
pub fn protect_secret(plaintext: &[u8], entropy: Option<&[u8]>) -> Result<Vec<u8>, SecurityError> {
    #[cfg(windows)]
    {
        platform::protect_secret(plaintext, entropy)
    }
    #[cfg(target_os = "linux")]
    {
        let key = device_key(true)?;
        Ok(seal(&key, plaintext, entropy.unwrap_or_default()))
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (plaintext, entropy);
        Err(SecurityError::UnsupportedPlatform)
    }
}

/// Mendekripsi ciphertext hasil [`protect_secret`] menjadi buffer `Zeroizing`.
pub fn unprotect_secret(
    ciphertext: &[u8],
    entropy: Option<&[u8]>,
) -> Result<Zeroizing<Vec<u8>>, SecurityError> {
    #[cfg(windows)]
    {
        platform::unprotect_secret(ciphertext, entropy)
    }
    #[cfg(target_os = "linux")]
    {
        let key = device_key(false)?;
        open(&key, ciphertext, entropy.unwrap_or_default())
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (ciphertext, entropy);
        Err(SecurityError::UnsupportedPlatform)
    }
}

#[cfg(test)]
#[path = "tests/security.rs"]
mod tests;
