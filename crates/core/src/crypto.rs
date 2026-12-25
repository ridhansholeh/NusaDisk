//! Kriptografi inti NusaDisk: hierarki kunci Argon2id + Root Key + Recovery Key
//! dan format blok seekable **`NDKB` v1** (XChaCha20-Poly1305, tepat 1 MiB
//! ciphertext per blok penuh agar sejajar dengan MTProto `upload.getFile`).

use std::fmt;

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::{
    Key, XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

/// Magic header 4-byte pada AAD setiap blok `NDKB`.
pub const NDKB_MAGIC: [u8; 4] = *b"NDKB";
/// Versi format blok `NDKB`.
pub const NDKB_VERSION: u16 = 1;
/// Ukuran blok ciphertext penuh (1 MiB, kelipatan 4096 untuk MTProto).
pub const CIPHERTEXT_BLOCK_SIZE: usize = 1_048_576;
/// Ukuran tag autentikasi Poly1305.
pub const POLY1305_TAG_SIZE: usize = 16;
/// Ukuran plaintext per blok penuh (`1_048_576 - 16`).
pub const PLAINTEXT_BLOCK_SIZE: usize = CIPHERTEXT_BLOCK_SIZE - POLY1305_TAG_SIZE;
/// Panjang `blob_id` dalam byte.
pub const BLOB_ID_LEN: usize = 32;
/// Panjang prefix nonce acak per blob dalam byte.
pub const NONCE_PREFIX_LEN: usize = 16;
/// Panjang penuh nonce XChaCha20-Poly1305 dalam byte.
pub const XNONCE_LEN: usize = 24;
/// Panjang salt Argon2id dalam byte.
pub const SALT_LEN: usize = 16;
/// Panjang kunci simetris (Root Key, KEK, DEK) dalam byte.
pub const KEY_LEN: usize = 32;
/// Panjang AAD blok `NDKB` (`4 + 2 + 32 + 8 + 1`).
pub const NDKB_AAD_LEN: usize = 47;

/// Parameter default Argon2id sesuai spesifikasi §3.1 (64 MiB).
pub const ARGON2_DEFAULT_MEMORY_KIB: u32 = 65_536;
/// Iterasi default Argon2id sesuai spesifikasi §3.1.
pub const ARGON2_DEFAULT_ITERATIONS: u32 = 3;
/// Paralelisme default Argon2id sesuai spesifikasi §3.1.
pub const ARGON2_DEFAULT_PARALLELISM: u32 = 4;

const ROOT_WRAP_AAD: &[u8] = b"nusadisk-root-wrap-v1";
const BLOB_DEK_CONTEXT: &str = "nusadisk-blob-dek-v1";
const INDEX_KEY_CONTEXT: &str = "nusadisk-index-v1";
const THUMB_DEK_CONTEXT: &str = "nusadisk-thumb-dek-v1";
const RECOVERY_CHECKSUM_CONTEXT: &str = "nusadisk-recovery-checksum-v1";

const RECOVERY_CHECKSUM_LEN: usize = 3;
const RECOVERY_RAW_LEN: usize = KEY_LEN + RECOVERY_CHECKSUM_LEN; // 35 bytes = 56 chars Base32
const RECOVERY_B32_LEN: usize = 56;
const BASE32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// Error pada operasi kriptografi NusaDisk.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum CryptoError {
    #[error("invalid Argon2id KDF parameters: {0}")]
    InvalidKdfParams(String),
    #[error("Argon2id key derivation failed: {0}")]
    KdfFailed(String),
    #[error("AEAD encryption failed")]
    EncryptionFailed,
    #[error("AEAD decryption or authentication failed")]
    DecryptionFailed,
    #[error("invalid block length: {reason}")]
    InvalidBlockLength { reason: &'static str },
    #[error("invalid Recovery Key format")]
    InvalidRecoveryKey,
    #[error("Recovery Key checksum mismatch")]
    RecoveryKeyChecksumMismatch,
}

/// Parameter Argon2id yang disimpan bersama `WrappedRootKey`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KdfParams {
    pub memory_kib: u32,
    pub iterations: u32,
    pub parallelism: u32,
}

