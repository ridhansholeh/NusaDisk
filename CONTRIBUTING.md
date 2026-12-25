# Panduan Kontribusi / Contributing Guide

Terima kasih telah tertarik berkontribusi pada **NusaDisk**!

## Prasyarat Pengembangan (Windows)

- Rust stable (edition 2024) + `rustfmt` & `clippy`
- Visual Studio Build Tools (C++ workload)
- Driver & SDK [WinFsp](https://winfsp.dev/)
- LLVM (`LIBCLANG_PATH=C:\Program Files\LLVM\bin`)

## Aturan & Standar Kode

1. **Arah dependensi workspace**: `core` dan `vfs` tidak boleh bergantung pada `gpui-kit`; crate fitur (`explorer`, `transfers`, `settings`) tidak boleh saling bergantung langsung ke internal sibling.
2. **Keamanan & Kriptografi**:
   - Dilarang mencetak `api_hash`, kode OTP, password 2FA, bot token, passphrase, atau Recovery Key ke log (`tracing`) maupun pesan error.
   - Gunakan `zeroize::Zeroizing` untuk buffer kunci dan rahasia di memori.
   - Jangan pernah melewati verifikasi tanda tangan Minisign pada auto-updater.
3. **i18n Lengkap**: Setiap string UI baru wajib punya kunci di `crates/shared/src/i18n.rs` dan teks **Bahasa Indonesia** (`i18n/id.rs`) serta **Bahasa Inggris** (`i18n/en.rs`), menggunakan karakter elipsis Unicode (`…`), bukan `...`.
4. **Tema**: Gunakan token semantik `cx.theme()` — warna literal hanya boleh berada di `crates/shared/src/theme.rs`.
5. **Tes unit**: Letakkan di `src/tests/<modul>.rs` pada crate-nya, lalu sambungkan dari `src/<modul>.rs` dengan `#[cfg(test)] #[path = "tests/<modul>.rs"] mod tests;` supaya kode dan tesnya tidak bertumpuk di satu file. Tes untuk submodul (misalnya `src/engine/run.rs`) masuk ke file tes induknya (`src/tests/engine.rs`).

## Pemeriksaan Sebelum Membuka PR

```powershell
$env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin"
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Dengan mengirimkan pull request, Anda setuju kontribusi Anda dilisensikan di bawah dual-license **`MIT OR Apache-2.0`**.

Branch `main` diproteksi untuk semua orang, termasuk admin: perubahan masuk lewat pull request dengan CI `Build & Test (Windows)` hijau, lalu **Squash and merge**. Push langsung, force-push, dan penghapusan `main` ditolak.

## Alur Rilis (Release Process)

NusaDisk menggunakan pola **rilis mingguan (*weekly release train*)** dengan pengembangan harian di branch `main`:

- **Jadwal rilis**: Akhir pekan (**Sabtu / Minggu**). Jika tidak ada perubahan yang berdampak ke pengguna di `## [Unreleased]`, rilis minggu tersebut dilewati.
- **Catatan perubahan harian**: Setiap fitur, perbaikan, atau perubahan penting yang masuk ke `main` wajib dicatat ringkas di bawah `## [Unreleased]` pada `CHANGELOG.md`.
- **Konvensi versi (SemVer `0.x.y`)**:
  - `0.MINOR.0` — rilis mingguan yang berisi fitur baru atau perubahan UX.
  - `0.MINOR.PATCH` — rilis mingguan khusus *bugfix*/*polish*, atau *hotfix* darurat tengah minggu (branch `hotfix/vX.Y.Z` dari tag stabil terakhir untuk *crash* fatal, risiko korup data, gagal mount WinFsp, isu keamanan, atau auto-updater rusak).
- **Pre-release / RC**: Gunakan suffix seperti `0.2.0-rc.1` untuk uji coba perubahan besar. Workflow rilis otomatis menandainya sebagai pre-release dan auto-updater stabil mengabaikannya.

### Memotong Rilis Lokal

Gunakan `scripts/cut-release.ps1` untuk validasi, bump versi (`Cargo.toml`, `Cargo.lock`, `installer/nusadisk.iss`), promosi `CHANGELOG.md`, pemeriksaan `fmt`/`clippy`/`test`, serta pembuatan commit rilis di branch `release/vX.Y.Z`:

```powershell
# Simulasi tanpa mengubah file atau git
pwsh -NoProfile -File scripts/cut-release.ps1 -Bump minor -DryRun

# Rilis mingguan berfitur (0.MINOR.0)
pwsh -NoProfile -File scripts/cut-release.ps1 -Bump minor

# Rilis bugfix / hotfix (0.MINOR.PATCH)
pwsh -NoProfile -File scripts/cut-release.ps1 -Bump patch

# Rilis pre-release / RC eksplisit
pwsh -NoProfile -File scripts/cut-release.ps1 -Version 0.2.0-rc.1
```

Buka PR dari branch `release/vX.Y.Z` ke `main` dan *Squash and merge* tanpa mengubah judul commit. Setelah itu, buat dan push tag dari `main` terbaru:

```powershell
git switch main && git pull --ff-only
pwsh -NoProfile -File scripts/cut-release.ps1 -Tag -Push
```

Di branch `hotfix/vX.Y.Z`, script tetap membuat commit dan tag sekaligus. Setelah rilis, bawa perubahan hotfix kembali ke `main` lewat PR.

Script **tidak** otomatis melakukan `git push` kecuali flag `-Push` diberikan secara eksplisit. Pushing tag `vX.Y.Z` akan memicu `.github/workflows/release.yml` untuk membangun, menandatangani dengan Minisign, dan memublikasikan rilis di GitHub Releases.
