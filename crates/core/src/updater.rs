//! Pemeriksa versi dan pembaru otomatis (auto-updater) terverifikasi untuk **NusaDisk**.
//!
//! Keamanan dua lapis:
//! 1. Hanya mengizinkan URL HTTPS dari host resmi GitHub (`api.github.com`, `github.com`,
//!    `objects.githubusercontent.com`, `release-assets.githubusercontent.com`).
//! 2. Memverifikasi tanda tangan **Minisign (Ed25519)** atas `SHA256SUMS.txt.minisig`
//!    menggunakan public key yang tertanam di binary (atau di-override lewat
//!    env compile-time `NUSADISK_UPDATE_PUBKEY`), lalu memverifikasi **SHA-256**
//!    paket yang diunduh terhadap entri di `SHA256SUMS.txt`.
//!
//! Pembaruan tidak pernah melewati verifikasi tanda tangan; apabila public key
//! belum dikonfigurasi pada build saat ini, instalasi otomatis ditolak secara eksplisit.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use blake2::{Blake2b512, Digest as _};
use futures_util::StreamExt;
use ring::signature::{ED25519, UnparsedPublicKey};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use thiserror::Error;
use tracing::{info, warn};
use url::Url;

/// Versi aplikasi NusaDisk saat ini (berasal dari `Cargo.toml`).
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Slug repositori GitHub resmi NusaDisk.
pub const GITHUB_REPO: &str = "ridhansholeh/NusaDisk";

/// Endpoint GitHub Releases API untuk rilis terbaru.
pub const GITHUB_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/ridhansholeh/NusaDisk/releases/latest";

/// Jeda minimum pemeriksaan pembaruan otomatis di latar belakang (6 jam).
pub const AUTO_CHECK_COOLDOWN_SECS: i64 = 6 * 3600;

/// Public key Minisign default yang tertanam pada binary rilis.
///
/// Nilai ini dapat diisi setelah Anda membuat keypair lokal memakai
/// `scripts/generate-signing-key.ps1`, atau disuntikkan saat build melalui
/// environment variable `NUSADISK_UPDATE_PUBKEY` (GitHub Actions Variable).
pub const EMBEDDED_MINISIGN_PUBKEY: &str =
    "RWRFP++Y4LcPbMnhOnKK6XIm87kTspjh8DF4mopbqmbLcnuHtJIN3NuQ";

const ALLOWED_GITHUB_HOSTS: &[&str] = &[
    "api.github.com",
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

const CHECKSUMS_ASSET_NAME: &str = "SHA256SUMS.txt";
const SIGNATURE_ASSET_NAME: &str = "SHA256SUMS.txt.minisig";
#[cfg(windows)]
const INNO_UNINSTALL_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{8E9A3F64-4F2B-4E1A-9D8C-7B2C1F5A0E31}_is1";
#[cfg(windows)]
const INSTALLER_MARKER_FILE: &str = ".installed";
/// Unduhan AppImage di folder yang sama dengan programnya.
const APPIMAGE_PART_NAME: &str = ".NusaDisk-update.part";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);

/// Mode distribusi binary NusaDisk yang sedang berjalan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstallMode {
    Installer,
    Portable,
    /// Berkas AppImage yang bisa diganti di tempatnya.
    AppImage,
    /// Tidak bisa memasang sendiri; hanya menampilkan tautan rilis.
    LinkOnly,
}

impl InstallMode {
    pub fn as_label(self) -> &'static str {
        match self {
            Self::Installer => "Installer",
            Self::Portable => "Portable",
            Self::AppImage => "AppImage",
            Self::LinkOnly => "Manual",
        }
    }
}

/// Informasi rilis terbaru yang tersedia untuk diunduh dan diverifikasi.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateReleaseInfo {
    pub version: String,
    pub tag_name: String,
    pub release_notes: String,
    pub html_url: String,
    pub asset_name: String,
    pub asset_url: String,
    pub asset_size: u64,
    pub checksums_url: String,
    pub signature_url: String,
    pub install_mode: InstallMode,
}

