use super::*;
use image::ImageError;
use image::error::{LimitError, LimitErrorKind};

#[test]
fn classifies_files_by_extension_before_mime() {
    use PreviewKind::*;
    for (mime, name, expected) in [
        (Some("image/jpeg"), "FOTO.JPG", Image),
        (None, "ikon.ico", Image),
        (Some("image/png"), "tanpa-ekstensi", Image),
        // Format gambar yang tidak bisa didekode.
        (Some("image/heic"), "foto.heic", Unsupported),
        (Some("image/tiff"), "pindai.tif", Unsupported),
        // `mime_guess` menyebut TypeScript sebagai video.
        (Some("video/vnd.dlna.mpeg-tts"), "main.ts", Text),
        (Some("image/svg+xml"), "logo.svg", Text),
        (None, ".gitignore", Text),
        (Some("text/x-anything"), "README", Text),
        (Some("application/json"), "data", Text),
        (Some("application/pdf"), "buku.pdf", Pdf),
        (Some("video/mp4"), "film.mp4", Video),
        (Some("audio/mpeg"), "lagu.mp3", Audio),
        (Some("application/zip"), "arsip.zip", Unsupported),
        (None, "tanpa-ekstensi", Unsupported),
    ] {
        assert_eq!(classify_preview_kind(mime, name), expected, "{name}");
    }
}

fn png(buffer: RgbaImage) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    buffer
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}

#[test]
fn decodes_to_bgra_rotates_clockwise_and_shrinks_oversized_images() {
    let (red, blue) = (Rgba([255, 0, 0, 255]), Rgba([0, 0, 255, 128]));
    let mut source = RgbaImage::from_pixel(2, 1, red);
    source.put_pixel(1, 0, blue);
    let picture = decode_image(&png(source)).unwrap();
    assert_eq!((picture.width, picture.height), (2, 1));
    let bgra = [[0, 0, 255, 255], [255, 0, 0, 128]].concat();
    assert_eq!(picture.image.as_bytes(0).unwrap(), bgra);

    // Merah di kiri menjadi merah di atas, bukan di bawah.
    let rotated = rotate_quarter(&picture.image).unwrap();
    assert_eq!((rotated.size(0).width.0, rotated.size(0).height.0), (1, 2));
    assert_eq!(rotated.as_bytes(0).unwrap(), bgra);

    let wide = decode_image(&png(RgbaImage::new(MAX_TEXTURE_SIDE * 2, 4))).unwrap();
    assert_eq!((wide.width, wide.height), (MAX_TEXTURE_SIDE * 2, 4));
    let size = wide.image.size(0);
    assert_eq!((size.width.0, size.height.0), (MAX_TEXTURE_SIDE as i32, 2));

    assert!(decode_image(b"bukan gambar").is_err());
}

#[test]
fn refuses_images_that_need_too_much_memory() {
    // BMP 24 bit 20.000 x 20.000: isinya 1,2 GB, padahal filenya hanya 54 byte.
    let side = 20_000u32.to_le_bytes();
    let mut bmp = b"BM\x36\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0".to_vec();
    bmp.extend([side, side].concat());
    bmp.extend([1, 0, 24, 0]);
    bmp.resize(54, 0);
    let too_large = LimitError::from_kind(LimitErrorKind::InsufficientMemory);
    let expected = ImageError::Limits(too_large).to_string();
    assert_eq!(decode_image(&bmp).err(), Some(expected));
}

#[test]
fn decodes_text_and_reports_bytes_that_are_not_utf8() {
    assert_eq!(
        decode_text("Halo é".as_bytes()),
        ("Halo é".to_owned(), true)
    );
    assert_eq!(decode_text(b"\xEF\xBB\xBFbom"), ("bom".to_owned(), true));
    assert_eq!(decode_text(b"caf\xE9"), ("caf\u{FFFD}".to_owned(), false));
}

#[test]
fn zooming_keeps_the_centre_of_the_stage_in_place() {
    // Dari muat di layar ke 4x: titik tengah gambar tetap di tengah.
    assert_eq!(centered_offset(100.0, 0.0, 50.0, 200.0), -50.0);
    // Tepi kiri terlihat, lalu diperbesar 2x di sekitar titik x = 50.
    assert_eq!(centered_offset(100.0, 0.0, 200.0, 400.0), -50.0);
    // Tidak pernah bergeser melewati tepi.
    assert_eq!(centered_offset(100.0, -100.0, 200.0, 80.0), 0.0);
    assert_eq!(centered_offset(100.0, -300.0, 400.0, 150.0), -50.0);
}
