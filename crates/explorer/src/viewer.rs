//! Penampil file di dalam aplikasi: gambar, teks/kode, dan kartu info untuk
//! format lain. Isi file hanya berada di RAM selama penampil terbuka.

mod render;

use std::borrow::Cow;
use std::io::Cursor;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::dialog::Cancel;
use gpui_kit::component::input::{EditorState, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, ElementExt as _, Selectable as _, Sizable as _,
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, KeyDownEvent,
    ParentElement as _, Pixels, RenderImage, ScrollHandle, Size, StatefulInteractiveElement as _,
    Styled, StyledImage as _, Subscription, Task, WeakEntity, Window, point, px,
};
use image::metadata::Orientation;
use image::{
    DynamicImage, Frame, ImageBuffer, ImageDecoder as _, ImageReader, Limits, Rgba, RgbaImage,
    imageops,
};
use nusadisk_core::db::NodeRecord;
use zeroize::Zeroizing;

use crate::ExplorerPanel;
use crate::pdf::{PdfDocument, PdfError};
use crate::player::{OpenMediaSink, Player};

pub type ReadFileFuture = Pin<Box<dyn Future<Output = Result<Zeroizing<Vec<u8>>, String>>>>;
/// Membaca isi file `(node_id, max_bytes)` ke RAM; membuang future membatalkannya.
pub type ReadFileSink = Rc<dyn Fn(String, u64) -> ReadFileFuture>;

const MAX_IMAGE_BYTES: u64 = 50 * 1024 * 1024;
const MAX_TEXT_BYTES: u64 = 4 * 1024 * 1024;
const MAX_PDF_BYTES: u64 = 100 * 1024 * 1024;
/// Sisi terpanjang tekstur yang aman di GPU; gambar lebih besar diperkecil.
pub(crate) const MAX_TEXTURE_SIDE: u32 = 8192;
/// Membungkus baris yang jauh lebih panjang dari ini (mis. JSON satu baris) lambat.
const MAX_WRAPPED_LINE: usize = 10_000;
const ZOOM_STEP: f32 = 1.25;
const MAX_PDF_ZOOM: f32 = 4.0;
/// Piksel logis per poin PDF pada perbesaran 100%.
const PIXELS_PER_POINT: f32 = 96.0 / 72.0;
/// Halaman tetangga yang lebih besar dari ini tidak digambar lebih awal.
const MAX_PRERENDER_PIXELS: f32 = 8.0 * 1024.0 * 1024.0;
/// Gambar halaman yang tidak lagi dilihat ditinggalkan setelah selama ini.
const ABANDON_AFTER: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewKind {
    Image,
    Text,
    Pdf,
    Video,
    Audio,
    Unsupported,
}

/// Ekstensi didahulukan karena MIME hasil tebakan bisa menyesatkan, mis. `.ts`
/// (TypeScript) dianggap video.
pub(crate) fn classify_preview_kind(mime_type: Option<&str>, file_name: &str) -> PreviewKind {
    let ext = file_name.rsplit_once('.').map_or("", |(_, ext)| ext);
    match ext.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "ico" => return PreviewKind::Image,
        "txt" | "md" | "markdown" | "json" | "jsonl" | "toml" | "yaml" | "yml" | "csv" | "tsv"
        | "log" | "xml" | "svg" | "ini" | "cfg" | "conf" | "env" | "properties" | "gitignore"
        | "lock" | "rs" | "py" | "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" | "html" | "htm"
        | "css" | "scss" | "less" | "vue" | "svelte" | "php" | "rb" | "go" | "java" | "kt"
        | "swift" | "c" | "h" | "cpp" | "hpp" | "cs" | "lua" | "sql" | "sh" | "bash" | "ps1"
        | "psm1" | "bat" | "cmd" | "reg" | "diff" | "patch" | "tex" | "srt" | "vtt" => {
            return PreviewKind::Text;
        }
        "pdf" => return PreviewKind::Pdf,
        _ => {}
    }
    let mime = mime_type.unwrap_or("");
    match mime.split_once('/').unwrap_or(("", "")) {
        ("image", "jpeg" | "png" | "webp" | "gif" | "bmp") => PreviewKind::Image,
        ("text", _) | ("application", "json" | "xml") => PreviewKind::Text,
        ("application", "pdf") => PreviewKind::Pdf,
        ("video", _) => PreviewKind::Video,
        ("audio", _) => PreviewKind::Audio,
        _ => PreviewKind::Unsupported,
    }
}

