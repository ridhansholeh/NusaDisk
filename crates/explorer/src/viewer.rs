//! Penampil file di dalam aplikasi: gambar, teks/kode, dan kartu info untuk
//! format lain. Isi file hanya berada di RAM selama penampil terbuka.

use std::borrow::Cow;
use std::io::Cursor;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::{
    AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Hsla, InteractiveElement as _,
    IntoElement, KeyDownEvent, ObjectFit, ParentElement as _, Render, RenderImage, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Task, WeakEntity, Window,
    assets::IconName as LucideIcon,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _,
        alert::Alert,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Editor, EditorState},
        scroll::{ScrollableElement as _, ScrollbarAxis},
        spinner::Spinner,
        v_flex,
    },
    div, img, point,
    prelude::FluentBuilder as _,
    px, relative,
};
use image::{
    DynamicImage, Frame, ImageBuffer, ImageDecoder as _, ImageReader, Rgba, RgbaImage, imageops,
    metadata::Orientation,
};
use nusadisk_core::db::NodeRecord;
use nusadisk_shared::{TextKey, format_bytes, tr};
use zeroize::Zeroizing;

use crate::{ExplorerPanel, blake3_hex, detail_row};

pub type ReadFileFuture = Pin<Box<dyn Future<Output = Result<Zeroizing<Vec<u8>>, String>>>>;
/// Membaca isi file `(node_id, max_bytes)` ke RAM; membuang future membatalkannya.
pub type ReadFileSink = Rc<dyn Fn(String, u64) -> ReadFileFuture>;

const MAX_IMAGE_BYTES: u64 = 50 * 1024 * 1024;
const MAX_TEXT_BYTES: u64 = 4 * 1024 * 1024;
/// Sisi terpanjang tekstur yang aman di GPU; gambar lebih besar diperkecil.
const MAX_TEXTURE_SIDE: u32 = 8192;
/// Membungkus baris yang jauh lebih panjang dari ini (mis. JSON satu baris) lambat.
const MAX_WRAPPED_LINE: usize = 10_000;
const ZOOM_STEP: f32 = 1.25;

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
fn render_image(buffer: RgbaImage) -> Arc<RenderImage> {
    Arc::new(RenderImage::new(vec![Frame::new(buffer)]))
}

