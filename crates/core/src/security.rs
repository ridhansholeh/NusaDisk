//! Wrapper keamanan kredensial lokal berbasis **Windows DPAPI**
//! (`CryptProtectData` / `CryptUnprotectData`), terikat akun pengguna Windows.
//!
//! Digunakan untuk melindungi sesi MTProto (`grammers-session`) dan bot token
//! pada tabel `bot_workers`.

use thiserror::Error;
use zeroize::Zeroizing;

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

/// Mengenkripsi `plaintext` menggunakan Windows DPAPI akun pengguna saat ini.
pub fn protect_secret(plaintext: &[u8], entropy: Option<&[u8]>) -> Result<Vec<u8>, SecurityError> {
    #[cfg(windows)]
    {
        platform::protect_secret(plaintext, entropy)
    }
    #[cfg(not(windows))]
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
    #[cfg(not(windows))]
    {
        let _ = (ciphertext, entropy);
        Err(SecurityError::UnsupportedPlatform)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn dpapi_round_trip_with_and_without_entropy() {
        let secret = b"nusadisk-dpapi-test-secret-payload";

        let ct = protect_secret(secret, None).expect("protect without entropy");
        assert_ne!(ct.as_slice(), secret);
        let pt = unprotect_secret(&ct, None).expect("unprotect without entropy");
        assert_eq!(pt.as_slice(), secret);

        let entropy = b"nusadisk-session-v1";
        let ct_e = protect_secret(secret, Some(entropy)).expect("protect with entropy");
        let pt_e = unprotect_secret(&ct_e, Some(entropy)).expect("unprotect with entropy");
        assert_eq!(pt_e.as_slice(), secret);

        assert!(matches!(
            unprotect_secret(&ct_e, Some(b"wrong-entropy")),
            Err(SecurityError::DpapiUnprotectFailed(_))
        ));
    }
}