impl Default for KdfParams {
    fn default() -> Self {
        Self {
            memory_kib: ARGON2_DEFAULT_MEMORY_KIB,
            iterations: ARGON2_DEFAULT_ITERATIONS,
            parallelism: ARGON2_DEFAULT_PARALLELISM,
        }
    }
}

impl KdfParams {
    /// Parameter ringan khusus pengujian unit agar suite test tetap cepat.
    #[cfg(test)]
    pub fn fast_for_tests() -> Self {
        Self {
            memory_kib: 1024,
            iterations: 1,
            parallelism: 1,
        }
    }
}

/// Kunci utama vault 256-bit yang otomatis di-zeroize saat di-drop dan tidak
/// pernah dicetak dalam output `Debug`.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct RootKey([u8; KEY_LEN]);

impl RootKey {
    /// Membuat `RootKey` acak baru dari CSPRNG sistem.
    pub fn generate() -> Self {
        let mut bytes = [0u8; KEY_LEN];
        rand::fill(&mut bytes);
        Self(bytes)
    }

    /// Membentuk `RootKey` dari 32 byte mentah.
    pub fn from_bytes(bytes: [u8; KEY_LEN]) -> Self {
        Self(bytes)
    }

    /// Mengembalikan referensi ke 32 byte mentah kunci.
    pub fn as_bytes(&self) -> &[u8; KEY_LEN] {
        &self.0
    }
}

impl fmt::Debug for RootKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RootKey([REDACTED])")
    }
}

/// `RootKey` yang telah di-wrap menggunakan KEK hasil derivasi Argon2id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WrappedRootKey {
    pub kdf_params: KdfParams,
    pub salt: [u8; SALT_LEN],
    pub nonce: [u8; XNONCE_LEN],
    pub ciphertext: Vec<u8>,
}

/// Menurunkan KEK 256-bit dari passphrase menggunakan Argon2id v0x13.
pub fn derive_kek(
    passphrase: &[u8],
    salt: &[u8; SALT_LEN],
    params: KdfParams,
) -> Result<Zeroizing<[u8; KEY_LEN]>, CryptoError> {
    let argon_params = Params::new(
        params.memory_kib,
        params.iterations,
        params.parallelism,
        Some(KEY_LEN),
    )
    .map_err(|err| CryptoError::InvalidKdfParams(err.to_string()))?;

    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, argon_params);
    let mut kek = Zeroizing::new([0u8; KEY_LEN]);
    argon2
        .hash_password_into(passphrase, salt, kek.as_mut())
        .map_err(|err| CryptoError::KdfFailed(err.to_string()))?;
    Ok(kek)
}

/// Membungkus (enkripsi AEAD) `RootKey` menggunakan Master Passphrase.
pub fn wrap_root_key(
    root_key: &RootKey,
    passphrase: &[u8],
    params: KdfParams,
) -> Result<WrappedRootKey, CryptoError> {
    let mut salt = [0u8; SALT_LEN];
    let mut nonce = [0u8; XNONCE_LEN];
    rand::fill(&mut salt);
    rand::fill(&mut nonce);

    let kek = derive_kek(passphrase, &salt, params)?;
    let cipher = XChaCha20Poly1305::new(&Key::from(*kek));
    let xnonce = XNonce::from(nonce);
    let ciphertext = cipher
        .encrypt(
            &xnonce,
            Payload {
                msg: root_key.as_bytes(),
                aad: ROOT_WRAP_AAD,
            },
        )
        .map_err(|_| CryptoError::EncryptionFailed)?;

    Ok(WrappedRootKey {
        kdf_params: params,
        salt,
        nonce,
        ciphertext,
    })
}