/// Status siklus hidup pemeriksaan & pemasangan pembaruan aplikasi.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    UpToDate {
        checked_at: i64,
    },
    Available(UpdateReleaseInfo),
    Downloading {
        version: String,
        bytes_done: u64,
        bytes_total: u64,
    },
    Verifying {
        version: String,
    },
    ReadyToInstall {
        version: String,
        mode: InstallMode,
        verified_path: PathBuf,
    },
    Error {
        failure: UpdateFailure,
        /// Rilis yang gagal diunduh dan bisa dicoba lagi.
        release: Option<UpdateReleaseInfo>,
    },
}

impl UpdateState {
    /// Pemeriksaan atau unduhan sedang berjalan.
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Checking | Self::Downloading { .. } | Self::Verifying { .. }
        )
    }
}

/// Penyebab pembaruan gagal menurut tindakan yang bisa diambil pengguna.
/// Rinciannya hanya dicatat di log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateFailure {
    Network,
    IncompleteRelease,
    Unverified,
    Storage,
    Unsupported,
}

/// Error yang dihasilkan oleh modul updater.
#[derive(Debug, Error)]
pub enum UpdaterError {
    #[error("network error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON parse error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid version string '{0}': {1}")]
    InvalidVersion(String, String),
    #[error("disallowed update URL '{0}'")]
    DisallowedUrl(String),
    #[error("release is missing required asset '{0}'")]
    MissingAsset(String),
    #[error("update signing public key is not configured in this build")]
    SigningKeyNotConfigured,
    #[error("invalid Minisign public key: {0}")]
    InvalidPublicKey(String),
    #[error("invalid Minisign signature format: {0}")]
    InvalidSignature(String),
    #[error("Minisign key ID mismatch")]
    KeyIdMismatch,
    #[error("Minisign signature verification failed")]
    SignatureVerificationFailed,
    #[error("checksum entry not found for '{0}'")]
    ChecksumNotFound(String),
    #[error("SHA-256 verification failed: expected {expected}, got {actual}")]
    ChecksumMismatch { expected: String, actual: String },
    #[error("this copy of NusaDisk cannot install updates by itself")]
    UnsupportedPlatform,
}

impl UpdaterError {
    pub fn failure(&self) -> UpdateFailure {
        match self {
            Self::Http(_) => UpdateFailure::Network,
            Self::Io(_) => UpdateFailure::Storage,
            Self::Json(_)
            | Self::InvalidVersion(..)
            | Self::DisallowedUrl(_)
            | Self::MissingAsset(_)
            | Self::ChecksumNotFound(_) => UpdateFailure::IncompleteRelease,
            Self::InvalidPublicKey(_)
            | Self::InvalidSignature(_)
            | Self::KeyIdMismatch
            | Self::SignatureVerificationFailed
            | Self::ChecksumMismatch { .. } => UpdateFailure::Unverified,
            Self::SigningKeyNotConfigured | Self::UnsupportedPlatform => UpdateFailure::Unsupported,
        }
    }
}

/// Mengembalikan public key Minisign efektif (env compile-time diprioritaskan).
pub fn effective_signing_pubkey() -> Option<&'static str> {
    if let Some(env_key) = option_env!("NUSADISK_UPDATE_PUBKEY") {
        let trimmed = env_key.trim();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    let embedded = EMBEDDED_MINISIGN_PUBKEY.trim();
    if !embedded.is_empty() {
        Some(embedded)
    } else {
        None
    }
}

/// Mendeteksi cara NusaDisk dipasang: Inno Setup atau arsip Portable di Windows,
/// AppImage atau lainnya di Linux.
pub fn detect_install_mode() -> InstallMode {
    #[cfg(target_os = "windows")]
    {
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
            && dir.join(INSTALLER_MARKER_FILE).is_file()
        {
            return InstallMode::Installer;
        }
        if has_inno_uninstall_registry_key() {
            return InstallMode::Installer;
        }
        InstallMode::Portable
    }
    #[cfg(target_os = "linux")]
    {
        appimage_install_mode(appimage_path().as_deref())
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        InstallMode::LinkOnly
    }
}

