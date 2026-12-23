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
const INNO_UNINSTALL_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{8E9A3F64-4F2B-4E1A-9D8C-7B2C1F5A0E31}_is1";
const INSTALLER_MARKER_FILE: &str = ".installed";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);

/// Mode distribusi binary NusaDisk yang sedang berjalan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstallMode {
    Installer,
    Portable,
}

impl InstallMode {
    pub fn as_label(self) -> &'static str {
        match self {
            Self::Installer => "Installer",
            Self::Portable => "Portable",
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
        message: String,
    },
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
    #[error("auto-update installation is only supported on Windows")]
    UnsupportedPlatform,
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

/// Mendeteksi apakah NusaDisk berjalan dari instalasi Inno Setup atau arsip Portable.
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
    #[cfg(not(target_os = "windows"))]
    {
        InstallMode::Portable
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

    let dest_dir = std::env::temp_dir()
        .join("NusaDisk-update")
        .join(&release.version);
    fs::create_dir_all(&dest_dir)?;
    let dest_path = dest_dir.join(&release.asset_name);

    let result: Result<(), UpdaterError> = async {
        let resp = client
            .get(&release.asset_url)
            .send()
            .await?
            .error_for_status()?;
        let total = resp.content_length().unwrap_or(release.asset_size);
        let mut done = 0u64;
        let mut file = tokio::fs::File::create(&dest_path).await?;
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

/// Meluncurkan pemasang pembaruan yang sudah terverifikasi (Installer atau helper Portable).
///
/// Pemanggil wajib melakukan pause transfer aktif & unmount drive WinFsp terlebih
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
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (verified_path, mode);
        Err(UpdaterError::UnsupportedPlatform)
    }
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
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    fn make_signed_fixture(
        data: &[u8],
        prehashed: bool,
        trusted_comment: &str,
    ) -> (String, String, Ed25519KeyPair) {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let key_id = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];

        let mut pub_raw = Vec::with_capacity(42);
        pub_raw.extend_from_slice(b"Ed");
        pub_raw.extend_from_slice(&key_id);
        pub_raw.extend_from_slice(kp.public_key().as_ref());
        let pub_b64 = BASE64.encode(pub_raw);

        let (alg, sig) = if prehashed {
            let digest = Blake2b512::digest(data);
            (b"ED", kp.sign(&digest))
        } else {
            (b"Ed", kp.sign(data))
        };

        let mut sig_raw = Vec::with_capacity(74);
        sig_raw.extend_from_slice(alg);
        sig_raw.extend_from_slice(&key_id);
        sig_raw.extend_from_slice(sig.as_ref());

        let mut global_msg = Vec::with_capacity(64 + trusted_comment.len());
        global_msg.extend_from_slice(sig.as_ref());
        global_msg.extend_from_slice(trusted_comment.as_bytes());
        let global_sig = kp.sign(&global_msg);

        let minisig = format!(
            "untrusted comment: signature from nusadisk test\n{}\ntrusted comment: {}\n{}\n",
            BASE64.encode(sig_raw),
            trusted_comment,
            BASE64.encode(global_sig.as_ref()),
        );
        (pub_b64, minisig, kp)
    }

    #[test]
    fn minisign_verifies_ed_and_prehashed_ed_signatures_and_rejects_tampering() {
        let payload = b"0123456789abcdef  NusaDisk-v0.2.0-windows-x64-setup.exe\n";

        let (pub_ed, sig_ed, _) = make_signed_fixture(payload, false, "timestamp:123 file:sums");
        verify_minisign_signature(&pub_ed, &sig_ed, payload).expect("Ed signature should verify");

        // Pubkey dalam format 2-baris .pub juga didukung.
        let pub_file = format!("untrusted comment: minisign public key\n{pub_ed}\n");
        verify_minisign_signature(&pub_file, &sig_ed, payload).expect("2-line pubkey ok");

        let (pub_pre, sig_pre, _) = make_signed_fixture(payload, true, "timestamp:456 file:sums");
        verify_minisign_signature(&pub_pre, &sig_pre, payload)
            .expect("ED prehashed signature should verify");

        // Tamper data -> gagal.
        let mut tampered_data = payload.to_vec();
        tampered_data[0] ^= 0x01;
        assert!(verify_minisign_signature(&pub_ed, &sig_ed, &tampered_data).is_err());

        // Tamper trusted comment -> global signature gagal.
        let tampered_comment = sig_ed.replace("timestamp:123", "timestamp:999");
        assert!(verify_minisign_signature(&pub_ed, &tampered_comment, payload).is_err());

        // Key mismatch -> ditolak.
        assert!(matches!(
            verify_minisign_signature(&pub_pre, &sig_ed, payload),
            Err(UpdaterError::SignatureVerificationFailed) | Err(UpdaterError::KeyIdMismatch)
        ));
    }