fn kind_of(node: &NodeRecord) -> PreviewKind {
    classify_preview_kind(node.mime_type.as_deref(), &node.name)
}

pub(crate) fn is_image(node: &NodeRecord) -> bool {
    kind_of(node) == PreviewKind::Image
}

/// Gambar siap tampil; `width`/`height` adalah ukuran asli sebelum diperkecil.
struct Picture {
    image: Arc<RenderImage>,
    width: u32,
    height: u32,
}

/// `buffer` harus sudah berurutan BGRA, sesuai format tekstur GPUI.
pub(crate) fn render_image(buffer: RgbaImage) -> Arc<RenderImage> {
    Arc::new(RenderImage::new(vec![Frame::new(buffer)]))
}

/// ponytail: hanya bingkai pertama GIF/WebP animasi; putar semua bingkai bila
/// animasi dibutuhkan.
fn decode_image(bytes: &[u8]) -> Result<Picture, String> {
    let decode = || {
        let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
        let mut decoder = reader.into_decoder()?;
        // `from_decoder` tidak memeriksa batas untuk hasil akhirnya, dan kehabisan
        // memori mematikan seluruh aplikasi.
        Limits::default().reserve(decoder.total_bytes())?;
        let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
        let mut image = DynamicImage::from_decoder(decoder)?;
        image.apply_orientation(orientation);
        Ok(image)
    };
    let mut image = decode().map_err(|err: image::ImageError| err.to_string())?;
    let (width, height) = (image.width(), image.height());
    if width.max(height) > MAX_TEXTURE_SIDE {
        image = image.thumbnail(MAX_TEXTURE_SIDE, MAX_TEXTURE_SIDE);
    }
    let mut buffer = image.into_rgba8();
    for pixel in buffer.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Ok(Picture {
        image: render_image(buffer),
        width,
        height,
    })
}

/// Memutar 90° searah jarum jam.
fn rotate_quarter(source: &RenderImage) -> Option<Arc<RenderImage>> {
    let size = source.size(0);
    let (width, height) = (size.width.0 as u32, size.height.0 as u32);
    let pixels = ImageBuffer::<Rgba<u8>, _>::from_raw(width, height, source.as_bytes(0)?)?;
    Some(render_image(imageops::rotate90(&pixels)))
}

/// Teks beserta `false` bila ada byte yang bukan UTF-8 dan terpaksa diganti.
fn decode_text(bytes: &[u8]) -> (String, bool) {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let text = String::from_utf8_lossy(bytes);
    let is_utf8 = matches!(text, Cow::Borrowed(_));
    (text.into_owned(), is_utf8)
}

/// Offset scroll satu sumbu agar titik di tengah layar tetap di tengah setelah
/// panjang gambar berubah dari `old` ke `new`.
fn centered_offset(stage: f32, offset: f32, old: f32, new: f32) -> f32 {
    let margin = ((stage - old) / 2.0).max(0.0);
    let focus = (stage / 2.0 - offset - margin) / old;
    (stage / 2.0 - focus * new).clamp((stage - new).min(0.0), 0.0)
}

/// Satu gambar halaman PDF; `scale` adalah piksel layar per poin.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PageKey {
    page: usize,
    turns: u8,
    scale: f32,
}

