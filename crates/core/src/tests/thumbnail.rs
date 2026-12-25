use super::*;
use image::{ImageBuffer, Rgb};
use uuid::Uuid;

#[test]
fn photo_thumbnail_webp_encrypt_store_decrypt_and_tamper_check() {
    let dir = std::env::temp_dir().join(format!("nusadisk-thumb-test-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    let img_path = dir.join("sample.png");

    let img = ImageBuffer::from_fn(400, 300, |x, y| {
        Rgb([(x % 256) as u8, (y % 256) as u8, 128])
    });
    img.save(&img_path).expect("save synthetic png");

    let (w, h, webp) = generate_photo_thumbnail_webp(&img_path).expect("webp ok");
    assert_eq!(w, 256);
    assert_eq!(h, 192);
    assert!(webp.starts_with(b"RIFF"));
    assert_eq!(&webp[8..12], b"WEBP");

    let root_key = RootKey::generate();
    let db = VaultDb::open_in_memory().unwrap();
    let node = db
        .create_file_node(None, "sample.png", 100, Some("image/png"), &[7u8; 32], 1000)
        .unwrap();

    let enc = encrypt_thumbnail(&root_key, &node.id, &webp).unwrap();
    db.upsert_thumbnail(&ThumbnailRecord {
        node_id: node.id.clone(),
        width: w,
        height: h,
        encrypted_webp: enc,
        updated_at: 1000,
    })
    .unwrap();

    let loaded = db.get_thumbnail(&node.id).unwrap().unwrap();
    let dec = decrypt_thumbnail(&root_key, &node.id, &loaded.encrypted_webp).unwrap();
    assert_eq!(dec, webp);

    // Tamper detection & wrong node_id AAD check.
    assert!(decrypt_thumbnail(&root_key, "wrong-node-id", &loaded.encrypted_webp).is_err());
    let mut tampered = loaded.encrypted_webp;
    let last = tampered.len() - 1;
    tampered[last] ^= 0xFF;
    assert!(decrypt_thumbnail(&root_key, &node.id, &tampered).is_err());

    let _ = std::fs::remove_dir_all(&dir);
}
