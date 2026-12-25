//! Generator dan enkripsi thumbnail WebP terenkripsi untuk foto dan video.
//!
//! Thumbnail foto dibuat langsung di Rust (`image` crate -> WebP maks 256px).
//! Thumbnail video memakai sidecar **`ffmpeg.exe` (build LGPL minimal)** bila
//! tersedia di samping `nusadisk.exe` atau di `PATH`; bila belum tersedia,
//! aplikasi melakukan fallback rapi tanpa error.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305};
use image::ImageFormat;
use thiserror::Error;
use tracing::debug;
use zeroize::Zeroizing;

use crate::crypto::RootKey;
use crate::db::{ThumbnailRecord, VaultDb};

/// Dimensi maksimum sisi terpanjang thumbnail WebP.
pub const THUMBNAIL_MAX_DIMENSION: u32 = 256;
const THUMBNAIL_KEY_CONTEXT: &str = "nusadisk-thumbnail-v1";
const NONCE_LEN: usize = 24;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Error pembuatan atau enkripsi thumbnail.
#[derive(Debug, Error)]
pub enum ThumbnailError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("image decoding/encoding error: {0}")]
    Image(#[from] image::ImageError),
    #[error("thumbnail encryption/decryption failed")]
    Crypto,
    #[error("corrupt encrypted thumbnail payload")]
    InvalidPayload,
}

/// Menghasilkan thumbnail WebP (`width`, `height`, `bytes`) untuk file gambar.
pub fn generate_photo_thumbnail_webp(path: &Path) -> Result<(u32, u32, Vec<u8>), ThumbnailError> {
    photo_thumbnail(&image::open(path)?)
}

fn photo_thumbnail(img: &image::DynamicImage) -> Result<(u32, u32, Vec<u8>), ThumbnailError> {
    let thumb = img.thumbnail(THUMBNAIL_MAX_DIMENSION, THUMBNAIL_MAX_DIMENSION);
    let width = thumb.width();
    let height = thumb.height();
    let mut bytes = Vec::new();
    thumb.write_to(&mut Cursor::new(&mut bytes), ImageFormat::WebP)?;
    Ok((width, height, bytes))
}

