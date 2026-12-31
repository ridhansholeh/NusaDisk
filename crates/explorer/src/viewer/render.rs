//! Tampilan penampil file: bilah alat, gambar, halaman PDF, dan kartu info.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::Button;
use gpui_kit::component::dialog::Confirm;
use gpui_kit::component::input::{Editor, Input};
use gpui_kit::component::scroll::ScrollbarAxis;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::{ClipboardItem, Hsla, IntoElement, ObjectFit, Render, div, img, relative};
use nusadisk_shared::{TextKey, format_bytes, tr};

use crate::{blake3_hex, detail_row};

use super::*;

impl FileViewer {
    /// Menggambar halaman yang tampil, lalu tetangganya, satu per satu. Dipanggil
    /// setiap kali panggung digambar, jadi ukuran jendela yang berubah ikut terurus.
    fn render_pages(&mut self, stage: Size<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Content::Pdf(pdf) = &self.content else {
            return;
        };
        let (last, page) = (pdf.document.sizes().len() - 1, pdf.page);
        let next = (page < last).then_some(page + 1);
        let wanted: Vec<_> = [Some(page), next, page.checked_sub(1)]
            .into_iter()
            .flatten()
            .map(|page| self.page_key(pdf, page, stage, window))
            .collect();
        let job = wanted.iter().copied().find(|key| {
            let (width, height) = pdf.document.sizes()[key.page];
            let pixels = width * height * key.scale * key.scale;
            pdf.rendered.iter().all(|(done, _)| done != key)
                && (key.page == page || pixels <= MAX_PRERENDER_PIXELS)
        });

        let Content::Pdf(pdf) = &mut self.content else {
            return;
        };
        let current = wanted[0];
        pdf.wanted = wanted;
        // Satu per satu supaya membalik cepat tidak menumpuk pekerjaan. Halaman yang
        // macet hanya menahan dirinya sendiri: threadnya ditinggalkan.
        let busy = pdf
            .rendering
            .is_some_and(|(key, since)| key == current || since.elapsed() < ABANDON_AFTER);
        let Some(key) = job.filter(|_| !busy && stage.width > px(0.0)) else {
            return;
        };
        pdf.rendering = Some((key, Instant::now()));
        let document = pdf.document.clone();
        self.task = cx.spawn_in(window, async move |this, cx| {
            let image = cx
                .background_spawn(async move { document.render(key.page, key.scale, key.turns) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if let Content::Pdf(pdf) = &mut this.content {
                    pdf.rendering = None;
                    pdf.rendered.push((key, image.map(render_image)));
                    for image in pdf.evict() {
                        cx.drop_image(image, Some(window));
                    }
                    cx.notify();
                }
            });
        });
    }

    pub(crate) fn info_text(&self) -> String {
        let size = format_bytes(self.node.size_bytes);
        let zoom = match self.zoom {
            Some(zoom) => format!(" · {:.0}%", zoom * 100.0),
            None => String::new(),
        };
        match &self.content {
            Content::Pdf(_) => format!("{size}{zoom}"),
            Content::Image(picture) => {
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

        let page_input = match &self.content {
            Content::Pdf(pdf) => Some(
                h_flex()
                    .gap_1()
                    .mr_2()
                    .items_center()
                    .text_sm()
                    .child(
                        div()
                            .debug_selector(|| "viewer-page".to_owned())
                            .w(px(52.0))
                            .child(
                                Input::new(&pdf.page_input)
                                    .small()
                                    .aria_label(tr(cx, TextKey::ViewerPage)),
                            ),
                    )
                    .child(format!("/ {}", pdf.document.sizes().len())),
            ),
            _ => None,
        };
        let tools = match &self.content {
            Content::Image(_) | Content::Pdf(_) => vec![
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
            .child(h_flex().gap_1().children(page_input).children(tools))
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
                        .on_click(cx.listener(|this, _, window, cx| {
                            let node = this.node.clone();
                            let _ = this.panel.update(cx, |panel, cx| {
                                panel.pick_download(vec![node], window, cx)
                            });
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

    /// `image` kosong berarti halamannya masih digambar.
    fn render_picture(
        &self,
        image: Option<Arc<RenderImage>>,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let (width, height) = self.full_size(window).unwrap_or_default();
        let scale = match self.content {
            Content::Pdf(_) => self.scale(window),
            _ => self.zoom.unwrap_or(1.0),
        } / window.scale_factor();
        let (width, height) = (px(width * scale), px(height * scale));
        let loading = image.is_none();
        let fits = self.zoom.is_none();
        let image = match image {
            Some(image) => sized(img(image), width, height, fits)
                .debug_selector(|| "viewer-image".to_owned())
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
            None => sized(div(), width, height, fits)
                .bg(gpui_kit::white())
                .into_any_element(),
        };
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
                        None => stage.child(image),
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
            .when(loading, |this| {
                let spinner = Spinner::new().color(gpui_kit::black().opacity(0.5));
                this.child(
                    h_flex()
                        .absolute()
                        .inset_0()
                        .justify_center()
                        .child(spinner),
                )
            })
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
            Content::Image(picture) => self
                .render_picture(Some(picture.image.clone()), window, cx)
                .into_any_element(),
            Content::Pdf(pdf) => {
                let key = self.page_key(pdf, pdf.page, self.scroll.bounds().size, window);
                let viewer = cx.entity().downgrade();
                let page = match pdf.current(key) {
                    Some(Err(err)) => {
                        let hint = format!("{} {err}", tr(cx, TextKey::ViewerLoadError));
                        self.render_info_card(hint, cx.theme().danger, cx)
                            .into_any_element()
                    }
                    image => {
                        let image = image.and_then(|image| image.as_ref().ok().cloned());
                        self.render_picture(image, window, cx).into_any_element()
                    }
                };
                div()
                    .size_full()
                    .relative()
                    .child(page)
                    .on_prepaint(move |bounds, window, cx| {
                        let _ = viewer.update(cx, |this, cx| {
                            this.render_pages(bounds.size, window, cx);
                        });
                    })
                    .into_any_element()
            }
            Content::Media(player) => player.clone().into_any_element(),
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
            Content::Locked => {
                let hint = tr(cx, TextKey::ViewerPdfLocked).to_owned();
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
                .disabled(!self.can_go(step))
                .on_click(cx.listener(move |this, _, window, cx| this.go(step, window, cx)))
        };
        let has_siblings = self.can_go(-1) || self.can_go(1);
        let (prev_label, next_label) = match self.content {
            Content::Pdf(_) => (TextKey::ViewerPrevPage, TextKey::ViewerNextPage),
            _ => (TextKey::ViewerPrev, TextKey::ViewerNext),
        };
        let prev = arrow("viewer-prev", LucideIcon::ChevronLeft, prev_label, -1);
        let next = arrow("viewer-next", LucideIcon::ChevronRight, next_label, 1);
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
            // Tanpa ini Enter, mis. di kolom halaman, menutup dialog.
            .on_action(|_: &Confirm, _, _| {})
            .on_action(cx.listener(Self::on_cancel))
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
