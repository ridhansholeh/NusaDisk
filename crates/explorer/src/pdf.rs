//! Perender halaman PDF. Hanya modul ini yang mengenal mesin PDF (`hayro`, Rust
//! murni), sehingga mesinnya bisa diganti tanpa menyentuh tampilan.

use std::sync::Arc;

use hayro::{
    PixmapSettings, RenderCache, RenderSettings,
    hayro_interpret::InterpreterSettings,
    hayro_syntax::{DecryptionError, LoadPdfError, Pdf},
    vello_cpu::color::palette::css::WHITE,
};
use image::{RgbaImage, imageops};
use zeroize::Zeroizing;

use crate::viewer::MAX_TEXTURE_SIDE;

/// Batas piksel satu halaman (128 MiB RAM), agar halaman sebesar poster yang
/// diperbesar tidak menghabiskan memori.
const MAX_PAGE_PIXELS: f32 = 32.0 * 1024.0 * 1024.0;
/// PDF bersarang dalam menghabiskan stack thread latar biasa (1 MiB) dan
/// kehabisan stack mematikan seluruh aplikasi.
const STACK_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, PartialEq)]
pub(crate) enum PdfError {
    /// Butuh kata sandi untuk dibuka.
    Locked,
    Failed(String),
}

pub(crate) struct PdfDocument {
    pdf: Pdf,
    /// Lebar dan tinggi tiap halaman dalam poin (1/72 inci).
    sizes: Vec<(f32, f32)>,
}

impl PdfDocument {
    pub(crate) fn open(bytes: Zeroizing<Vec<u8>>) -> Result<Self, PdfError> {
        on_large_stack(|| {
            // Tetap di dalam `Zeroizing`, jadi isinya dihapus dari RAM saat dibuang.
            let pdf = Pdf::new(Arc::new(bytes)).map_err(|err| match err {
                LoadPdfError::Decryption(DecryptionError::PasswordProtected) => PdfError::Locked,
                LoadPdfError::Decryption(err) => PdfError::Failed(err.to_string()),
                err => PdfError::Failed(err.to_string()),
            })?;
            let pages = pdf.pages().iter();
            let sizes: Vec<_> = pages.map(|page| page.render_dimensions()).collect();
            if sizes.is_empty() {
                return Err(PdfError::Failed("PDF has no pages".to_owned()));
            }
            Ok(Self { pdf, sizes })
        })
        .unwrap_or_else(|err| Err(PdfError::Failed(err)))
    }

    pub(crate) fn sizes(&self) -> &[(f32, f32)] {
        &self.sizes
    }

    /// Menggambar satu halaman pada `scale` piksel per poin, diputar `turns` kali
    /// 90° searah jarum jam. Pikselnya berurutan BGRA, sesuai tekstur GPUI.
    ///
    /// ponytail: font diurai ulang di tiap halaman; simpan `RenderCache` di thread
    /// tersendiri bila membalik halaman terasa lambat.
    pub(crate) fn render(&self, page: usize, scale: f32, turns: u8) -> Result<RgbaImage, String> {
        on_large_stack(|| {
            let page = self.pdf.pages().get(page).ok_or("page does not exist")?;
            let (width, height) = page.render_dimensions();
            let scale = safe_scale(width, height, scale);
            // Dibulatkan di sini karena mesinnya memotong pecahan piksel.
            let pixels = |points: f32| (points * scale).round().max(1.0);
            let settings = PixmapSettings {
                x_scale: (pixels(width) + 0.01) / width,
                y_scale: (pixels(height) + 0.01) / height,
                bg_color: WHITE,
            };
            let pixmap = hayro::render(
                page,
                &RenderCache::new(),
                &InterpreterSettings::default(),
                &RenderSettings::default(),
                &settings,
            );
            let (width, height) = (pixmap.width().into(), pixmap.height().into());
            // Latarnya putih penuh, jadi alfa pramultiplikasi tidak berpengaruh.
            let mut bytes = pixmap.data_as_u8_slice().to_vec();
            for pixel in bytes.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
            let image = RgbaImage::from_raw(width, height, bytes).ok_or("page is too large")?;
            Ok(match turns % 4 {
                0 => image,
                1 => imageops::rotate90(&image),
                2 => imageops::rotate180(&image),
                _ => imageops::rotate270(&image),
            })
        })?
    }
}

/// Membatasi skala agar hasilnya muat di tekstur GPU dan `MAX_PAGE_PIXELS`.
fn safe_scale(width: f32, height: f32, scale: f32) -> f32 {
    let by_side = MAX_TEXTURE_SIDE as f32 / width.max(height);
    let by_area = (MAX_PAGE_PIXELS / (width * height)).sqrt() * 0.999;
    // `max` juga mengganti NaN.
    scale.max(0.001).min(by_side).min(by_area)
}

/// Menjalankan pekerjaan mesin PDF di thread sendiri dan menunggunya. Mesin yang
/// panik karena file rusak menjadi `Err`, bukan mematikan pemanggil.
fn on_large_stack<T: Send>(work: impl FnOnce() -> T + Send) -> Result<T, String> {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("pdf".to_owned())
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, work)
            .map_err(|err| err.to_string())?
            .join()
            .map_err(|_| "PDF engine crashed".to_owned())
    })
}

#[cfg(test)]
pub(crate) mod tests {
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
}
