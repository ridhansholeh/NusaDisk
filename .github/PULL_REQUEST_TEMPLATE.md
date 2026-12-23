## Ringkasan / Summary

Jelaskan secara singkat perubahan pada PR ini dan alasan teknisnya.

## Daftar Periksa / Checklist

- [ ] `cargo fmt --all -- --check` lulus
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` lulus (0 warning)
- [ ] `cargo test --workspace` lulus
- [ ] Tidak ada rahasia/kredensial (`api_hash`, token, passphrase, key) yang ter-log atau ter-commit
- [ ] String UI baru sudah memiliki terjemahan lengkap **`id` dan `en`** tanpa `...` ASCII