struct PdfView {
    document: Arc<PdfDocument>,
    page: usize,
    /// Putaran 90° searah jarum jam.
    turns: u8,
    /// Halaman yang tampil, lalu tetangganya, pada ukuran layar terakhir.
    wanted: Vec<PageKey>,
    rendered: Vec<(PageKey, Result<Arc<RenderImage>, String>)>,
    rendering: Option<(PageKey, Instant)>,
    page_input: Entity<InputState>,
    _subscription: Subscription,
}

impl PdfView {
    /// Ukuran halaman pada 100%, dalam piksel layar.
    fn page_size(&self, page: usize, window: &Window) -> (f32, f32) {
        let (width, height) = self.document.sizes()[page];
        let pixels = PIXELS_PER_POINT * window.scale_factor();
        if self.turns % 2 == 1 {
            (height * pixels, width * pixels)
        } else {
            (width * pixels, height * pixels)
        }
    }

    /// Gambar halaman yang tampil: pada skala `key` bila sudah ada, atau yang lama
    /// untuk sementara.
    fn current(&self, key: PageKey) -> Option<&Result<Arc<RenderImage>, String>> {
        let mut same_page = self
            .rendered
            .iter()
            .filter(|(k, _)| (k.page, k.turns) == (key.page, key.turns));
        let exact = same_page.clone().find(|(k, _)| *k == key);
        exact.or_else(|| same_page.next_back()).map(|(_, r)| r)
    }

    /// Membuang gambar yang tidak dipakai lagi dan mengembalikannya.
    fn evict(&mut self) -> Vec<Arc<RenderImage>> {
        let ready = self
            .rendered
            .iter()
            .any(|(k, _)| Some(k) == self.wanted.first());
        let current = (self.page, self.turns);
        let (keep, drop): (Vec<_>, _) = self.rendered.drain(..).partition(|(k, _)| {
            self.wanted.contains(k) || (!ready && (k.page, k.turns) == current)
        });
        self.rendered = keep;
        drop.into_iter()
            .filter_map(|(_, image)| image.ok())
            .collect()
    }
}

/// `fits` memusatkan elemen dan menahannya agar tidak melebihi wadahnya.
fn sized<E: Styled + FluentBuilder>(element: E, width: Pixels, height: Pixels, fits: bool) -> E {
    element
        .flex_none()
        .w(width)
        .h(height)
        .when(fits, |this| this.m_auto().max_w_full().max_h_full())
}

/// Perbesaran agar gambar berukuran `size` piksel layar pas di `stage`.
fn fit(stage: Size<Pixels>, size: (f32, f32), max: f32, window: &Window) -> f32 {
    let fit_w = f32::from(stage.width) / size.0;
    let fit_h = f32::from(stage.height) / size.1;
    (fit_w.min(fit_h) * window.scale_factor()).min(max)
}

enum Content {
    Loading,
    Image(Picture),
    Pdf(PdfView),
    Media(Entity<Player>),
    Text {
        editor: Entity<EditorState>,
        is_utf8: bool,
    },
    Unsupported,
    TooLarge,
    /// PDF yang butuh kata sandi.
    Locked,
    Failed(String),
}

impl Content {
    fn into_images(self) -> Vec<Arc<RenderImage>> {
        match self {
            Self::Image(picture) => vec![picture.image],
            Self::Pdf(pdf) => pdf
                .rendered
                .into_iter()
                .filter_map(|(_, r)| r.ok())
                .collect(),
            _ => Vec::new(),
        }
    }
}

/// Hasil dekode di thread latar, sebelum menjadi elemen antarmuka.
enum Decoded {
    Image(Picture),
    Text(String, bool),
    Pdf(PdfDocument),
    Locked,
}