/// Membuka `WrappedRootKey` menggunakan Master Passphrase.
pub fn unwrap_root_key(
    wrapped: &WrappedRootKey,
    passphrase: &[u8],
) -> Result<RootKey, CryptoError> {
    let kek = derive_kek(passphrase, &wrapped.salt, wrapped.kdf_params)?;
    let cipher = XChaCha20Poly1305::new(&Key::from(*kek));
    let xnonce = XNonce::from(wrapped.nonce);
    let plaintext = Zeroizing::new(
        cipher
            .decrypt(
                &xnonce,
                Payload {
                    msg: &wrapped.ciphertext,
                    aad: ROOT_WRAP_AAD,
                },
            )
            .map_err(|_| CryptoError::DecryptionFailed)?,
    );

    let bytes: [u8; KEY_LEN] = plaintext
        .as_slice()
        .try_into()
        .map_err(|_| CryptoError::DecryptionFailed)?;
    Ok(RootKey::from_bytes(bytes))
}

/// Mengganti Master Passphrase hanya dengan re-wrap `RootKey` tanpa enkripsi
/// ulang blob di Telegram.
pub fn rewrap_root_key(
    wrapped: &WrappedRootKey,
    old_passphrase: &[u8],
    new_passphrase: &[u8],
    new_params: KdfParams,
) -> Result<WrappedRootKey, CryptoError> {
    let root_key = unwrap_root_key(wrapped, old_passphrase)?;
    wrap_root_key(&root_key, new_passphrase, new_params)
}

/// Memformat `RootKey` sebagai Recovery Key Base32 terkelompok dengan 3-byte
/// checksum BLAKE3 (`14` grup @ `4` karakter dipisah `-`).
pub fn format_recovery_key(root_key: &RootKey) -> Zeroizing<String> {
    let checksum = blake3::derive_key(RECOVERY_CHECKSUM_CONTEXT, root_key.as_bytes());
    let mut raw = Zeroizing::new([0u8; RECOVERY_RAW_LEN]);
    raw[..KEY_LEN].copy_from_slice(root_key.as_bytes());
    raw[KEY_LEN..].copy_from_slice(&checksum[..RECOVERY_CHECKSUM_LEN]);

    let encoded = Zeroizing::new(encode_base32_nopad(raw.as_ref()));
    let mut formatted = Zeroizing::new(String::with_capacity(RECOVERY_B32_LEN + 13));
    for (idx, ch) in encoded.chars().enumerate() {
        if idx > 0 && idx % 4 == 0 {
            formatted.push('-');
        }
        formatted.push(ch);
    }
    formatted
}

/// Mem-parse dan memvalidasi Recovery Key Base32 (abaikan spasi dan `-`,
/// case-insensitive).
pub fn parse_recovery_key(input: &str) -> Result<RootKey, CryptoError> {
    let mut normalized = Zeroizing::new(Vec::with_capacity(RECOVERY_B32_LEN));
    for b in input.bytes() {
        if b.is_ascii_whitespace() || b == b'-' {
            continue;
        }
        normalized.push(b.to_ascii_uppercase());
    }

    if normalized.len() != RECOVERY_B32_LEN {
        return Err(CryptoError::InvalidRecoveryKey);
    }

    let raw = Zeroizing::new(decode_base32_nopad(&normalized)?);
    if raw.len() != RECOVERY_RAW_LEN {
        return Err(CryptoError::InvalidRecoveryKey);
    }

    let key_bytes: [u8; KEY_LEN] = raw[..KEY_LEN]
        .try_into()
        .map_err(|_| CryptoError::InvalidRecoveryKey)?;
    let provided_checksum = &raw[KEY_LEN..];
    let expected_checksum = blake3::derive_key(RECOVERY_CHECKSUM_CONTEXT, &key_bytes);

    let diff = provided_checksum
        .iter()
        .zip(expected_checksum[..RECOVERY_CHECKSUM_LEN].iter())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    if diff != 0 {
        return Err(CryptoError::RecoveryKeyChecksumMismatch);
    }

    Ok(RootKey::from_bytes(key_bytes))
}

