//! Menerima file dan folder yang dilepas dari luar aplikasi.

use std::path::Path;
#[cfg(windows)]
use std::path::{Component, Prefix};

use move_picker::can_move_into;

use super::*;

impl ExplorerPanel {
    /// Folder aktif sebagai tujuan drop di area umum Explorer.
    pub(super) fn current_drop_target(&self, cx: &gpui_kit::App) -> DropTarget {
        let name = match &self.current_parent_id {
            None => tr(cx, TextKey::ExplorerRootBreadcrumb).into(),
            Some(id) => self
                .breadcrumbs
                .iter()
                .find(|crumb| &crumb.id == id)
                .map(|crumb| crumb.name.clone().into())
                .unwrap_or_default(),
        };
        DropTarget {
            parent_id: self.current_parent_id.clone(),
            name,
        }
    }

    /// Alasan drop ditolak, atau `None` bila unggahan bisa diterima.
    fn drop_blocked_reason(&self) -> Option<TextKey> {
        if self.filter == ExplorerFilter::Trash {
            Some(TextKey::ExplorerDropZoneTrashBlocked)
        } else if !self.telegram_connected {
            Some(TextKey::ExplorerDropZoneOfflineBlocked)
        } else {
            None
        }
    }

    pub(super) fn drop_files(
        &mut self,
        paths: &ExternalPaths,
        parent_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.drop_target = None;
        self.self_drive_warning = false;
        cx.notify();
        if self.drop_blocked_reason().is_some() {
            return;
        }
        let dropped = filter_dropped_paths(paths.paths(), self.mounted_drive.as_deref());
        self.self_drive_warning = dropped.rejected_self_drive_count > 0;
        if !dropped.valid_paths.is_empty() {
            (self.send_command)(EngineCommand::EnqueueUploads {
                paths: dropped.valid_paths,
                parent_id,
            });
        }
    }

    /// Menjadikan `element` tujuan drop untuk satu folder, baik untuk file dari
    /// luar maupun item vault yang ditarik di dalam aplikasi. GPUI mengirim drop ke
    /// elemen terdalam lalu menghentikan propagasi, jadi area luar tidak ikut
    /// mengantrekan file yang sama.
    pub(super) fn folder_drop_target<E: gpui_kit::InteractiveElement + gpui_kit::Styled>(
        &self,
        element: E,
        parent_id: Option<String>,
        name: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> E {
        let target = DropTarget {
            parent_id: parent_id.clone(),
            name: name.into(),
        };
        let (allowed_id, move_id) = (parent_id.clone(), parent_id.clone());
        let highlighted = self.drop_blocked_reason().is_none()
            && self
                .drop_target
                .as_ref()
                .is_some_and(|t| t.parent_id == parent_id);
        let element = element
            .debug_selector(|| format!("drop-{}", parent_id.as_deref().unwrap_or("root")))
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                // Hanya terisi oleh drag file eksternal (lihat `on_drag_move` di `render`).
                if this.drop_target.is_some() {
                    this.drop_target = Some(target.clone());
                    cx.notify();
                }
            }))
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                this.drop_files(paths, parent_id.clone(), cx);
            }))
            .can_drop(move |dragged, _, _| {
                dragged
                    .downcast_ref::<DraggedNodes>()
                    .is_none_or(|nodes| can_move_into(&nodes.0, allowed_id.as_deref()))
            })
            .drag_over::<DraggedNodes>(|style, _, _, cx| {
                style
                    .bg(cx.theme().primary.opacity(0.15))
                    .border_color(cx.theme().primary)
            })
            .on_drop(cx.listener(move |this, nodes: &DraggedNodes, _, cx| {
                this.move_nodes(&nodes.0, move_id.clone(), cx);
            }));
        if highlighted {
            element
                .bg(cx.theme().primary.opacity(0.15))
                .border_color(cx.theme().primary)
        } else {
            element
        }
    }

    /// Bingkai dan label tujuan yang tampil selama file ditarik di atas panel.
    pub(super) fn render_drop_overlay(
        &self,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let target = self.drop_target.as_ref()?;
        let (color, icon, label) = match self.drop_blocked_reason() {
            Some(reason) => (cx.theme().warning, LucideIcon::Info, tr(cx, reason).into()),
            None => (
                cx.theme().primary,
                LucideIcon::Upload,
                SharedString::from(format!(
                    "{} {}",
                    tr(cx, TextKey::ExplorerDropZoneUploadTo),
                    target.name
                )),
            ),
        };
        Some(
            v_flex()
                .absolute()
                .inset_0()
                .items_center()
                .justify_end()
                .p_6()
                .border_2()
                .border_dashed()
                .border_color(color)
                .bg(color.opacity(0.06))
                .child(
                    h_flex()
                        .max_w_full()
                        .gap_2()
                        .px_4()
                        .py_2()
                        .items_center()
                        .rounded(cx.theme().radius_lg)
                        .border_1()
                        .border_color(color)
                        .bg(cx.theme().popover)
                        .child(Icon::new(icon).small().text_color(color))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().foreground)
                                .child(label),
                        ),
                ),
        )
    }
}

pub(super) struct FilteredDropPaths {
    pub(super) valid_paths: Vec<PathBuf>,
    pub(super) rejected_self_drive_count: usize,
}

/// Memisahkan path yang boleh diunggah dari path di drive virtual NusaDisk
/// sendiri, yang akan membuat aplikasi membaca vault sambil mengunggahnya.
pub(super) fn filter_dropped_paths(
    paths: &[PathBuf],
    mounted_drive: Option<&Path>,
) -> FilteredDropPaths {
    let (own, other): (Vec<PathBuf>, Vec<PathBuf>) = paths
        .iter()
        .cloned()
        .partition(|path| mounted_drive.is_some_and(|root| is_inside(path, root)));
    FilteredDropPaths {
        valid_paths: other.into_iter().filter(|p| p.exists()).collect(),
        rejected_self_drive_count: own.len(),
    }
}

/// `Prefix` menyamakan `Z:\`, `z:/`, dan bentuk panjang `\\?\Z:\`, yang dianggap
/// berbeda oleh `starts_with`.
#[cfg(windows)]
fn is_inside(path: &Path, root: &Path) -> bool {
    let letter = |path: &Path| match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                Some(letter.to_ascii_uppercase())
            }
            _ => None,
        },
        _ => None,
    };
    letter(path).is_some_and(|own| letter(root) == Some(own))
}

#[cfg(not(windows))]
fn is_inside(path: &Path, root: &Path) -> bool {
    path.starts_with(root)
}