/// ponytail: hanya bingkai pertama GIF/WebP animasi; putar semua bingkai bila
/// animasi dibutuhkan.
fn decode_image(bytes: &[u8]) -> Result<Picture, String> {
    let decode = || {
        let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
        let mut decoder = reader.into_decoder()?;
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

enum Content {
    Loading,
    Image(Picture),
    Text {
        editor: Entity<EditorState>,
        is_utf8: bool,
    },
    Unsupported,
    TooLarge,
    Failed(String),
}

/// Hasil dekode di thread latar, sebelum menjadi elemen antarmuka.
enum Decoded {
    Image(Picture),
    Text(String, bool),
}

pub(crate) struct FileViewer {
    panel: WeakEntity<ExplorerPanel>,
    read_file: Option<ReadFileSink>,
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
        read_file: Option<ReadFileSink>,
        node: NodeRecord,
        siblings: Vec<NodeRecord>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Tekstur GPU tidak ikut terhapus saat gambar dibuang.
        cx.on_release(|this, cx| {
            if let Content::Image(picture) = &this.content {
                cx.drop_image(picture.image.clone(), None);
            }
        })
        .detach();
        let mut this = Self {
            panel,
            read_file,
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
        let limit = match kind {
            PreviewKind::Image => MAX_IMAGE_BYTES,
            PreviewKind::Text => MAX_TEXT_BYTES,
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
                    cx.background_spawn(async move {
                        if kind == PreviewKind::Image {
                            decode_image(&bytes).map(Decoded::Image)
                        } else {
                            let (text, is_utf8) = decode_text(&bytes);
                            Ok(Decoded::Text(text, is_utf8))
                        }
                    })
                    .await
                }
                Err(err) => Err(err),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                let content = match decoded {
                    Ok(Decoded::Image(picture)) => Content::Image(picture),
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
        if let Content::Image(old) = std::mem::replace(&mut self.content, content) {
            cx.drop_image(old.image, Some(window));
        }
        cx.notify();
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

    fn go(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(node) = self.neighbor(step) {
            self.show(node, window, cx);
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "left" => self.go(-1, window, cx),
            "right" => self.go(1, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Skala saat ini: 1.0 berarti satu piksel gambar per satu piksel layar.
    fn scale(&self, picture: &Picture, window: &Window) -> f32 {
        self.zoom.unwrap_or_else(|| {
            let stage = self.scroll.bounds().size;
            let fit_w = f32::from(stage.width) / picture.width as f32;
            let fit_h = f32::from(stage.height) / picture.height as f32;
            (fit_w.min(fit_h) * window.scale_factor()).min(1.0)
        })
    }

    fn zoom_by(&mut self, factor: f32, window: &mut Window, cx: &mut Context<Self>) {
        if let Content::Image(picture) = &self.content {
            let next = self.scale(picture, window) * factor;
            self.zoom_to(next, window, cx);
        }
    }

    fn zoom_to(&mut self, zoom: f32, window: &mut Window, cx: &mut Context<Self>) {
        let Content::Image(picture) = &self.content else {
            return;
        };
        let next = zoom.clamp(0.05, 8.0);
        let old = self.scale(picture, window) / window.scale_factor();
        let new = next / window.scale_factor();
        let (stage, offset) = (self.scroll.bounds().size, self.scroll.offset());
        let axis = |stage, offset, side: u32| {
            let side = side as f32;
            px(centered_offset(
                f32::from(stage),
                f32::from(offset),
                side * old,
                side * new,
            ))
        };
        if old > 0.0 {
            self.scroll.set_offset(point(
                axis(stage.width, offset.x, picture.width),
                axis(stage.height, offset.y, picture.height),
            ));
        }
        self.zoom = Some(next);
        cx.notify();
    }

    fn rotate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    pub(crate) fn info_text(&self) -> String {
        let size = format_bytes(self.node.size_bytes);
        match &self.content {
            Content::Image(picture) => {
                let zoom = match self.zoom {
                    Some(zoom) => format!(" · {:.0}%", zoom * 100.0),
                    None => String::new(),
                };
                format!("{} × {} · {size}{zoom}", picture.width, picture.height)
            }
            _ => size,
        }
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let button = |id: &'static str, icon, label| {
            Button::new(id)
                .debug_selector(move || id.to_owned())
                .small()
                .ghost()
                .cursor_pointer()
                .icon(Icon::new(icon))
                .tooltip(tr(cx, label))
                .accessibility_label(tr(cx, label))
        };
        let (connected, mounted) = self.panel.upgrade().map_or((false, false), |panel| {
            let panel = panel.read(cx);
            (panel.telegram_connected, panel.mounted_drive.is_some())
        });

        let tools = match &self.content {
            Content::Image(_) => vec![
                button(
                    "viewer-zoom-out",
                    LucideIcon::ZoomOut,
                    TextKey::ViewerZoomOut,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.zoom_by(1.0 / ZOOM_STEP, window, cx);
                })),
                button("viewer-zoom-in", LucideIcon::ZoomIn, TextKey::ViewerZoomIn).on_click(
                    cx.listener(|this, _, window, cx| {
                        this.zoom_by(ZOOM_STEP, window, cx);
                    }),
                ),
                Button::new("viewer-zoom-actual")
                    .debug_selector(|| "viewer-zoom-actual".to_owned())
                    .small()
                    .ghost()
                    .cursor_pointer()
                    .label("100%")
                    .selected(self.zoom == Some(1.0))
                    .on_click(cx.listener(|this, _, window, cx| this.zoom_to(1.0, window, cx))),
                Button::new("viewer-zoom-fit")
                    .debug_selector(|| "viewer-zoom-fit".to_owned())
                    .small()
                    .ghost()
                    .cursor_pointer()
                    .label(tr(cx, TextKey::ViewerZoomFit))
                    .selected(self.zoom.is_none())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.zoom = None;
                        cx.notify();
                    })),
                button("viewer-rotate", LucideIcon::RotateCw, TextKey::ViewerRotate)
                    .disabled(self.rotating)
                    .on_click(cx.listener(|this, _, window, cx| this.rotate(window, cx))),
            ],
            Content::Text { editor, .. } => {
                let editor = editor.clone();
                vec![
                    button("viewer-copy", LucideIcon::Copy, TextKey::ActionCopyText)
                        .label(tr(cx, TextKey::ActionCopyText))
                        .on_click(move |_, _, cx| {
                            let text = editor.read(cx).value().to_string();
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                        }),
                ]
            }
            _ => Vec::new(),
        };

        h_flex()
            .w_full()
            .flex_none()
            .items_center()
            .gap_2()
            // Kedua sisi sama lebar agar tombol di tengah tidak bergeser saat
            // teks info berubah, mis. ketika memperbesar berulang kali.
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(self.info_text()),
            )
            .child(h_flex().gap_1().children(tools))
            .child(
                h_flex()
                    .flex_1()
                    .justify_end()
                    .gap_1()
                    .child(
                        button(
                            "viewer-download",
                            LucideIcon::Download,
                            TextKey::ActionDownload,
                        )
                        .label(tr(cx, TextKey::ActionDownload))
                        .disabled(!connected)
                        .on_click(cx.listener(|this, _, _, cx| {
                            let node = this.node.clone();
                            let _ = this
                                .panel
                                .update(cx, |panel, cx| panel.pick_download(node, cx));
                        })),
                    )
                    .when(mounted, |bar| {
                        bar.child(
                            button(
                                "viewer-drive",
                                LucideIcon::ExternalLink,
                                TextKey::ActionOpenInDrive,
                            )
                            .label(tr(cx, TextKey::ActionOpenInDrive))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(panel) = this.panel.upgrade() {
                                    panel.read(cx).open_in_drive(&this.node);
                                }
                            })),
                        )
                    })
                    .child(
                        button("viewer-details", LucideIcon::Info, TextKey::ActionDetails)
                            .label(tr(cx, TextKey::ActionDetails))
                            .on_click(cx.listener(|this, _, window, cx| {
                                let node = this.node.clone();
                                let _ = this.panel.update(cx, |panel, cx| {
                                    panel.open_details_dialog(node, window, cx);
                                });
                            })),
                    ),
            )
    }

    fn render_picture(
        &self,
        picture: &Picture,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let scale = self.zoom.unwrap_or(1.0) / window.scale_factor();
        let image = img(picture.image.clone())
            .debug_selector(|| "viewer-image".to_owned())
            .flex_none()
            .w(px(picture.width as f32 * scale))
            .h(px(picture.height as f32 * scale))
            .object_fit(ObjectFit::Contain);
        div()
            .size_full()
            .relative()
            .child(
                div()
                    .id("viewer-stage")
                    .debug_selector(|| "viewer-stage".to_owned())
                    .size_full()
                    .flex()
                    .overflow_scroll()
                    .track_scroll(&self.scroll)
                    .bg(cx.theme().muted)
                    .map(|stage| match self.zoom {
                        None => stage.child(image.m_auto().max_w_full().max_h_full()),
                        // Pembungkus ikut membesar bersama gambar: margin otomatis
                        // pada gambar yang melebihi layar menggesernya keluar area gulir.
                        Some(_) => stage.items_start().child(
                            h_flex()
                                .flex_none()
                                .min_w_full()
                                .min_h_full()
                                .justify_center()
                                .child(image),
                        ),
                    }),
            )
            .scrollbar(&self.scroll, ScrollbarAxis::Both)
    }

    /// Kartu untuk file yang tidak bisa dipratinjau: alasan dan metadatanya.
    fn render_info_card(
        &self,
        hint: String,
        color: Hsla,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let icon = match kind_of(&self.node) {
            PreviewKind::Image => LucideIcon::Image,
            PreviewKind::Text | PreviewKind::Pdf => LucideIcon::FileText,
            PreviewKind::Video => LucideIcon::Video,
            PreviewKind::Audio => LucideIcon::Music,
            PreviewKind::Unsupported => LucideIcon::File,
        };
        let or_dash = |text: Option<String>| text.unwrap_or_else(|| "—".to_owned());
        let hash = or_dash(self.node.blake3_hash.map(|h| blake3_hex(&h)));
        let mime = or_dash(self.node.mime_type.clone());
        v_flex().size_full().items_center().justify_center().child(
            v_flex()
                .w(px(460.0))
                .max_w_full()
                .gap_2()
                .p_4()
                .child(
                    v_flex()
                        .pb_2()
                        .gap_3()
                        .items_center()
                        .child(
                            Icon::new(icon)
                                .size(px(48.0))
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(div().text_sm().text_center().text_color(color).child(hint)),
                )
                .child(detail_row(
                    tr(cx, TextKey::ExplorerColName),
                    self.node.name.clone(),
                    cx,
                ))
                .child(detail_row(
                    tr(cx, TextKey::ExplorerColSize),
                    format_bytes(self.node.size_bytes),
                    cx,
                ))
                .child(detail_row(tr(cx, TextKey::ExplorerColType), mime, cx))
                .child(detail_row("BLAKE3", hash, cx)),
        )
    }

    fn render_content(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement + use<> {
        let muted = cx.theme().muted_foreground;
        match &self.content {
            Content::Loading => h_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .text_sm()
                .text_color(muted)
                .child(Spinner::new().small())
                .child(tr(cx, TextKey::ViewerLoading))
                .into_any_element(),
            Content::Image(picture) => self.render_picture(picture, window, cx).into_any_element(),
            Content::Text { editor, is_utf8 } => v_flex()
                .size_full()
                .gap_2()
                .when(!is_utf8, |this| {
                    let warning = tr(cx, TextKey::ViewerNotUtf8);
                    this.child(Alert::warning("viewer-not-utf8", warning).small())
                })
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(Editor::new(editor).readonly(true).h(relative(1.0))),
                )
                .into_any_element(),
            Content::Unsupported => {
                let hint = tr(cx, TextKey::ViewerUnsupportedHint).to_owned();
                self.render_info_card(hint, muted, cx).into_any_element()
            }
            Content::TooLarge => {
                let hint = tr(cx, TextKey::ViewerTooLargeHint).to_owned();
                self.render_info_card(hint, muted, cx).into_any_element()
            }
            Content::Failed(err) => {
                let hint = format!("{} {err}", tr(cx, TextKey::ViewerLoadError));
                self.render_info_card(hint, cx.theme().danger, cx)
                    .into_any_element()
            }
        }
    }
}