/// Menurunkan DEK unik 256-bit untuk sebuah blob dari `RootKey` dan `blob_id`.
pub fn derive_blob_dek(
    root_key: &RootKey,
    blob_id: &[u8; BLOB_ID_LEN],
) -> Zeroizing<[u8; KEY_LEN]> {
    let mut material = Zeroizing::new([0u8; KEY_LEN + BLOB_ID_LEN]);
    material[..KEY_LEN].copy_from_slice(root_key.as_bytes());
    material[KEY_LEN..].copy_from_slice(blob_id);
    Zeroizing::new(blake3::derive_key(BLOB_DEK_CONTEXT, material.as_ref()))
}

/// Menurunkan kunci enkripsi snapshot indeks SQLite (`NUSADISK_INDEX_v1`).
pub fn derive_index_key(root_key: &RootKey) -> Zeroizing<[u8; KEY_LEN]> {
    Zeroizing::new(blake3::derive_key(INDEX_KEY_CONTEXT, root_key.as_bytes()))
}

/// Menurunkan DEK unik untuk thumbnail WebP terenkripsi per `node_id`.
pub fn derive_thumbnail_dek(root_key: &RootKey, node_id: &str) -> Zeroizing<[u8; KEY_LEN]> {
    let mut material = Zeroizing::new(Vec::with_capacity(KEY_LEN + node_id.len()));
    material.extend_from_slice(root_key.as_bytes());
    material.extend_from_slice(node_id.as_bytes());
    Zeroizing::new(blake3::derive_key(THUMB_DEK_CONTEXT, material.as_slice()))
}

/// Membangun nonce 24-byte `nonce_prefix [16B] || block_index [u64 LE]`.
pub fn build_block_nonce(
    nonce_prefix: &[u8; NONCE_PREFIX_LEN],
    block_index: u64,
) -> [u8; XNONCE_LEN] {
    let mut nonce = [0u8; XNONCE_LEN];
    nonce[..NONCE_PREFIX_LEN].copy_from_slice(nonce_prefix);
    nonce[NONCE_PREFIX_LEN..].copy_from_slice(&block_index.to_le_bytes());
    nonce
}

/// Membangun AAD blok `NDKB` v1 (47 byte) yang mengikat magic, versi,
/// `blob_id`, `block_index`, dan penanda `is_final`.
pub fn build_block_aad(
    blob_id: &[u8; BLOB_ID_LEN],
    block_index: u64,
    is_final: bool,
) -> [u8; NDKB_AAD_LEN] {
    let mut aad = [0u8; NDKB_AAD_LEN];
    aad[0..4].copy_from_slice(&NDKB_MAGIC);
    aad[4..6].copy_from_slice(&NDKB_VERSION.to_le_bytes());
    aad[6..38].copy_from_slice(blob_id);
    aad[38..46].copy_from_slice(&block_index.to_le_bytes());
    aad[46] = u8::from(is_final);
    aad
}

/// Mengenkripsi satu blok plaintext menjadi blok ciphertext `NDKB` v1.
///
/// Blok non-final wajib berukuran tepat [`PLAINTEXT_BLOCK_SIZE`] sehingga
/// output ciphertext selalu tepat [`CIPHERTEXT_BLOCK_SIZE`] (1 MiB).
pub fn encrypt_block(
    dek: &[u8; KEY_LEN],
    blob_id: &[u8; BLOB_ID_LEN],
    nonce_prefix: &[u8; NONCE_PREFIX_LEN],
    block_index: u64,
    is_final: bool,
    plaintext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    if !is_final && plaintext.len() != PLAINTEXT_BLOCK_SIZE {
        return Err(CryptoError::InvalidBlockLength {
            reason: "non-final plaintext block must be exactly 1_048_560 bytes",
        });
    }
    if is_final && plaintext.len() > PLAINTEXT_BLOCK_SIZE {
        return Err(CryptoError::InvalidBlockLength {
            reason: "final plaintext block exceeds 1_048_560 bytes",
        });
    }

    let cipher = XChaCha20Poly1305::new(&Key::from(*dek));
    let nonce = XNonce::from(build_block_nonce(nonce_prefix, block_index));
    let aad = build_block_aad(blob_id, block_index, is_final);

    cipher
        .encrypt(
            &nonce,
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| CryptoError::EncryptionFailed)
}

