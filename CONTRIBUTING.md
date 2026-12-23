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
3. **i18n Lengkap**: Setiap string UI baru wajib ditambahkan ke `crates/shared/src/i18n.rs` dalam **Bahasa Indonesia (`id`)** dan **Bahasa Inggris (`en`)**, menggunakan karakter elipsis Unicode (`…`), bukan `...`.
4. **Tema**: Gunakan token semantik `cx.theme()` — warna literal hanya boleh berada di `crates/shared/src/theme.rs`.

## Pemeriksaan Sebelum Membuka PR

```powershell
$env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin"
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Dengan mengirimkan pull request, Anda setuju kontribusi Anda dilisensikan di bawah dual-license **`MIT OR Apache-2.0`**.