fn decode(kind: PreviewKind, bytes: Zeroizing<Vec<u8>>) -> Result<Decoded, String> {
    match kind {
        PreviewKind::Image => decode_image(&bytes).map(Decoded::Image),
        PreviewKind::Pdf => match PdfDocument::open(bytes) {
            Ok(document) => Ok(Decoded::Pdf(document)),
            Err(PdfError::Locked) => Ok(Decoded::Locked),
            Err(PdfError::Failed(err)) => Err(err),
        },
        _ => {
            let (text, is_utf8) = decode_text(&bytes);
            Ok(Decoded::Text(text, is_utf8))
        }
    }
}

pub(crate) struct FileViewer {
    panel: WeakEntity<ExplorerPanel>,
    read_file: Option<ReadFileSink>,
    open_media: Option<OpenMediaSink>,
    pub(crate) node: NodeRecord,
    /// Gambar yang tampil di Explorer saat penampil dibuka, untuk Sebelumnya/Berikutnya.
    siblings: Vec<NodeRecord>,
    content: Content,
    /// `None` berarti menyesuaikan layar.
    zoom: Option<f32>,
    rotating: bool,
    scroll: ScrollHandle,
    pub(crate) focus_handle: FocusHandle,
    /// Unduhan, dekode, atau putaran yang sedang berjalan; menggantinya membatalkan.
    task: Task<()>,
}

impl FileViewer {
    pub(crate) fn new(
        panel: WeakEntity<ExplorerPanel>,
        (read_file, open_media): (Option<ReadFileSink>, Option<OpenMediaSink>),
        node: NodeRecord,
        siblings: Vec<NodeRecord>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Tekstur GPU tidak ikut terhapus saat gambar dibuang.
        cx.on_release(|this, cx| {
            for image in std::mem::replace(&mut this.content, Content::Loading).into_images() {
                cx.drop_image(image, None);
            }
        })
        .detach();
        let mut this = Self {
            panel,
            read_file,
            open_media,
            node: node.clone(),
            siblings,
            content: Content::Loading,
            zoom: None,
            rotating: false,
            scroll: ScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            task: Task::ready(()),
        };
        this.show(node, window, cx);
        this
    }

