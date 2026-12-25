use super::*;

/// PDF minimal; tiap halaman berupa `(isi MediaBox dan atribut lain, isi halaman)`.
pub(crate) fn sample_pdf(pages: &[(&str, &str)]) -> Vec<u8> {
    let kids: Vec<_> = (0..pages.len())
        .map(|n| format!("{} 0 R", 3 + n * 2))
        .collect();
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        format!(
            "<< /Type /Pages /Count {} /Kids [{}] >>",
            pages.len(),
            kids.join(" ")
        ),
    ];
    for (n, (attributes, content)) in pages.iter().enumerate() {
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R {attributes} /Contents {} 0 R >>",
            4 + n * 2
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ));
    }
    let mut pdf = "%PDF-1.7\n".to_owned();
    let mut xref = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for (n, object) in objects.iter().enumerate() {
        xref += &format!("{:010} 00000 n \n", pdf.len());
        pdf += &format!("{} 0 obj\n{object}\nendobj\n", n + 1);
    }
    let start = pdf.len();
    let trailer = format!("trailer\n<< /Size {} /Root 1 0 R", objects.len() + 1);
    format!("{pdf}{xref}{trailer} >>\nstartxref\n{start}\n%%EOF\n").into_bytes()
}

#[test]
fn renders_pages_to_opaque_bgra_at_the_requested_scale_and_rotation() {
    // Kotak merah di kiri atas; halaman kedua mendatar lewat /Rotate.
    let red = "1 0 0 rg 0 150 50 50 re f";
    let bytes = sample_pdf(&[
        ("/MediaBox [0 0 100 200]", red),
        ("/MediaBox [0 0 100 200] /Rotate 90", red),
    ]);
    let document = PdfDocument::open(bytes.into()).unwrap();
    assert_eq!(document.sizes(), [(100.0, 200.0), (200.0, 100.0)]);

    const RED: [u8; 4] = [0, 0, 255, 255];
    const WHITE: [u8; 4] = [255; 4];
    // Sudut kiri atas, kanan atas, kanan bawah, kiri bawah.
    let corners = |page, scale, turns| {
        let image = document.render(page, scale, turns).unwrap();
        let (right, bottom) = (image.width() - 5, image.height() - 5);
        let at = [(5, 5), (right, 5), (right, bottom), (5, bottom)];
        let colors = at.map(|(x, y)| image.get_pixel(x, y).0);
        (image.dimensions(), colors)
    };
    let upright = [RED, WHITE, WHITE, WHITE];
    assert_eq!(corners(0, 1.0, 0), ((100, 200), upright));
    assert_eq!(corners(0, 1.5, 0), ((150, 300), upright));
    // Diputar searah jarum jam, sudutnya ikut berpindah searah jarum jam.
    let turned = [WHITE, RED, WHITE, WHITE];
    assert_eq!(corners(0, 1.0, 1), ((200, 100), turned));
    assert_eq!(corners(1, 1.0, 0), ((200, 100), turned));
    assert_eq!(corners(0, 1.0, 2).1, [WHITE, WHITE, RED, WHITE]);
    assert_eq!(corners(0, 1.0, 3).1, [WHITE, WHITE, WHITE, RED]);

    assert!(document.render(2, 1.0, 0).is_err());
}

#[test]
fn extreme_pages_stay_within_the_texture_and_memory_limits() {
    let bytes = sample_pdf(&[
        ("/MediaBox [0 0 14400 14400]", ""),
        ("/MediaBox [0 0 14400 1]", ""),
    ]);
    let document = PdfDocument::open(bytes.into()).unwrap();
    for (page, scale) in [(0, 4.0), (1, 4.0), (1, 0.01), (0, 0.0), (0, f32::NAN)] {
        let image = document.render(page, scale, 0).unwrap();
        let (width, height) = image.dimensions();
        assert!(width >= 1 && height >= 1, "{page} {scale}");
        assert!(width.max(height) <= MAX_TEXTURE_SIDE, "{page} {scale}");
        assert!((width * height) as f32 <= MAX_PAGE_PIXELS, "{page} {scale}");
    }
}

#[test]
fn broken_and_locked_files_are_errors_instead_of_crashes() {
    let open = |bytes: Vec<u8>| PdfDocument::open(bytes.into()).map(|_| ());
    for bytes in [
        Vec::new(),
        b"bukan pdf".to_vec(),
        sample_pdf(&[]),
        sample_pdf(&[("/MediaBox [0 0 9 9]", "")])[..60].to_vec(),
    ] {
        assert!(matches!(open(bytes), Err(PdfError::Failed(_))));
    }

    // RC4 40-bit dengan verifikasi kata sandi yang tidak akan cocok.
    let zeros = "00".repeat(32);
    let encrypt = format!(
        " /ID [<00> <00>] /Encrypt << /Filter /Standard /V 1 /R 2 /P -4 /O <{zeros}> /U <{zeros}> >> >>\nstartxref"
    );
    let plain = String::from_utf8(sample_pdf(&[("/MediaBox [0 0 9 9]", "")])).unwrap();
    let locked = plain.replace(" >>\nstartxref", &encrypt).into_bytes();
    assert_eq!(open(locked), Err(PdfError::Locked));
}

#[test]
fn a_crash_inside_the_engine_becomes_an_error() {
    assert_eq!(on_large_stack(|| 7), Ok(7));
    assert!(on_large_stack(|| -> u8 { panic!("sengaja") }).is_err());
}