impl Render for FileViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let arrow = |id: &'static str, icon, label, step| {
            Button::new(id)
                .debug_selector(move || id.to_owned())
                .cursor_pointer()
                .icon(Icon::new(icon))
                .tooltip(tr(cx, label))
                .accessibility_label(tr(cx, label))
                .disabled(self.neighbor(step).is_none())
                .on_click(cx.listener(move |this, _, window, cx| this.go(step, window, cx)))
        };
        let has_siblings = self.neighbor(-1).or_else(|| self.neighbor(1)).is_some();
        let prev = arrow(
            "viewer-prev",
            LucideIcon::ChevronLeft,
            TextKey::ViewerPrev,
            -1,
        );
        let next = arrow(
            "viewer-next",
            LucideIcon::ChevronRight,
            TextKey::ViewerNext,
            1,
        );
        let (radius, backdrop) = (cx.theme().radius, cx.theme().popover);
        let side = |arrow| {
            let backing = div().rounded(radius).bg(backdrop).child(arrow);
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .flex()
                .items_center()
                .child(backing)
        };

        v_flex()
            .debug_selector(|| "file-viewer".to_owned())
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .w_full()
            // Sisanya dipakai judul dialog, padding, dan jarak ke tepi jendela.
            .h((window.viewport_size().height - px(130.0)).max(px(200.0)))
            .gap_2()
            .child(self.render_toolbar(cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(self.render_content(window, cx))
                    .when(has_siblings, |stage| {
                        stage.child(side(prev).left_4()).child(side(next).right_4())
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
