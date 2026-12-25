use super::*;

#[test]
fn build_qr_svg_produces_valid_svg_path() {
    let bytes = build_qr_svg("tg://login?token=TEST_TOKEN_URL_SAFE")
        .expect("QR SVG generation should succeed");
    let svg_text = String::from_utf8(bytes).expect("QR SVG should be valid UTF-8");
    assert!(svg_text.starts_with("<svg "));
    assert!(svg_text.contains("viewBox=\"0 0 "));
    assert!(svg_text.contains("<path d=\"M"));
    assert!(svg_text.ends_with("</svg>"));
}