/// Berkas AppImage yang sedang berjalan, bila ada.
#[cfg(target_os = "linux")]
pub fn appimage_path() -> Option<PathBuf> {
    let var = |name| std::env::var_os(name).map(PathBuf::from);
    own_appimage(
        var("APPIMAGE").as_deref(),
        var("APPDIR").as_deref(),
        &std::env::current_exe().ok()?,
    )
}

/// `APPIMAGE` juga diwariskan oleh AppImage lain yang membuka NusaDisk, misalnya
/// terminal; karena itu programnya harus benar-benar berada di dalam `APPDIR`.
#[cfg(target_os = "linux")]
fn own_appimage(file: Option<&Path>, mount: Option<&Path>, exe: &Path) -> Option<PathBuf> {
    let mount = mount?.canonicalize().ok()?;
    if !exe.starts_with(mount) {
        return None;
    }
    file?.canonicalize().ok()
}

#[cfg(target_os = "linux")]
fn appimage_install_mode(appimage: Option<&Path>) -> InstallMode {
    use rustix::fs::{Access, access};
    match appimage.and_then(Path::parent) {
        Some(dir) if access(dir, Access::WRITE_OK | Access::EXEC_OK).is_ok() => {
            InstallMode::AppImage
        }
        _ => InstallMode::LinkOnly,
    }
}

#[cfg(target_os = "windows")]
fn has_inno_uninstall_registry_key() -> bool {
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegOpenKeyExW,
    };

    let wide: Vec<u16> = INNO_UNINSTALL_SUBKEY
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let mut hkey: HKEY = std::ptr::null_mut();
        let status = unsafe { RegOpenKeyExW(root, wide.as_ptr(), 0, KEY_READ, &mut hkey) };
        if status == 0 {
            unsafe {
                RegCloseKey(hkey);
            }
            return true;
        }
    }
    false
}

