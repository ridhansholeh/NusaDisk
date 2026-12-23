<#
.SYNOPSIS
    Membuat keypair Minisign (Ed25519) lokal untuk menandatangani rilis NusaDisk.

.DESCRIPTION
    Private key (.key) TIDAK BOLEH di-commit ke Git. Simpan isinya sebagai
    GitHub Actions Secret bernama NUSADISK_SIGNING_KEY (dan password-nya di
    NUSADISK_SIGNING_PASSWORD jika menggunakan password).
    Public key dicetak di akhir untuk disalin ke GitHub Repository Variable
    NUSADISK_UPDATE_PUBKEY atau EMBEDDED_MINISIGN_PUBKEY di crates/core/src/updater.rs.
#>
[CmdletBinding()]
param(
    [string]$OutDir = "."
)

$ErrorActionPreference = "Stop"

if (-not (Get-Command minisign -ErrorAction SilentlyContinue)) {
    Write-Host "minisign tidak ditemukan di PATH." -ForegroundColor Yellow
    Write-Host "Pasang terlebih dahulu via winget:" -ForegroundColor Cyan
    Write-Host "  winget install jedisct1.minisign"
    exit 1
}

$pubPath = Join-Path $OutDir "nusadisk-release.pub"
$keyPath = Join-Path $OutDir "nusadisk-release.key"

if ((Test-Path $pubPath) -or (Test-Path $keyPath)) {
    Write-Host "File key sudah ada di $OutDir. Hapus/pindahkan dulu jika memang ingin rotasi key." -ForegroundColor Yellow
    exit 1
}

Write-Host "Membuat keypair Minisign Ed25519 di $OutDir..." -ForegroundColor Green

# Minisign 2+ memakai SLH-DSA secara default; gunakan -E bila tersedia agar
# menghasilkan kunci Ed25519 yang kompatibel dengan updater.rs & minisign 0.12.
$helpOutput = (minisign -h 2>&1 | Out-String)
if ($helpOutput -match '(?m)(^|\s)-E(\s|$|,)') {
    minisign -G -E -p $pubPath -s $keyPath
} else {
    minisign -G -p $pubPath -s $keyPath
}

if ($LASTEXITCODE -ne 0) {
    throw "minisign gagal membuat keypair (exit code $LASTEXITCODE)."
}

$pubLine = (Get-Content $pubPath | Where-Object { $_ -and -not $_.StartsWith("untrusted comment:") } | Select-Object -First 1).Trim()

if (-not $pubLine.StartsWith("RW")) {
    Write-Host "PERINGATAN: Public key tidak diawali 'RW' ($pubLine)." -ForegroundColor Red
    Write-Host "Updater NusaDisk & release workflow membutuhkan kunci Ed25519 (Minisign v1, awalan 'RW...')." -ForegroundColor Red
    Write-Host "Jika Anda memakai Minisign 2+, hapus kedua file lalu jalankan ulang dengan flag -E." -ForegroundColor Yellow
    exit 1
}

Write-Host ""
Write-Host "=== SELESAI (Format Ed25519 Terverifikasi) ===" -ForegroundColor Green
Write-Host "1. Public key (salin ke GitHub Variable NUSADISK_UPDATE_PUBKEY dan/atau crates/core/src/updater.rs):" -ForegroundColor Cyan
Write-Host "   $pubLine"
Write-Host ""
Write-Host "2. Secret key (salin SELURUH isi $keyPath, termasuk baris 'untrusted comment:', ke GitHub Secret NUSADISK_SIGNING_KEY):" -ForegroundColor Cyan
Write-Host "   Get-Content -Raw '$keyPath' | Set-Clipboard"
Write-Host ""
Write-Host "3. Jika Anda mengisi password saat generate key, simpan juga ke GitHub Secret NUSADISK_SIGNING_PASSWORD." -ForegroundColor Cyan
Write-Host "   (PENTING: jangan pernah commit file '$keyPath' ke repositori!)" -ForegroundColor Yellow