/// Memverifikasi tag autentikasi dan mendekripsi satu blok ciphertext `NDKB` v1.
pub fn decrypt_block(
    dek: &[u8; KEY_LEN],
    blob_id: &[u8; BLOB_ID_LEN],
    nonce_prefix: &[u8; NONCE_PREFIX_LEN],
    block_index: u64,
    is_final: bool,
    ciphertext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    if !is_final && ciphertext.len() != CIPHERTEXT_BLOCK_SIZE {
        return Err(CryptoError::InvalidBlockLength {
            reason: "non-final ciphertext block must be exactly 1_048_576 bytes",
        });
    }
    if ciphertext.len() < POLY1305_TAG_SIZE || ciphertext.len() > CIPHERTEXT_BLOCK_SIZE {
        return Err(CryptoError::InvalidBlockLength {
            reason: "ciphertext block size out of NDKB v1 bounds",
        });
    }

    let cipher = XChaCha20Poly1305::new(&Key::from(*dek));
    let nonce = XNonce::from(build_block_nonce(nonce_prefix, block_index));
    let aad = build_block_aad(blob_id, block_index, is_final);

    cipher
        .decrypt(
            &nonce,
            Payload {
                msg: ciphertext,
                aad: &aad,
            },
        )
        .map_err(|_| CryptoError::DecryptionFailed)
}

/// Hasil pemetaan `O(1)` offset plaintext ke lokasi blok ciphertext `NDKB` v1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockLocation {
    pub block_index: u64,
    pub in_block_offset: usize,
    pub ciphertext_offset: u64,
}

/// Menghitung lokasi blok ciphertext untuk `plain_offset` secara `O(1)`.
pub fn locate_plaintext_offset(plain_offset: u64) -> BlockLocation {
    let pt_block = PLAINTEXT_BLOCK_SIZE as u64;
    let ct_block = CIPHERTEXT_BLOCK_SIZE as u64;
    let block_index = plain_offset / pt_block;
    let in_block_offset = (plain_offset % pt_block) as usize;
    let ciphertext_offset = block_index * ct_block;
    BlockLocation {
        block_index,
        in_block_offset,
        ciphertext_offset,
    }
}

/// Jumlah blok `NDKB` v1 untuk ukuran plaintext tertentu. File 0 byte tetap
/// memiliki 1 blok final kosong (16 byte authentication tag).
pub fn block_count_for_plaintext(plain_size: u64) -> u64 {
    if plain_size == 0 {
        1
    } else {
        plain_size.div_ceil(PLAINTEXT_BLOCK_SIZE as u64)
    }
}

/// Total ukuran ciphertext `NDKB` v1 untuk ukuran plaintext tertentu.
pub fn ciphertext_size_for_plaintext(plain_size: u64) -> u64 {
    let blocks = block_count_for_plaintext(plain_size);
    plain_size + blocks * (POLY1305_TAG_SIZE as u64)
}

fn encode_base32_nopad(data: &[u8]) -> String {
    let mut out = String::with_capacity((data.len() * 8).div_ceil(5));
    let mut acc: u16 = 0;
    let mut bits: u8 = 0;
    for &byte in data {
        acc = (acc << 8) | u16::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let idx = ((acc >> bits) & 0x1F) as usize;
            out.push(BASE32_ALPHABET[idx] as char);
        }
    }
    if bits > 0 {
        let idx = ((acc << (5 - bits)) & 0x1F) as usize;
        out.push(BASE32_ALPHABET[idx] as char);
    }
    out
}

fn decode_base32_nopad(chars: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let mut out = Vec::with_capacity((chars.len() * 5) / 8);
    let mut acc: u16 = 0;
    let mut bits: u8 = 0;
    for &ch in chars {
        let val = match ch {
            b'A'..=b'Z' => ch - b'A',
            b'2'..=b'7' => (ch - b'2') + 26,
            _ => return Err(CryptoError::InvalidRecoveryKey),
        };
        acc = (acc << 5) | u16::from(val);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xFF) as u8);
        }
    }
    Ok(out)
}

#[cfg(test)]
#[path = "tests/crypto.rs"]
mod tests;