/// Memastikan URL pembaruan memakai HTTPS dan berasal dari host resmi GitHub.
pub fn validate_github_https_url(raw: &str) -> Result<Url, UpdaterError> {
    let url = Url::parse(raw).map_err(|_| UpdaterError::DisallowedUrl(raw.to_owned()))?;
    if url.scheme() != "https" {
        return Err(UpdaterError::DisallowedUrl(raw.to_owned()));
    }
    let host = url
        .host_str()
        .ok_or_else(|| UpdaterError::DisallowedUrl(raw.to_owned()))?
        .to_ascii_lowercase();
    if !ALLOWED_GITHUB_HOSTS.iter().any(|allowed| *allowed == host) {
        return Err(UpdaterError::DisallowedUrl(raw.to_owned()));
    }
    Ok(url)
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

fn parse_semver(raw: &str) -> Result<Version, UpdaterError> {
    let stripped = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    Version::parse(stripped)
        .map_err(|e| UpdaterError::InvalidVersion(raw.to_owned(), e.to_string()))
}

fn expected_asset_name(version: &str, mode: InstallMode) -> String {
    match mode {
        InstallMode::Installer => format!("NusaDisk-v{version}-windows-x64-setup.exe"),
        InstallMode::Portable => format!("NusaDisk-v{version}-windows-x64-portable.zip"),
        InstallMode::AppImage | InstallMode::LinkOnly => {
            format!("NusaDisk-v{version}-linux-x64.AppImage")
        }
    }
}

/// Mengurai payload JSON dari GitHub Releases API `/releases/latest`.
///
/// Mengembalikan `Ok(None)` bila rilis adalah draft/prerelease atau tidak lebih baru
/// daripada `current_version`.
pub fn parse_github_release_json(
    json: &str,
    current_version: &str,
    mode: InstallMode,
) -> Result<Option<UpdateReleaseInfo>, UpdaterError> {
    let release: GithubRelease = serde_json::from_str(json)?;
    if release.draft || release.prerelease {
        return Ok(None);
    }

    let current = parse_semver(current_version)?;
    let latest = parse_semver(&release.tag_name)?;
    if latest <= current {
        return Ok(None);
    }

    let version_str = latest.to_string();
    let asset_name = expected_asset_name(&version_str, mode);
    let asset = release
        .assets
        .iter()
        .find(|a| a.name == asset_name)
        .ok_or_else(|| UpdaterError::MissingAsset(asset_name.clone()))?;
    let checksums = release
        .assets
        .iter()
        .find(|a| a.name == CHECKSUMS_ASSET_NAME)
        .ok_or_else(|| UpdaterError::MissingAsset(CHECKSUMS_ASSET_NAME.to_owned()))?;
    let signature = release
        .assets
        .iter()
        .find(|a| a.name == SIGNATURE_ASSET_NAME)
        .ok_or_else(|| UpdaterError::MissingAsset(SIGNATURE_ASSET_NAME.to_owned()))?;

    let html_url = validate_github_https_url(&release.html_url)?;
    let asset_url = validate_github_https_url(&asset.browser_download_url)?;
    let checksums_url = validate_github_https_url(&checksums.browser_download_url)?;
    let signature_url = validate_github_https_url(&signature.browser_download_url)?;

    Ok(Some(UpdateReleaseInfo {
        version: version_str,
        tag_name: release.tag_name,
        release_notes: release.body.unwrap_or_default().trim().to_owned(),
        html_url: html_url.to_string(),
        asset_name: asset.name.clone(),
        asset_url: asset_url.to_string(),
        asset_size: asset.size,
        checksums_url: checksums_url.to_string(),
        signature_url: signature_url.to_string(),
        install_mode: mode,
    }))
}

/// Mengurai public key Minisign (format 1-baris base64 atau file `.pub` 2-baris).
fn decode_minisign_pubkey(pubkey_text: &str) -> Result<([u8; 8], [u8; 32]), UpdaterError> {
    let b64 = pubkey_text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("untrusted comment:"))
        .ok_or_else(|| UpdaterError::InvalidPublicKey("empty key".to_owned()))?;
    let raw = BASE64
        .decode(b64)
        .map_err(|e| UpdaterError::InvalidPublicKey(e.to_string()))?;
    if raw.len() != 42 {
        return Err(UpdaterError::InvalidPublicKey(format!(
            "expected 42 bytes, got {}",
            raw.len()
        )));
    }
    if &raw[0..2] != b"Ed" {
        return Err(UpdaterError::InvalidPublicKey(
            "unsupported key algorithm".to_owned(),
        ));
    }
    let mut key_id = [0u8; 8];
    key_id.copy_from_slice(&raw[2..10]);
    let mut pk = [0u8; 32];
    pk.copy_from_slice(&raw[10..42]);
    Ok((key_id, pk))
}