    #[test]
    fn sha256sums_parser_and_file_verification() {
        let dir = std::env::temp_dir().join(format!("nusadisk-sha256-{}", uuid::Uuid::now_v7()));
        fs::create_dir_all(&dir).unwrap();
        let file_path = dir.join("NusaDisk-v0.2.0-windows-x64-setup.exe");
        fs::write(&file_path, b"hello nusadisk release").unwrap();

        let digest = Sha256::digest(b"hello nusadisk release");
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        let sums = format!(
            "{hex}  NusaDisk-v0.2.0-windows-x64-setup.exe\n\
             0000000000000000000000000000000000000000000000000000000000000000 *other.zip\n"
        );

        let parsed = parse_sha256sums(&sums, "NusaDisk-v0.2.0-windows-x64-setup.exe").unwrap();
        assert_eq!(parsed, hex);
        verify_file_sha256(&file_path, &parsed).expect("matching sha256 should pass");
        assert!(matches!(
            verify_file_sha256(
                &file_path,
                "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"
            ),
            Err(UpdaterError::ChecksumMismatch { .. })
        ));
        assert!(matches!(
            parse_sha256sums(&sums, "missing.zip"),
            Err(UpdaterError::ChecksumNotFound(_))
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn semver_release_parsing_selects_installer_or_portable_and_skips_older_or_prerelease() {
        let json = r#"{
            "tag_name": "v0.2.0",
            "body": "Perbaikan performa dan stabilitas.",
            "html_url": "https://github.com/ridhansholeh/NusaDisk/releases/tag/v0.2.0",
            "draft": false,
            "prerelease": false,
            "assets": [
                {
                    "name": "NusaDisk-v0.2.0-windows-x64-setup.exe",
                    "browser_download_url": "https://github.com/ridhansholeh/NusaDisk/releases/download/v0.2.0/NusaDisk-v0.2.0-windows-x64-setup.exe",
                    "size": 123456
                },
                {
                    "name": "NusaDisk-v0.2.0-windows-x64-portable.zip",
                    "browser_download_url": "https://github.com/ridhansholeh/NusaDisk/releases/download/v0.2.0/NusaDisk-v0.2.0-windows-x64-portable.zip",
                    "size": 234567
                },
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://github.com/ridhansholeh/NusaDisk/releases/download/v0.2.0/SHA256SUMS.txt",
                    "size": 256
                },
                {
                    "name": "SHA256SUMS.txt.minisig",
                    "browser_download_url": "https://github.com/ridhansholeh/NusaDisk/releases/download/v0.2.0/SHA256SUMS.txt.minisig",
                    "size": 312
                }
            ]
        }"#;

        let inst = parse_github_release_json(json, "0.1.0", InstallMode::Installer)
            .unwrap()
            .expect("installer update expected");
        assert_eq!(inst.version, "0.2.0");
        assert_eq!(inst.asset_name, "NusaDisk-v0.2.0-windows-x64-setup.exe");

        let port = parse_github_release_json(json, "0.1.0", InstallMode::Portable)
            .unwrap()
            .expect("portable update expected");
        assert_eq!(port.asset_name, "NusaDisk-v0.2.0-windows-x64-portable.zip");

        // Versi sama atau lebih baru -> tidak ada update.
        assert!(
            parse_github_release_json(json, "0.2.0", InstallMode::Installer)
                .unwrap()
                .is_none()
        );
        assert!(
            parse_github_release_json(json, "0.3.0", InstallMode::Installer)
                .unwrap()
                .is_none()
        );

        // Prerelease dilewati.
        let prerelease_json = json.replace("\"prerelease\": false", "\"prerelease\": true");
        assert!(
            parse_github_release_json(&prerelease_json, "0.1.0", InstallMode::Installer)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn download_url_validation_rejects_http_and_foreign_hosts() {
        assert!(
            validate_github_https_url(
                "https://github.com/ridhansholeh/NusaDisk/releases/download/v0.2.0/app.exe"
            )
            .is_ok()
        );
        assert!(validate_github_https_url("https://objects.githubusercontent.com/abc/def").is_ok());
        assert!(
            validate_github_https_url(
                "http://github.com/ridhansholeh/NusaDisk/releases/download/v0.2.0/app.exe"
            )
            .is_err()
        );
        assert!(validate_github_https_url("https://evil.example.com/app.exe").is_err());
        assert!(validate_github_https_url("https://github.com.evil.com/app.exe").is_err());
    }
}
