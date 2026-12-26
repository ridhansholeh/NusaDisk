# Kebijakan Keamanan / Security Policy

## Versi yang Didukung

| Versi | Didukung |
| :--- | :--- |
| `0.2.x` | Ya |
| `0.1.x` | Tidak, perbarui ke `0.2.x` |

## Melaporkan Kerentanan

**Jangan** melaporkan kerentanan keamanan melalui GitHub Issue publik.

Laporkan secara privat melalui **GitHub Security Advisories** pada repositori ini:
`https://github.com/ridhansholeh/NusaDisk/security/advisories/new`

Sertakan:
- Deskripsi kerentanan dan potensi dampaknya
- Langkah reproduksi minimal (tanpa kredensial/data pribadi)
- Versi NusaDisk, sistem operasi (versi Windows atau distro Linux), dan WinFsp bila di Windows

## Model Keamanan NusaDisk

- **Enkripsi client-side wajib (`NDKB` v1)**: XChaCha20-Poly1305 (blok 1 MiB) + Argon2id (64 MiB) + BLAKE3 per-blob DEK + AAD anti-tamper & anti-truncation.
- **Kredensial lokal**: Sesi MTProto & token Bot Pool dienkripsi menggunakan **Windows DPAPI** (terikat akun pengguna Windows). Di Linux, keduanya dienkripsi dengan XChaCha20-Poly1305 memakai kunci acak yang disimpan di **Secret Service** (GNOME Keyring, KWallet, atau KeePassXC); tanpa layanan itu, login ditolak.
- **Pembaruan otomatis**: Hanya mengunduh dari host HTTPS resmi GitHub, memverifikasi tanda tangan **Minisign (Ed25519)** atas `SHA256SUMS.txt.minisig` sebelum mempercayai checksum **SHA-256**.
- **Peringatan**: Tidak pernah ada mode upload plaintext. Jika Anda kehilangan Master Passphrase *dan* Recovery Key, data terenkripsi tidak dapat dipulihkan oleh siapa pun.