/// Memverifikasi tanda tangan **Minisign** (mendukung `Ed` murni maupun `ED`
/// pre-hashed BLAKE2b-512) beserta global signature pada `trusted comment`.
pub fn verify_minisign_signature(
    pubkey_text: &str,
    minisig_text: &str,
    data: &[u8],
) -> Result<(), UpdaterError> {
    let (pub_key_id, pub_key_bytes) = decode_minisign_pubkey(pubkey_text)?;

    let mut lines = minisig_text.lines().map(|l| l.trim_end_matches('\r'));
    let _untrusted = lines
        .next()
        .ok_or_else(|| UpdaterError::InvalidSignature("missing untrusted comment".to_owned()))?;
    let sig_b64 = lines
        .next()
        .ok_or_else(|| UpdaterError::InvalidSignature("missing signature line".to_owned()))?
        .trim();
    let trusted_line = lines
        .next()
        .ok_or_else(|| UpdaterError::InvalidSignature("missing trusted comment".to_owned()))?;
    let global_sig_b64 = lines
        .next()
        .ok_or_else(|| UpdaterError::InvalidSignature("missing global signature".to_owned()))?
        .trim();

    let trusted_comment = trusted_line
        .strip_prefix("trusted comment: ")
        .ok_or_else(|| {
            UpdaterError::InvalidSignature("invalid trusted comment prefix".to_owned())
        })?;

    let sig_raw = BASE64
        .decode(sig_b64)
        .map_err(|e| UpdaterError::InvalidSignature(format!("signature base64: {e}")))?;
    if sig_raw.len() != 74 {
        return Err(UpdaterError::InvalidSignature(format!(
            "expected 74 signature bytes, got {}",
            sig_raw.len()
        )));
    }
    let alg = &sig_raw[0..2];
    let sig_key_id = &sig_raw[2..10];
    let sig_bytes = &sig_raw[10..74];

    if sig_key_id != pub_key_id {
        return Err(UpdaterError::KeyIdMismatch);
    }

    let verifier = UnparsedPublicKey::new(&ED25519, &pub_key_bytes);
    match alg {
        b"Ed" => {
            verifier
                .verify(data, sig_bytes)
                .map_err(|_| UpdaterError::SignatureVerificationFailed)?;
        }
        b"ED" => {
            let digest = Blake2b512::digest(data);
            verifier
                .verify(&digest, sig_bytes)
                .map_err(|_| UpdaterError::SignatureVerificationFailed)?;
        }
        _ => {
            return Err(UpdaterError::InvalidSignature(
                "unsupported signature algorithm".to_owned(),
            ));
        }
    }

    let global_sig = BASE64
        .decode(global_sig_b64)
        .map_err(|e| UpdaterError::InvalidSignature(format!("global sig base64: {e}")))?;
    if global_sig.len() != 64 {
        return Err(UpdaterError::InvalidSignature(format!(
            "expected 64 global signature bytes, got {}",
            global_sig.len()
        )));
    }

    let mut global_msg = Vec::with_capacity(sig_bytes.len() + trusted_comment.len());
    global_msg.extend_from_slice(sig_bytes);
    global_msg.extend_from_slice(trusted_comment.as_bytes());
    verifier
        .verify(&global_msg, &global_sig)
        .map_err(|_| UpdaterError::SignatureVerificationFailed)?;

    Ok(())
}

/// Mengambil hash SHA-256 hex untuk `expected_filename` dari isi `SHA256SUMS.txt`.
pub fn parse_sha256sums(text: &str, expected_filename: &str) -> Result<String, UpdaterError> {
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(name_raw) = parts.next() else {
            continue;
        };
        let name = name_raw.trim_start_matches('*');
        if name == expected_filename
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Ok(hash.to_ascii_lowercase());
        }
    }
    Err(UpdaterError::ChecksumNotFound(expected_filename.to_owned()))
}

/// Menghitung SHA-256 file secara streaming dan membandingkannya dengan `expected_hex`.
pub fn verify_file_sha256(path: &Path, expected_hex: &str) -> Result<(), UpdaterError> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let actual: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let expected = expected_hex.trim().to_ascii_lowercase();
    if actual != expected {
        return Err(UpdaterError::ChecksumMismatch { expected, actual });
    }
    Ok(())
}

fn build_http_client(timeout: Duration) -> Result<reqwest::Client, UpdaterError> {
    Ok(reqwest::Client::builder()
        .user_agent(format!("NusaDisk/{APP_VERSION}"))
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 {
                return attempt.error("too many redirects");
            }
            if validate_github_https_url(attempt.url().as_str()).is_err() {
                return attempt.error("disallowed redirect host");
            }
            attempt.follow()
        }))
        .build()?)
}

/// Memeriksa rilis terbaru NusaDisk dari GitHub Releases API.
pub async fn check_latest_release(
    mode: InstallMode,
) -> Result<Option<UpdateReleaseInfo>, UpdaterError> {
    let client = build_http_client(REQUEST_TIMEOUT)?;
    let response = client
        .get(GITHUB_LATEST_RELEASE_API)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await?;
    // 404 dari /releases/latest berarti belum ada rilis publik yang dipublikasikan.
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let response = response.error_for_status()?;
    let json = response.text().await?;
    parse_github_release_json(&json, APP_VERSION, mode)
}

