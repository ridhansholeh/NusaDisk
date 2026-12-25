use super::*;

#[test]
fn root_key_debug_is_redacted() {
    let key = RootKey::from_bytes([0xAB; KEY_LEN]);
    let dbg = format!("{key:?}");
    assert_eq!(dbg, "RootKey([REDACTED])");
    assert!(!dbg.contains("171"));
    assert!(!dbg.to_ascii_lowercase().contains("ab"));
}

#[test]
fn argon2id_wrap_unwrap_and_rewrap_default_and_fast() {
    let root = RootKey::generate();
    let fast = KdfParams::fast_for_tests();

    let wrapped = wrap_root_key(&root, b"rahasia-kuat-2026", fast).expect("wrap ok");
    let unwrapped = unwrap_root_key(&wrapped, b"rahasia-kuat-2026").expect("unwrap ok");
    assert_eq!(unwrapped.as_bytes(), root.as_bytes());

    assert!(matches!(
        unwrap_root_key(&wrapped, b"passphrase-salah"),
        Err(CryptoError::DecryptionFailed)
    ));

    let rewrapped = rewrap_root_key(&wrapped, b"rahasia-kuat-2026", b"passphrase-baru", fast)
        .expect("rewrap ok");
    assert!(unwrap_root_key(&rewrapped, b"rahasia-kuat-2026").is_err());
    let unwrapped_new = unwrap_root_key(&rewrapped, b"passphrase-baru").expect("new ok");
    assert_eq!(unwrapped_new.as_bytes(), root.as_bytes());

    // Verifikasi parameter default produksi (64 MiB, t=3, p=4).
    let default_params = KdfParams::default();
    assert_eq!(default_params.memory_kib, 65_536);
    assert_eq!(default_params.iterations, 3);
    assert_eq!(default_params.parallelism, 4);
    let prod_wrapped = wrap_root_key(&root, b"prod-pass", default_params).expect("prod wrap");
    let prod_unwrapped = unwrap_root_key(&prod_wrapped, b"prod-pass").expect("prod unwrap");
    assert_eq!(prod_unwrapped.as_bytes(), root.as_bytes());
}

#[test]
fn recovery_key_round_trip_and_tamper_detection() {
    let root = RootKey::generate();
    let formatted = format_recovery_key(&root);
    let groups: Vec<&str> = formatted.split('-').collect();
    assert_eq!(groups.len(), 14);
    assert!(groups.iter().all(|g| g.len() == 4));

    // Lowercase tanpa strip & dengan spasi tetap valid.
    let messy = formatted.to_ascii_lowercase().replace('-', " ");
    let parsed = parse_recovery_key(&messy).expect("messy parse ok");
    assert_eq!(parsed.as_bytes(), root.as_bytes());

    // Checksum mismatch saat 1 karakter diubah.
    let mut tampered = formatted.as_bytes().to_vec();
    tampered[0] = if tampered[0] == b'A' { b'B' } else { b'A' };
    let tampered_str = String::from_utf8(tampered).unwrap();
    assert_eq!(
        parse_recovery_key(&tampered_str),
        Err(CryptoError::RecoveryKeyChecksumMismatch)
    );

    // Karakter di luar alphabet Base32 ditolak.
    let bad = "0".repeat(RECOVERY_B32_LEN);
    assert_eq!(
        parse_recovery_key(&bad),
        Err(CryptoError::InvalidRecoveryKey)
    );
}