    fn show(&mut self, node: NodeRecord, window: &mut Window, cx: &mut Context<Self>) {
        self.clear(window, cx);
        self.zoom = None;
        self.rotating = false;
        self.node = node;

        let kind = kind_of(&self.node);
        if let (PreviewKind::Video | PreviewKind::Audio, Some(open)) = (kind, &self.open_media) {
            let (source, video) = (open(self.node.id.clone()), kind == PreviewKind::Video);
            let player = cx.new(|cx| Player::new(source, video, window, cx));
            return self.set_content(Content::Media(player), window, cx);
        }
        let limit = match kind {
            PreviewKind::Image => MAX_IMAGE_BYTES,
            PreviewKind::Text => MAX_TEXT_BYTES,
            PreviewKind::Pdf => MAX_PDF_BYTES,
            _ => return self.set_content(Content::Unsupported, window, cx),
        };
        if self.node.size_bytes > limit {
            return self.set_content(Content::TooLarge, window, cx);
        }
        let Some(read_file) = &self.read_file else {
            return self.set_content(Content::Unsupported, window, cx);
        };

        let bytes = read_file(self.node.id.clone(), limit);
        self.task = cx.spawn_in(window, async move |this, cx| {
            let decoded = match bytes.await {
                Ok(bytes) => {
                    cx.background_spawn(async move { decode(kind, bytes) })
                        .await
                }
                Err(err) => Err(err),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                let content = match decoded {
                    Ok(Decoded::Image(picture)) => Content::Image(picture),
                    Ok(Decoded::Pdf(document)) => Content::Pdf(this.pdf_view(document, window, cx)),
                    Ok(Decoded::Locked) => Content::Locked,
                    Ok(Decoded::Text(text, is_utf8)) => {
                        let wrap = text.lines().all(|line| line.len() <= MAX_WRAPPED_LINE);
                        let editor = cx.new(|cx| {
                            EditorState::new(window, cx)
                                .soft_wrap(wrap)
                                .folding(false)
                                .default_value(text)
                        });
                        if this.focus_handle.is_focused(window) {
                            editor.update(cx, |editor, cx| editor.focus(window, cx));
                        }
                        Content::Text { editor, is_utf8 }
                    }
                    Err(err) => Content::Failed(err),
                };
                this.set_content(content, window, cx);
            });
        });
    }

    fn set_content(&mut self, content: Content, window: &mut Window, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.content, content);
        if let Content::Media(player) = &old {
            player.update(cx, |player, cx| player.stop(window, cx));
        }
        for image in old.into_images() {
            cx.drop_image(image, Some(window));
        }
        cx.notify();
    }

    fn pdf_view(
        &self,
        document: PdfDocument,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PdfView {
        let page_input = cx.new(|cx| InputState::new(window, cx).default_value("1"));
        let subscription = cx.subscribe_in(
            &page_input,
            window,
            |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    let page = input.read(cx).value().trim().parse::<usize>();
                    if let Ok(page) = page {
                        this.show_page(page.saturating_sub(1), window, cx);
                    }
                    // Panah kembali membalik halaman; `Blur` merapikan isian.
                    window.focus(&this.focus_handle, cx);
                }
                InputEvent::Blur => this.sync_page_input(window, cx),
                _ => {}
            },
        );
        PdfView {
            document: Arc::new(document),
            page: 0,
            turns: 0,
            wanted: Vec::new(),
            rendered: Vec::new(),
            rendering: None,
            page_input,
            _subscription: subscription,
        }
    }

    fn sync_page_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Content::Pdf(pdf) = &self.content {
            let number = (pdf.page + 1).to_string();
            pdf.page_input
                .update(cx, |input, cx| input.set_value(number, window, cx));
        }
    }

    /// Menampilkan halaman PDF ke-`page` (dari 0), atau yang terakhir bila lewat.
    fn show_page(&mut self, page: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Content::Pdf(pdf) = &mut self.content {
            pdf.page = page.min(pdf.document.sizes().len() - 1);
            self.scroll.set_offset(point(px(0.0), px(0.0)));
            self.sync_page_input(window, cx);
            cx.notify();
        }
    }

    fn page_key(
        &self,
        pdf: &PdfView,
        page: usize,
        stage: Size<Pixels>,
        window: &Window,
    ) -> PageKey {
        let size = pdf.page_size(page, window);
        let zoom = self
            .zoom
            .unwrap_or_else(|| fit(stage, size, MAX_PDF_ZOOM, window));
        PageKey {
            page,
            turns: pdf.turns,
            scale: zoom * PIXELS_PER_POINT * window.scale_factor(),
        }
    }

    /// Membatalkan pekerjaan yang berjalan dan membuang isi file dari RAM.
    pub(crate) fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.task = Task::ready(());
        self.set_content(Content::Loading, window, cx);
    }

    fn neighbor(&self, step: isize) -> Option<NodeRecord> {
        let at = self.siblings.iter().position(|n| n.id == self.node.id)?;
        self.siblings.get(at.checked_add_signed(step)?).cloned()
    }

    /// Halaman untuk PDF, gambar di Explorer untuk gambar.
    fn can_go(&self, step: isize) -> bool {
        match &self.content {
            Content::Pdf(pdf) => pdf
                .page
                .checked_add_signed(step)
                .is_some_and(|page| page < pdf.document.sizes().len()),
            _ => self.neighbor(step).is_some(),
        }
    }

    fn go(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        if let Content::Pdf(pdf) = &self.content {
            if self.can_go(step) {
                self.show_page(pdf.page.saturating_add_signed(step), window, cx);
            }
        } else if let Some(node) = self.neighbor(step) {
            self.show(node, window, cx);
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let key = event.keystroke.key.as_str();
        if let Content::Media(player) = &self.content {
            // Pada tombol yang terfokus, spasi menekan tombol itu.
            let on_button = !self.focus_handle.is_focused(window);
            player.update(cx, |player, cx| {
                player.wake(cx);
                match key {
                    "left" => player.skip(-1.0, window, cx),
                    "right" => player.skip(1.0, window, cx),
                    "space" if !on_button => player.toggle(window, cx),
                    "f" | "f11" => player.toggle_fullscreen(window),
                    _ => {}
                }
            });
            return;
        }
        match key {
            "left" | "pageup" => self.go(-1, window, cx),
            "right" | "pagedown" => self.go(1, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Esc pada layar penuh hanya keluar dari layar penuh, tidak menutup penampil.
    fn on_cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        let exited = match &self.content {
            Content::Media(player) => player.update(cx, |player, _| player.exit_fullscreen(window)),
            _ => false,
        };
        if !exited {
            cx.propagate();
        }
    }

    /// Skala saat ini: 1.0 berarti satu piksel gambar per satu piksel layar.
    fn scale(&self, window: &Window) -> f32 {
        self.zoom.unwrap_or_else(|| {
            let max = match self.content {
                // Halaman PDF tetap tajam saat dibesarkan memenuhi layar.
                Content::Pdf(_) => MAX_PDF_ZOOM,
                _ => 1.0,
            };
            let size = self.full_size(window).unwrap_or((1.0, 1.0));
            fit(self.scroll.bounds().size, size, max, window)
        })
    }

    /// Ukuran gambar atau halaman pada 100%, dalam piksel layar.
    fn full_size(&self, window: &Window) -> Option<(f32, f32)> {
        match &self.content {
            Content::Image(picture) => Some((picture.width as f32, picture.height as f32)),
            Content::Pdf(pdf) => Some(pdf.page_size(pdf.page, window)),
            _ => None,
        }
    }

    fn zoom_by(&mut self, factor: f32, window: &mut Window, cx: &mut Context<Self>) {
        self.zoom_to(self.scale(window) * factor, window, cx);
    }

    fn zoom_to(&mut self, zoom: f32, window: &mut Window, cx: &mut Context<Self>) {
        let Some((width, height)) = self.full_size(window) else {
            return;
        };
        let max = match self.content {
            Content::Pdf(_) => MAX_PDF_ZOOM,
            _ => 8.0,
        };
        let next = zoom.clamp(0.05, max);
        let old = self.scale(window) / window.scale_factor();
        let new = next / window.scale_factor();
        let (stage, offset) = (self.scroll.bounds().size, self.scroll.offset());
        let axis = |stage, offset, side: f32| {
            px(centered_offset(
                f32::from(stage),
                f32::from(offset),
                side * old,
                side * new,
            ))
        };
        if old > 0.0 {
            self.scroll.set_offset(point(
                axis(stage.width, offset.x, width),
                axis(stage.height, offset.y, height),
            ));
        }
        self.zoom = Some(next);
        cx.notify();
    }

    fn rotate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Content::Pdf(pdf) = &mut self.content {
            pdf.turns = (pdf.turns + 1) % 4;
            self.zoom = None;
            return cx.notify();
        }
        let Content::Image(picture) = &self.content else {
            return;
        };
        let source = picture.image.clone();
        let (width, height) = (picture.height, picture.width);
        self.rotating = true;
        cx.notify();
        self.task = cx.spawn_in(window, async move |this, cx| {
            let rotated = cx
                .background_spawn(async move { rotate_quarter(&source) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.rotating = false;
                if let Some(image) = rotated {
                    // Posisi gulir lama tidak berarti lagi untuk gambar yang sudah berputar.
                    this.zoom = None;
                    let picture = Picture {
                        image,
                        width,
                        height,
                    };
                    this.set_content(Content::Image(picture), window, cx);
                }
            });
        });
    }
}

#[cfg(test)]
#[path = "tests/viewer.rs"]
mod tests;