/// Tempat paket diunduh. AppImage diunduh ke foldernya sendiri: bisa diganti secara
/// atomik, dan pengguna lain tidak bisa menukar isinya setelah diverifikasi seperti di
/// `/tmp`.
fn download_path(
    mode: InstallMode,
    version: &str,
    asset_name: &str,
    appimage: Option<&Path>,
) -> Result<PathBuf, UpdaterError> {
    match mode {
        InstallMode::Installer | InstallMode::Portable => Ok(std::env::temp_dir()
            .join("NusaDisk-update")
            .join(version)
            .join(asset_name)),
        InstallMode::AppImage => appimage
            .map(|file| file.with_file_name(APPIMAGE_PART_NAME))
            .ok_or(UpdaterError::UnsupportedPlatform),
        InstallMode::LinkOnly => Err(UpdaterError::UnsupportedPlatform),
    }
}

/// Membuang unduhan yang tidak jadi dipasang. Dipanggil saat aplikasi dibuka.
#[cfg(target_os = "linux")]
pub fn remove_leftover_download() {
    if let Some(file) = appimage_path() {
        remove_download_beside(&file);
    }
}

/// Unduhan yang masih baru dibiarkan: bisa jadi milik NusaDisk lain yang terbuka.
#[cfg(target_os = "linux")]
fn remove_download_beside(appimage: &Path) {
    const LEFTOVER_AGE: Duration = Duration::from_secs(60 * 60);
    let part = appimage.with_file_name(APPIMAGE_PART_NAME);
    let age = fs::metadata(&part).and_then(|file| file.modified());
    let is_old = age.is_ok_and(|at| at.elapsed().is_ok_and(|age| age > LEFTOVER_AGE));
    if is_old && let Err(err) = fs::remove_file(&part) {
        warn!(?err, "failed to remove a leftover update download");
    }
}

/// Mengunduh `SHA256SUMS.txt`, `SHA256SUMS.txt.minisig`, dan paket pembaruan,
/// lalu memverifikasi tanda tangan Minisign **sebelum** mempercayai checksum SHA-256.
pub async fn download_and_verify_update(
    release: &UpdateReleaseInfo,
    pubkey: Option<&str>,
    on_progress: impl Fn(u64, u64) + Send + Sync,
) -> Result<PathBuf, UpdaterError> {
    let pubkey_str = pubkey
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .ok_or(UpdaterError::SigningKeyNotConfigured)?;

    validate_github_https_url(&release.checksums_url)?;
    validate_github_https_url(&release.signature_url)?;
    validate_github_https_url(&release.asset_url)?;

    let client = build_http_client(DOWNLOAD_TIMEOUT)?;
    let checksums_bytes = client
        .get(&release.checksums_url)
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    let sig_text = client
        .get(&release.signature_url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;

    verify_minisign_signature(pubkey_str, &sig_text, &checksums_bytes)?;
    let checksums_text = String::from_utf8_lossy(&checksums_bytes);
    let expected_sha256 = parse_sha256sums(&checksums_text, &release.asset_name)?;

    #[cfg(target_os = "linux")]
    let appimage = appimage_path();
    #[cfg(not(target_os = "linux"))]
    let appimage: Option<PathBuf> = None;
    let dest_path = download_path(
        release.install_mode,
        &release.version,
        &release.asset_name,
        appimage.as_deref(),
    )?;
    if let Some(dir) = dest_path.parent() {
        fs::create_dir_all(dir)?;
    }
    match fs::remove_file(&dest_path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err.into()),
        _ => {}
    }

    let result: Result<(), UpdaterError> = async {
        let resp = client
            .get(&release.asset_url)
            .send()
            .await?
            .error_for_status()?;
        let total = resp.content_length().unwrap_or(release.asset_size);
        let mut done = 0u64;
        // `create_new`: tidak pernah menulis ke berkas yang disiapkan pihak lain.
        let mut file = tokio::fs::File::create_new(&dest_path).await?;
        let mut stream = resp.bytes_stream();
        let mut last_reported = 0u64;
        while let Some(chunk) = stream.next().await {
            let bytes = chunk?;
            tokio::io::AsyncWriteExt::write_all(&mut file, &bytes).await?;
            done = done.saturating_add(bytes.len() as u64);
            if done.saturating_sub(last_reported) >= 256 * 1024 || (total > 0 && done >= total) {
                last_reported = done;
                on_progress(done, total);
            }
        }
        tokio::io::AsyncWriteExt::flush(&mut file).await?;
        drop(file);

        let verify_path = dest_path.clone();
        tokio::task::spawn_blocking(move || verify_file_sha256(&verify_path, &expected_sha256))
            .await
            .map_err(|e| UpdaterError::Io(std::io::Error::other(e.to_string())))??;
        Ok(())
    }
    .await;

    if let Err(err) = result {
        let _ = fs::remove_file(&dest_path);
        warn!(version = %release.version, ?err, "update download/verification failed");
        return Err(err);
    }

    info!(version = %release.version, asset = %release.asset_name, "update downloaded and verified");
    Ok(dest_path)
}