#[test]
fn ndkb_multi_block_round_trip_and_security_checks() {
    let root = RootKey::generate();
    let blob_id = [0x11u8; BLOB_ID_LEN];
    let other_blob_id = [0x22u8; BLOB_ID_LEN];
    let nonce_prefix = [0x33u8; NONCE_PREFIX_LEN];
    let dek = derive_blob_dek(&root, &blob_id);

    // 2 blok penuh + ~512 KiB blok final (> 2.5 MiB).
    let tail_len = 512 * 1024;
    let total_len = PLAINTEXT_BLOCK_SIZE * 2 + tail_len;
    let data: Vec<u8> = (0..total_len).map(|i| (i % 251) as u8).collect();
    assert_eq!(block_count_for_plaintext(total_len as u64), 3);
    assert_eq!(
        ciphertext_size_for_plaintext(total_len as u64),
        total_len as u64 + 3 * POLY1305_TAG_SIZE as u64
    );

    let b0 = encrypt_block(
        &dek,
        &blob_id,
        &nonce_prefix,
        0,
        false,
        &data[..PLAINTEXT_BLOCK_SIZE],
    )
    .expect("block 0 encrypt");
    let b1 = encrypt_block(
        &dek,
        &blob_id,
        &nonce_prefix,
        1,
        false,
        &data[PLAINTEXT_BLOCK_SIZE..PLAINTEXT_BLOCK_SIZE * 2],
    )
    .expect("block 1 encrypt");
    let b2 = encrypt_block(
        &dek,
        &blob_id,
        &nonce_prefix,
        2,
        true,
        &data[PLAINTEXT_BLOCK_SIZE * 2..],
    )
    .expect("block 2 encrypt");

    assert_eq!(b0.len(), CIPHERTEXT_BLOCK_SIZE);
    assert_eq!(b1.len(), CIPHERTEXT_BLOCK_SIZE);
    assert_eq!(b2.len(), tail_len + POLY1305_TAG_SIZE);

    let d0 = decrypt_block(&dek, &blob_id, &nonce_prefix, 0, false, &b0).expect("d0");
    let d1 = decrypt_block(&dek, &blob_id, &nonce_prefix, 1, false, &b1).expect("d1");
    let d2 = decrypt_block(&dek, &blob_id, &nonce_prefix, 2, true, &b2).expect("d2");
    assert_eq!(d0, &data[..PLAINTEXT_BLOCK_SIZE]);
    assert_eq!(d1, &data[PLAINTEXT_BLOCK_SIZE..PLAINTEXT_BLOCK_SIZE * 2]);
    assert_eq!(d2, &data[PLAINTEXT_BLOCK_SIZE * 2..]);

    // Bit-flip pada ciphertext terdeteksi.
    let mut flipped = b1.clone();
    flipped[128] ^= 0x01;
    assert_eq!(
        decrypt_block(&dek, &blob_id, &nonce_prefix, 1, false, &flipped),
        Err(CryptoError::DecryptionFailed)
    );

    // Bit-flip pada tag Poly1305 terdeteksi.
    let mut flipped_tag = b2.clone();
    let last = flipped_tag.len() - 1;
    flipped_tag[last] ^= 0x80;
    assert_eq!(
        decrypt_block(&dek, &blob_id, &nonce_prefix, 2, true, &flipped_tag),
        Err(CryptoError::DecryptionFailed)
    );

    // Block-swap attack (dekripsi blok 0 sebagai blok 1) gagal.
    assert_eq!(
        decrypt_block(&dek, &blob_id, &nonce_prefix, 1, false, &b0),
        Err(CryptoError::DecryptionFailed)
    );

    // Substitusi blob_id gagal.
    assert_eq!(
        decrypt_block(&dek, &other_blob_id, &nonce_prefix, 0, false, &b0),
        Err(CryptoError::DecryptionFailed)
    );

    // Truncation attack (menandai blok non-final sebagai final) gagal.
    assert_eq!(
        decrypt_block(&dek, &blob_id, &nonce_prefix, 0, true, &b0),
        Err(CryptoError::DecryptionFailed)
    );
}

#[test]
fn empty_file_round_trip() {
    let root = RootKey::generate();
    let blob_id = [0x44u8; BLOB_ID_LEN];
    let nonce_prefix = [0x55u8; NONCE_PREFIX_LEN];
    let dek = derive_blob_dek(&root, &blob_id);

    assert_eq!(block_count_for_plaintext(0), 1);
    assert_eq!(ciphertext_size_for_plaintext(0), POLY1305_TAG_SIZE as u64);

    let ct = encrypt_block(&dek, &blob_id, &nonce_prefix, 0, true, &[]).expect("empty enc");
    assert_eq!(ct.len(), POLY1305_TAG_SIZE);
    let pt = decrypt_block(&dek, &blob_id, &nonce_prefix, 0, true, &ct).expect("empty dec");
    assert!(pt.is_empty());
}

#[test]
fn seek_offset_boundaries_are_o1_aligned() {
    assert_eq!(
        locate_plaintext_offset(0),
        BlockLocation {
            block_index: 0,
            in_block_offset: 0,
            ciphertext_offset: 0,
        }
    );
    assert_eq!(
        locate_plaintext_offset(1_048_559),
        BlockLocation {
            block_index: 0,
            in_block_offset: 1_048_559,
            ciphertext_offset: 0,
        }
    );
    assert_eq!(
        locate_plaintext_offset(1_048_560),
        BlockLocation {
            block_index: 1,
            in_block_offset: 0,
            ciphertext_offset: 1_048_576,
        }
    );
    assert_eq!(
        locate_plaintext_offset(2 * 1_048_560 + 123),
        BlockLocation {
            block_index: 2,
            in_block_offset: 123,
            ciphertext_offset: 2 * 1_048_576,
        }
    );
}

#[test]
fn subkeys_are_domain_separated() {
    let root = RootKey::generate();
    let blob_id = [0xAA; BLOB_ID_LEN];
    let blob_dek = derive_blob_dek(&root, &blob_id);
    let index_key = derive_index_key(&root);
    let thumb_dek = derive_thumbnail_dek(&root, "node-123");

    assert_ne!(blob_dek.as_ref(), index_key.as_ref());
    assert_ne!(blob_dek.as_ref(), thumb_dek.as_ref());
    assert_ne!(index_key.as_ref(), thumb_dek.as_ref());
}