/// Mencari binary sidecar `ffmpeg` (sebelah executable NusaDisk, lalu `PATH`).
pub fn find_ffmpeg_sidecar() -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    if let Ok(current) = std::env::current_exe()
        && let Some(dir) = current.parent()
    {
        let candidate = dir.join(exe_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join(exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Menghasilkan thumbnail WebP untuk video memakai sidecar `ffmpeg.exe`.
/// Mengembalikan `Ok(None)` apabila `ffmpeg.exe` tidak tersedia.
pub fn generate_video_thumbnail_webp(
    path: &Path,
) -> Result<Option<(u32, u32, Vec<u8>)>, ThumbnailError> {
    let Some(ffmpeg) = find_ffmpeg_sidecar() else {
        return Ok(None);
    };

    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-ss", "1", "-i"])
        .arg(path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            "scale=256:256:force_original_aspect_ratio=decrease",
            "-f",
            "image2pipe",
            "-vcodec",
            "png",
            "-",
        ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let output = cmd.output()?;
    if !output.status.success() || output.stdout.is_empty() {
        return Ok(None);
    }

    photo_thumbnail(&image::load_from_memory(&output.stdout)?).map(Some)
}

fn derive_thumbnail_key(root_key: &RootKey, node_id: &str) -> Zeroizing<[u8; 32]> {
    let mut hasher = blake3::Hasher::new_derive_key(THUMBNAIL_KEY_CONTEXT);
    hasher.update(root_key.as_bytes());
    hasher.update(node_id.as_bytes());
    Zeroizing::new(*hasher.finalize().as_bytes())
}

/// Mengenkripsi bytes thumbnail WebP menggunakan XChaCha20-Poly1305 dengan
/// AAD terikat ke `node_id`.
pub fn encrypt_thumbnail(
    root_key: &RootKey,
    node_id: &str,
    webp_bytes: &[u8],
) -> Result<Vec<u8>, ThumbnailError> {
    let key = derive_thumbnail_key(root_key, node_id);
    let cipher = XChaCha20Poly1305::new((&*key).into());
    let mut nonce = [0u8; NONCE_LEN];
    rand::fill(&mut nonce);
    let ct = cipher
        .encrypt(
            (&nonce).into(),
            Payload {
                msg: webp_bytes,
                aad: node_id.as_bytes(),
            },
        )
        .map_err(|_| ThumbnailError::Crypto)?;
    let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Mendekripsi thumbnail WebP dan memverifikasi tag Poly1305 serta AAD `node_id`.
pub fn decrypt_thumbnail(
    root_key: &RootKey,
    node_id: &str,
    encrypted: &[u8],
) -> Result<Vec<u8>, ThumbnailError> {
    if encrypted.len() <= NONCE_LEN {
        return Err(ThumbnailError::InvalidPayload);
    }
    let (nonce, ct) = encrypted.split_at(NONCE_LEN);
    let nonce_arr: [u8; NONCE_LEN] = nonce
        .try_into()
        .map_err(|_| ThumbnailError::InvalidPayload)?;
    let key = derive_thumbnail_key(root_key, node_id);
    let cipher = XChaCha20Poly1305::new((&*key).into());
    cipher
        .decrypt(
            (&nonce_arr).into(),
            Payload {
                msg: ct,
                aad: node_id.as_bytes(),
            },
        )
        .map_err(|_| ThumbnailError::Crypto)
}

/// Best-effort: membuat dan menyimpan thumbnail WebP terenkripsi bila file
/// berupa gambar atau video.
pub fn maybe_generate_and_store_thumbnail(
    db: &VaultDb,
    root_key: &RootKey,
    node_id: &str,
    local_path: &Path,
    mime_type: Option<&str>,
    now: i64,
) {
    let mime = mime_type.unwrap_or("");
    let generated = if mime.starts_with("image/") {
        generate_photo_thumbnail_webp(local_path).map(Some)
    } else if mime.starts_with("video/") {
        generate_video_thumbnail_webp(local_path)
    } else {
        return;
    };

    store_thumbnail(db, root_key, node_id, generated, now);
}

/// Seperti [`maybe_generate_and_store_thumbnail`] untuk foto yang isinya hanya ada
/// di RAM.
pub(crate) fn store_photo_thumbnail(
    db: &VaultDb,
    root_key: &RootKey,
    node_id: &str,
    photo: &[u8],
    now: i64,
) {
    let generated = image::load_from_memory(photo)
        .map_err(ThumbnailError::from)
        .and_then(|img| photo_thumbnail(&img))
        .map(Some);
    store_thumbnail(db, root_key, node_id, generated, now);
}

fn store_thumbnail(
    db: &VaultDb,
    root_key: &RootKey,
    node_id: &str,
    generated: Result<Option<(u32, u32, Vec<u8>)>, ThumbnailError>,
    now: i64,
) {
    match generated {
        Ok(Some((width, height, webp))) => {
            if let Ok(encrypted_webp) = encrypt_thumbnail(root_key, node_id, &webp)
                && let Err(err) = db.upsert_thumbnail(&ThumbnailRecord {
                    node_id: node_id.to_owned(),
                    width,
                    height,
                    encrypted_webp,
                    updated_at: now,
                })
            {
                debug!(?err, node_id, "failed to store encrypted thumbnail");
            }
        }
        Ok(None) => {}
        Err(err) => {
            debug!(?err, node_id, "failed to generate thumbnail; skipping");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgb};
    use uuid::Uuid;

    #[test]
    fn photo_thumbnail_webp_encrypt_store_decrypt_and_tamper_check() {
        let dir = std::env::temp_dir().join(format!("nusadisk-thumb-test-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let img_path = dir.join("sample.png");

        let img = ImageBuffer::from_fn(400, 300, |x, y| {
            Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        });
        img.save(&img_path).expect("save synthetic png");

        let (w, h, webp) = generate_photo_thumbnail_webp(&img_path).expect("webp ok");
        assert_eq!(w, 256);
        assert_eq!(h, 192);
        assert!(webp.starts_with(b"RIFF"));
        assert_eq!(&webp[8..12], b"WEBP");

        let root_key = RootKey::generate();
        let db = VaultDb::open_in_memory().unwrap();
        let node = db
            .create_file_node(None, "sample.png", 100, Some("image/png"), &[7u8; 32], 1000)
            .unwrap();

        let enc = encrypt_thumbnail(&root_key, &node.id, &webp).unwrap();
        db.upsert_thumbnail(&ThumbnailRecord {
            node_id: node.id.clone(),
            width: w,
            height: h,
            encrypted_webp: enc,
            updated_at: 1000,
        })
        .unwrap();

        let loaded = db.get_thumbnail(&node.id).unwrap().unwrap();
        let dec = decrypt_thumbnail(&root_key, &node.id, &loaded.encrypted_webp).unwrap();
        assert_eq!(dec, webp);

        // Tamper detection & wrong node_id AAD check.
        assert!(decrypt_thumbnail(&root_key, "wrong-node-id", &loaded.encrypted_webp).is_err());
        let mut tampered = loaded.encrypted_webp;
        let last = tampered.len() - 1;
        tampered[last] ^= 0xFF;
        assert!(decrypt_thumbnail(&root_key, &node.id, &tampered).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