/// Meluncurkan pemasang pembaruan yang sudah terverifikasi (Installer atau helper
/// Portable), atau mengganti AppImage lalu membukanya lagi setelah proses ini selesai.
///
/// Pemanggil wajib melakukan pause transfer aktif & unmount drive virtual terlebih
/// dahulu, lalu segera menutup proses NusaDisk setelah fungsi ini berhasil.
pub fn launch_verified_update(verified_path: &Path, mode: InstallMode) -> Result<(), UpdaterError> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;

        match mode {
            InstallMode::Installer => {
                std::process::Command::new(verified_path)
                    .args(["/SILENT", "/CLOSEAPPLICATIONS", "/RESTARTAPPLICATIONS"])
                    .spawn()?;
                Ok(())
            }
            InstallMode::Portable => {
                let exe_path = std::env::current_exe()?;
                let install_dir = exe_path
                    .parent()
                    .ok_or_else(|| UpdaterError::Io(std::io::Error::other("no exe parent dir")))?;
                let exe_name = exe_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("nusadisk.exe");
                let update_root = std::env::temp_dir().join("NusaDisk-update");
                fs::create_dir_all(&update_root)?;
                let script_path = update_root.join("apply-portable-update.ps1");
                fs::write(&script_path, PORTABLE_UPDATE_SCRIPT)?;

                let old_pid = std::process::id().to_string();
                std::process::Command::new("powershell.exe")
                    .args([
                        "-NoProfile",
                        "-ExecutionPolicy",
                        "Bypass",
                        "-WindowStyle",
                        "Hidden",
                        "-File",
                    ])
                    .arg(&script_path)
                    .args(["-OldPid", &old_pid, "-ZipPath"])
                    .arg(verified_path)
                    .arg("-InstallDir")
                    .arg(install_dir)
                    .args(["-ExeName", exe_name])
                    .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
                    .spawn()?;
                Ok(())
            }
            InstallMode::AppImage | InstallMode::LinkOnly => Err(UpdaterError::UnsupportedPlatform),
        }
    }
    #[cfg(target_os = "linux")]
    {
        let target = appimage_path()
            .filter(|_| mode == InstallMode::AppImage)
            .ok_or(UpdaterError::UnsupportedPlatform)?;
        replace_appimage(verified_path, &target)?;
        restart_after(std::process::id(), &target)?;
        Ok(())
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = (verified_path, mode);
        Err(UpdaterError::UnsupportedPlatform)
    }
}

