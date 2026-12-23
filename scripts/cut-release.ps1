<#
.SYNOPSIS
    Mempersiapkan dan memotong rilis mingguan (atau hotfix) NusaDisk secara lokal.

.DESCRIPTION
    Menjalankan validasi pre-flight Git, menghitung versi target (SemVer),
    mempromosikan bagian ## [Unreleased] di CHANGELOG.md (memangkas sub-bagian kosong),
    memperbarui Cargo.toml, Cargo.lock, dan installer/nusadisk.iss, menjalankan
    pemeriksaan cargo fmt/clippy/test, lalu membuat commit dan annotated tag vX.Y.Z.

    Script tidak melakukan git push secara otomatis kecuali flag -Push diberikan.

.EXAMPLE
    pwsh -NoProfile -File scripts/cut-release.ps1 -Bump minor -DryRun
    pwsh -NoProfile -File scripts/cut-release.ps1 -Bump minor
    pwsh -NoProfile -File scripts/cut-release.ps1 -Bump patch
    pwsh -NoProfile -File scripts/cut-release.ps1 -Version 0.2.0-rc.1
#>
[CmdletBinding(DefaultParameterSetName = "ByBump")]
param(
    [Parameter(Mandatory, ParameterSetName = "ByBump")]
    [ValidateSet("minor", "patch")]
    [string]$Bump,

    [Parameter(Mandatory, ParameterSetName = "ByVersion")]
    [string]$Version,

    [switch]$DryRun,
    [switch]$SkipChecks,
    [switch]$AllowBranch,
    [switch]$AllowEmptyUnreleased,
    [switch]$Push
)

$ErrorActionPreference = "Stop"

$utf8NoBom = [System.Text.UTF8Encoding]::new($false)
$emDash = [char]0x2014

function Write-Utf8NoBom {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$Content
    )
    [System.IO.File]::WriteAllText($Path, $Content, $utf8NoBom)
}

function Get-LineEnding {
    param([Parameter(Mandatory)][string]$Text)
    if ($Text.Contains("`r`n")) { return "`r`n" }
    return "`n"
}

function Normalize-LineEndings {
    param(
        [Parameter(Mandatory)][string]$Text,
        [Parameter(Mandatory)][string]$NewLine
    )
    $lf = $Text -replace "`r`n", "`n"
    if ($NewLine -eq "`r`n") {
        return $lf -replace "`n", "`r`n"
    }
    return $lf
}

function Invoke-CheckedCommand {
    param(
        [Parameter(Mandatory)][string]$Description,
        [Parameter(Mandatory)][scriptblock]$Command
    )
    Write-Host ">> $Description..." -ForegroundColor Cyan
    & $Command
    if ($LASTEXITCODE -ne 0) {
        throw "$Description gagal (exit code $LASTEXITCODE)."
    }
}

$repoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $repoRoot
try {
    # 1. Pre-flight Git checks
    if (-not (Get-Command git -ErrorAction SilentlyContinue)) {
        throw "git tidak ditemukan di PATH."
    }

    $dirty = git status --porcelain
    if ($LASTEXITCODE -ne 0) {
        throw "Gagal memeriksa status Git di $repoRoot."
    }
    if (-not [string]::IsNullOrWhiteSpace(($dirty | Out-String))) {
        if ($DryRun) {
            Write-Warning "Working tree memiliki perubahan yang belum di-commit (dilanjutkan karena -DryRun)."
        } else {
            throw "Working tree tidak bersih. Commit atau stash perubahan terlebih dahulu sebelum memotong rilis."
        }
    }

    $branch = (git rev-parse --abbrev-ref HEAD).Trim()
    if ($LASTEXITCODE -ne 0) {
        throw "Gagal membaca branch Git saat ini."
    }
    $isAllowedBranch = ($branch -eq "main") -or ($branch -like "hotfix/*")
    if (-not $isAllowedBranch -and -not $AllowBranch) {
        throw "Rilis hanya boleh dipotong dari branch 'main' atau 'hotfix/*' (saat ini: '$branch'). Gunakan -AllowBranch untuk melewati pemeriksaan ini."
    }

    # 2. Baca & hitung versi
    $cargoPath = Join-Path $repoRoot "Cargo.toml"
    $cargoContent = [System.IO.File]::ReadAllText($cargoPath)
    $wsSectionPattern = '(?ms)(^\[workspace\.package\]\s*)(.*?)(?=^\[|\z)'
    $wsMatch = [regex]::Match($cargoContent, $wsSectionPattern)
    if (-not $wsMatch.Success) {
        throw "Tidak dapat menemukan bagian [workspace.package] pada Cargo.toml."
    }
    $wsBody = $wsMatch.Groups[2].Value
    $verMatch = [regex]::Match($wsBody, '(?m)^version\s*=\s*"([^"]+)"')
    if (-not $verMatch.Success) {
        throw "Tidak dapat menemukan field version di [workspace.package] pada Cargo.toml."
    }
    $currentVersion = $verMatch.Groups[1].Value

    $semverPattern = '^(\d+)\.(\d+)\.(\d+)(-[0-9A-Za-z.-]+)?$'
    $curSemver = [regex]::Match($currentVersion, $semverPattern)
    if (-not $curSemver.Success) {
        throw "Versi saat ini '$currentVersion' di Cargo.toml bukan SemVer yang valid."
    }
    $major = [int]$curSemver.Groups[1].Value
    $minor = [int]$curSemver.Groups[2].Value
    $patch = [int]$curSemver.Groups[3].Value
    $curPrerelease = $curSemver.Groups[4].Value

    if ($PSCmdlet.ParameterSetName -eq "ByBump") {
        if (-not [string]::IsNullOrEmpty($curPrerelease)) {
            throw "Versi saat ini '$currentVersion' memiliki suffix pre-release ('$curPrerelease'). Gunakan -Version secara eksplisit."
        }
        if ($Bump -eq "minor") {
            $targetVersion = "$major.$($minor + 1).0"
        } else {
            $targetVersion = "$major.$minor.$($patch + 1)"
        }
    } else {
        $targetVersion = $Version.Trim().TrimStart('v')
        if ($targetVersion -notmatch '^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$') {
            throw "Versi target '$Version' tidak valid. Gunakan format X.Y.Z atau X.Y.Z-rc.1."
        }
    }

    if ($targetVersion -eq $currentVersion) {
        throw "Versi target sama dengan versi saat ini ($currentVersion)."
    }

    $tagName = "v$targetVersion"
    $isPrerelease = $targetVersion -match '-'

    git rev-parse -q --verify "refs/tags/$tagName" *> $null
    if ($LASTEXITCODE -eq 0) {
        throw "Tag Git '$tagName' sudah ada di repositori."
    }

    # 3. Validasi & pangkas bagian ## [Unreleased] di CHANGELOG.md
    $changelogPath = Join-Path $repoRoot "CHANGELOG.md"
    $changelogContent = [System.IO.File]::ReadAllText($changelogPath)
    $changelogNewLine = Get-LineEnding $changelogContent

    $escapedTarget = [regex]::Escape($targetVersion)
    if ([regex]::IsMatch($changelogContent, "(?m)^## \[$escapedTarget\]")) {
        throw "Bagian '## [$targetVersion]' sudah ada di CHANGELOG.md."
    }

    $unreleasedPattern = '(?ms)^## \[Unreleased\][^\r\n]*\r?\n(.*?)(?=^## \[|\z)'
    $unreleasedMatch = [regex]::Match($changelogContent, $unreleasedPattern)
    if (-not $unreleasedMatch.Success) {
        throw "Bagian '## [Unreleased]' tidak ditemukan di CHANGELOG.md."
    }

    $rawUnreleased = $unreleasedMatch.Groups[1].Value -replace "`r`n", "`n"
    $lines = $rawUnreleased -split "`n"

    $introLines = [System.Collections.Generic.List[string]]::new()
    $sections = [System.Collections.Generic.List[object]]::new()
    $currentHeading = $null
    $currentBody = [System.Collections.Generic.List[string]]::new()

    foreach ($line in $lines) {
        if ($line -match '^###\s+(.+)$') {
            if ($null -ne $currentHeading) {
                $sections.Add([pscustomobject]@{
                    Heading = $currentHeading
                    Body    = [string[]]$currentBody.ToArray()
                })
            }
            $currentHeading = $line.TrimEnd()
            $currentBody = [System.Collections.Generic.List[string]]::new()
        } elseif ($null -eq $currentHeading) {
            $introLines.Add($line.TrimEnd())
        } else {
            $currentBody.Add($line.TrimEnd())
        }
    }
    if ($null -ne $currentHeading) {
        $sections.Add([pscustomobject]@{
            Heading = $currentHeading
            Body    = [string[]]$currentBody.ToArray()
        })
    }

    $hasIntroContent = ($introLines | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }).Count -gt 0
    $nonEmptySections = [System.Collections.Generic.List[object]]::new()
    foreach ($sec in $sections) {
        $hasContent = ($sec.Body | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }).Count -gt 0
        if ($hasContent) {
            $nonEmptySections.Add($sec)
        }
    }

    $hasAnyUnreleasedContent = $hasIntroContent -or ($nonEmptySections.Count -gt 0)
    if (-not $hasAnyUnreleasedContent -and -not $AllowEmptyUnreleased) {
        throw "Bagian '## [Unreleased]' di CHANGELOG.md kosong. Catat perubahan terlebih dahulu (atau lewati rilis minggu ini). Gunakan -AllowEmptyUnreleased bila memang disengaja."
    }

    $prunedParts = [System.Collections.Generic.List[string]]::new()
    if ($hasIntroContent) {
        $trimmedIntro = ($introLines -join "`n").Trim()
        if (-not [string]::IsNullOrWhiteSpace($trimmedIntro)) {
            $prunedParts.Add($trimmedIntro)
        }
    }
    foreach ($sec in $nonEmptySections) {
        $trimmedBody = ($sec.Body -join "`n").Trim()
        $prunedParts.Add("$($sec.Heading)`n$trimmedBody")
    }

    $releaseDate = Get-Date -Format "yyyy-MM-dd"
    $prunedNotes = $prunedParts -join "`n`n"
    if ([string]::IsNullOrWhiteSpace($prunedNotes)) {
        $prunedNotes = "Pembaruan pemeliharaan NusaDisk v$targetVersion."
    }

    $newChangelogBlockLf = @(
        "## [Unreleased]",
        "",
        "### Ditambahkan",
        "",
        "### Diubah",
        "",
        "### Diperbaiki",
        "",
        "### Keamanan",
        "",
        "## [$targetVersion] $emDash $releaseDate",
        "",
        $prunedNotes,
        "",
        ""
    ) -join "`n"

    # 4. Validasi installer/nusadisk.iss
    $issPath = Join-Path $repoRoot "installer\nusadisk.iss"
    $issContent = [System.IO.File]::ReadAllText($issPath)
    $issPattern = '(?m)^(\s*#define\s+AppVersion\s+)"[^"]+"'
    if (-not [regex]::IsMatch($issContent, $issPattern)) {
        throw "Tidak dapat menemukan '#define AppVersion' di installer/nusadisk.iss."
    }

    # 5. Dry-run preview
    if ($DryRun) {
        Write-Host ""
        Write-Host "=== DRY RUN: Rilis NusaDisk $tagName ===" -ForegroundColor Green
        Write-Host "Branch       : $branch"
        Write-Host "Versi        : $currentVersion -> $targetVersion"
        Write-Host "Tag          : $tagName"
        Write-Host "Pre-release  : $isPrerelease"
        Write-Host "File diubah  : Cargo.toml, Cargo.lock, installer/nusadisk.iss, CHANGELOG.md"
        Write-Host ""
        Write-Host "--- Pratinjau Release Notes ---" -ForegroundColor Cyan
        Write-Host "## [$targetVersion] $emDash $releaseDate"
        Write-Host ""
        Write-Host $prunedNotes
        Write-Host "-------------------------------" -ForegroundColor Cyan
        Write-Host ""
        Write-Host "Perintah Git yang akan dijalankan (tanpa -DryRun):" -ForegroundColor Yellow
        Write-Host "  git add Cargo.toml Cargo.lock installer/nusadisk.iss CHANGELOG.md"
        Write-Host "  git commit -m `"chore(release): $tagName`""
        Write-Host "  git tag -a `"$tagName`" -m `"NusaDisk $tagName`""
        if ($Push) {
            Write-Host "  git push origin $branch --follow-tags"
        } else {
            Write-Host "  (Manual) git push origin $branch --follow-tags"
        }
        exit 0
    }

    # 6. Terapkan perubahan file (pertahankan line ending asli & UTF-8 tanpa BOM)
    $wsVerRegex = [regex]::new('(?m)^version\s*=\s*"[^"]+"')
    $updatedWsBody = $wsVerRegex.Replace($wsBody, "version = `"$targetVersion`"", 1)
    $updatedCargo = $cargoContent.Substring(0, $wsMatch.Groups[2].Index) +
        $updatedWsBody +
        $cargoContent.Substring($wsMatch.Groups[2].Index + $wsMatch.Groups[2].Length)
    Write-Utf8NoBom -Path $cargoPath -Content $updatedCargo

    $issRegex = [regex]::new($issPattern)
    $updatedIss = $issRegex.Replace($issContent, "`${1}`"$targetVersion`"", 1)
    Write-Utf8NoBom -Path $issPath -Content $updatedIss

    $newChangelogBlock = Normalize-LineEndings -Text $newChangelogBlockLf -NewLine $changelogNewLine
    $updatedChangelog = $changelogContent.Substring(0, $unreleasedMatch.Index) +
        $newChangelogBlock +
        $changelogContent.Substring($unreleasedMatch.Index + $unreleasedMatch.Length)
    Write-Utf8NoBom -Path $changelogPath -Content $updatedChangelog

    Write-Host "File versi & changelog diperbarui ke $targetVersion." -ForegroundColor Green

    # 7. Sinkronkan Cargo.lock & jalankan pemeriksaan
    if ([string]::IsNullOrWhiteSpace($env:LIBCLANG_PATH) -and (Test-Path "C:\Program Files\LLVM\bin\libclang.dll")) {
        $env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin"
    }

    try {
        Write-Host ">> Menyinkronkan Cargo.lock..." -ForegroundColor Cyan
        cargo metadata --format-version 1 --offline | Out-Null
        if ($LASTEXITCODE -ne 0) {
            Write-Warning "cargo metadata --offline gagal; mencoba ulang tanpa --offline..."
            cargo metadata --format-version 1 | Out-Null
            if ($LASTEXITCODE -ne 0) {
                throw "Gagal menyinkronkan Cargo.lock (exit code $LASTEXITCODE)."
            }
        }

        if ($SkipChecks) {
            Write-Warning "Pemeriksaan fmt/clippy/test dilewati karena flag -SkipChecks."
        } else {
            Invoke-CheckedCommand -Description "cargo fmt --all -- --check" -Command {
                cargo fmt --all -- --check
            }
            Invoke-CheckedCommand -Description "cargo clippy --workspace --all-targets --no-deps -- -D warnings" -Command {
                cargo clippy --workspace --all-targets --no-deps -- -D warnings
            }
            Invoke-CheckedCommand -Description "cargo test --workspace" -Command {
                cargo test --workspace
            }
        }
    } catch {
        Write-Host ""
        Write-Host "ERROR: $_" -ForegroundColor Red
        Write-Host "Commit dan tag belum dibuat. Untuk mengembalikan perubahan file, jalankan:" -ForegroundColor Yellow
        Write-Host "  git checkout -- Cargo.toml Cargo.lock installer/nusadisk.iss CHANGELOG.md"
        exit 1
    }

    # 8. Commit & Annotated Tag
    Invoke-CheckedCommand -Description "Staging file rilis" -Command {
        git add Cargo.toml Cargo.lock installer/nusadisk.iss CHANGELOG.md
    }
    Invoke-CheckedCommand -Description "Membuat commit rilis" -Command {
        git commit -m "chore(release): $tagName"
    }
    Invoke-CheckedCommand -Description "Membuat annotated tag $tagName" -Command {
        git tag -a $tagName -m "NusaDisk $tagName"
    }

    Write-Host ""
    git show --stat HEAD

    # 9. Push opsional atau instruksi lanjutan
    if ($Push) {
        Invoke-CheckedCommand -Description "Push branch $branch dan tag $tagName ke origin" -Command {
            git push origin $branch --follow-tags
        }
        Write-Host ""
        Write-Host "=== Rilis $tagName telah di-push ke origin ===" -ForegroundColor Green
    } else {
        Write-Host ""
        Write-Host "=== Rilis lokal $tagName siap ===" -ForegroundColor Green
        Write-Host "Langkah berikutnya untuk memublikasikan rilis:" -ForegroundColor Cyan
        Write-Host "  git push origin $branch --follow-tags"
    }

    if ($isPrerelease) {
        Write-Host "Catatan: Tag '$tagName' mengandung '-' sehingga GitHub Actions menandainya sebagai pre-release (diabaikan auto-updater stabil)." -ForegroundColor Yellow
    } else {
        Write-Host "Catatan: Pushing tag '$tagName' memicu .github/workflows/release.yml dan akan memublikasikan rilis stabil ke GitHub Releases & auto-updater." -ForegroundColor Cyan
    }
} finally {
    Pop-Location
}
