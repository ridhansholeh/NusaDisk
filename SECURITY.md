# Kebijakan Keamanan / Security Policy

## Versi yang Didukung

| Versi | Didukung |
| :--- | :--- |
| Rilis terbaru | Ya |
| Rilis sebelumnya | Tidak, perbarui ke rilis terbaru |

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
- **Sync beberapa perangkat (mulai `v0.3.0`)**: Catatan perubahan dienkripsi dengan XChaCha20-Poly1305 memakai kunci turunan Root Key dan terikat pada satu vault. Telegram tetap bisa melihat jumlah, ukuran, dan waktu pesannya. Semua perangkat yang bergabung memegang Root Key yang sama, jadi perangkat yang hilang atau disusupi berarti seluruh vault terbuka.
- **Backup folder (mulai `v0.3.0`)**: File diunggah terenkripsi seperti unggahan biasa. Daftar folder yang dipilih dan path lokalnya hanya tersimpan di komputer itu, tidak ikut cadangan indeks maupun sync.
- **Pembaruan otomatis**: Hanya mengunduh dari host HTTPS resmi GitHub, memverifikasi tanda tangan **Minisign (Ed25519)** atas `SHA256SUMS.txt.minisig` sebelum mempercayai checksum **SHA-256**.
- **Peringatan**: Tidak pernah ada mode upload plaintext. Jika Anda kehilangan Master Passphrase *dan* Recovery Key, data terenkripsi tidak dapat dipulihkan oleh siapa pun.