/// Mengganti `target` dengan `verified` di folder yang sama; namanya dipertahankan.
#[cfg(target_os = "linux")]
fn replace_appimage(verified: &Path, target: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let file = File::open(verified)?;
    file.set_permissions(fs::Permissions::from_mode(0o755))?;
    // Isinya harus sampai di disk dulu, supaya listrik padam tidak menyisakan berkas kosong.
    file.sync_all()?;
    fs::rename(verified, target)
}

/// Membuka `program` setelah proses `pid` selesai, paling lama 30 detik.
///
/// NusaDisk yang dibuka otomatis adalah layanan systemd, dan systemd sebelum 250
/// menghentikan semua proses di layanan itu begitu NusaDisk keluar. Karena itu
/// skripnya dipindahkan ke luar layanan selama `systemd-run` tersedia.
#[cfg(target_os = "linux")]
fn restart_after(pid: u32, program: &Path) -> std::io::Result<std::process::Child> {
    use std::process::{Command, Stdio};

    // Baris pertamanya menandakan skrip sudah berjalan, dan sudah di luar layanan.
    const SCRIPT: &str = "echo; exec >&2; i=0\n\
         while [ $i -lt 30 ] && kill -0 \"$2\" 2>/dev/null; do sleep 1; i=$((i + 1)); done\n\
         exec \"$1\"";
    let start = |mut shell: Command| {
        let mut child = shell
            .args(["-c", SCRIPT, "sh"])
            .arg(program)
            .arg(pid.to_string())
            .stdout(Stdio::piped())
            .spawn()?;
        if let Some(mut stdout) = child.stdout.take() {
            stdout.read_exact(&mut [0])?;
        }
        Ok(child)
    };
    let mut outside = Command::new("systemd-run");
    outside.args(["--user", "--scope", "--quiet", "--collect", "sh"]);
    start(outside).or_else(|_: std::io::Error| start(Command::new("sh")))
}

#[cfg(target_os = "windows")]
const PORTABLE_UPDATE_SCRIPT: &str = r#"param(
    [Parameter(Mandatory=$true)][int]$OldPid,
    [Parameter(Mandatory=$true)][string]$ZipPath,
    [Parameter(Mandatory=$true)][string]$InstallDir,
    [Parameter(Mandatory=$true)][string]$ExeName
)

$ErrorActionPreference = 'Stop'

# Tunggu proses NusaDisk lama keluar (maks 30 detik).
for ($i = 0; $i -lt 60; $i++) {
    $proc = Get-Process -Id $OldPid -ErrorAction SilentlyContinue
    if (-not $proc) { break }
    Start-Sleep -Milliseconds 500
}

$staging = Join-Path ([System.IO.Path]::GetDirectoryName($ZipPath)) 'staging'
if (Test-Path $staging) { Remove-Item -Recurse -Force $staging }
Expand-Archive -Path $ZipPath -DestinationPath $staging -Force

$exePath = Join-Path $InstallDir $ExeName
$oldExeBackup = "$exePath.old"
if (Test-Path $oldExeBackup) { Remove-Item -Force $oldExeBackup }

try {
    if (Test-Path $exePath) {
        Rename-Item -Path $exePath -NewName "$ExeName.old" -Force
    }
    Copy-Item -Path (Join-Path $staging '*') -Destination $InstallDir -Recurse -Force
    if (Test-Path $oldExeBackup) {
        Remove-Item -Force $oldExeBackup -ErrorAction SilentlyContinue
    }
} catch {
    if ((Test-Path $oldExeBackup) -and (-not (Test-Path $exePath))) {
        Rename-Item -Path $oldExeBackup -NewName $ExeName -Force -ErrorAction SilentlyContinue
    }
    throw
} finally {
    Remove-Item -Recurse -Force $staging -ErrorAction SilentlyContinue
    Remove-Item -Force $ZipPath -ErrorAction SilentlyContinue
}

if (Test-Path $exePath) {
    Start-Process -FilePath $exePath -WorkingDirectory $InstallDir
}
"#;

/// Mengembalikan waktu Unix saat ini dalam detik.
pub fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
#[path = "tests/updater.rs"]
mod tests;
