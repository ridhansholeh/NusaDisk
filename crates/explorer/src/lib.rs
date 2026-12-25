//! Fitur Explorer & Galeri Thumbnail WebP untuk NusaDisk.
//!
//! Mendukung navigasi folder (Breadcrumb), filter kategori, pencarian real-time,
//! toggle **Tabel / Galeri**, menu klik kanan, pratinjau file ([`viewer`]), native file/folder/save picker (`rfd`), drop zone
//! upload dari Windows Explorer, serta
//! dialog Buat Folder, Ganti Nama, Detail Enkripsi, dan Hapus (soft-delete).

mod move_picker;
mod pdf;
mod playback;
mod player;
mod screen;
mod viewer;

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf, Prefix};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::{
    AppContext as _, ClickEvent, Context, DragMoveEvent, Entity, ExternalPaths, FocusHandle,
    FontWeight, Image, ImageFormat, InteractiveElement as _, IntoElement, KeyDownEvent, Modifiers,
    MouseButton, MouseDownEvent, ParentElement as _, Pixels, Point, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window,
    assets::IconName as LucideIcon,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, WindowExt as _,
        alert::Alert,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        dialog::DialogFooter,
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
        scroll::ScrollableElement as _,
        v_flex,
    },
    div, img,
    prelude::FluentBuilder as _,
    px,
};
use nusadisk_core::{
    EngineCommand,
    db::{NodeKind, NodeRecord, TrashedNodeRecord},
};
use nusadisk_shared::{
    ExplorerFilter, TextKey, current_locale, format_bytes, format_unix_timestamp, tr,
    with_placeholder,
};

use move_picker::{DragPreview, DraggedNodes, MovePicker, can_move_into};
pub use player::{MediaSource, OpenMediaFuture, OpenMediaSink};
use viewer::FileViewer;
pub use viewer::{ReadFileFuture, ReadFileSink};

type CommandSink = Rc<dyn Fn(EngineCommand)>;
type OpenInDriveSink = Rc<dyn Fn(String)>;
type NodeAction = fn(&mut ExplorerPanel, NodeRecord, &mut Window, &mut Context<ExplorerPanel>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Table,
    Gallery,
}

/// Folder tujuan di bawah kursor selama file dari luar aplikasi sedang ditarik.
#[derive(Clone)]
struct DropTarget {
    parent_id: Option<String>,
    name: SharedString,
}

/// Hasil pemindahan terakhir yang perlu diketahui pengguna.
enum MoveNotice {
    /// Nama baru item yang bentrok di folder tujuan.
    Renamed(Vec<String>),
    IntoDescendant,
    Failed(String),
}

/// Panel utama Explorer & Galeri yang dimiliki sebagai `Entity<ExplorerPanel>`.
pub struct ExplorerPanel {
    filter: ExplorerFilter,
    view_mode: ViewMode,
    current_parent_id: Option<String>,
    breadcrumbs: Vec<NodeRecord>,
    nodes: Vec<NodeRecord>,
    /// Item terpilih; selalu bagian dari `nodes`.
    selected_ids: HashSet<String>,
    /// Item yang terakhir dipilih tanpa Shift: ujung tetap untuk Shift+Klik.
    selection_anchor_id: Option<String>,
    focus_handle: FocusHandle,
    trashed_items: Vec<TrashedNodeRecord>,
    thumbnails: HashMap<String, Arc<Image>>,
    search_input: Entity<InputState>,
    search_query: String,
    telegram_connected: bool,
    mounted_drive: Option<char>,
    drop_target: Option<DropTarget>,
    self_drive_warning: bool,
    move_notice: Option<MoveNotice>,
    /// Dialog "Pindahkan ke…" yang menunggu daftar folder.
    move_picker: Option<WeakEntity<MovePicker>>,
    viewer: Option<WeakEntity<FileViewer>>,
    send_command: CommandSink,
    on_open_in_drive: Option<OpenInDriveSink>,
    read_file: Option<ReadFileSink>,
    open_media: Option<OpenMediaSink>,
    _search_sub: Subscription,
}

impl ExplorerPanel {
    pub fn new(send_command: CommandSink, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input = cx.new(|cx| {
            let input = InputState::new(window, cx);
            with_placeholder(input, TextKey::ExplorerSearchPlaceholder, window, cx)
        });
        let search_sub = cx.subscribe(&search_input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let next = input.read(cx).value().to_string();
                if next != this.search_query {
                    this.search_query = next;
                    this.clear_selection(cx);
                    this.refresh(cx);
                }
            }
        });

        Self {
            filter: ExplorerFilter::All,
            view_mode: ViewMode::Table,
            current_parent_id: None,
            breadcrumbs: Vec::new(),
            nodes: Vec::new(),
            selected_ids: HashSet::new(),
            selection_anchor_id: None,
            focus_handle: cx.focus_handle(),
            trashed_items: Vec::new(),
            thumbnails: HashMap::new(),
            search_input,
            search_query: String::new(),
            telegram_connected: false,
            mounted_drive: None,
            drop_target: None,
            self_drive_warning: false,
            move_notice: None,
            move_picker: None,
            viewer: None,
            send_command,
            on_open_in_drive: None,
            read_file: None,
            open_media: None,
            _search_sub: search_sub,
        }
    }

    pub fn set_open_in_drive_handler(&mut self, handler: OpenInDriveSink) {
        self.on_open_in_drive = Some(handler);
    }

    /// Cara membaca isi file ke RAM untuk pratinjau, terlepas dari virtual drive.
    pub fn set_read_file_handler(&mut self, handler: ReadFileSink) {
        self.read_file = Some(handler);
    }

    /// Cara menyiapkan video dan audio untuk pemutar, terlepas dari virtual drive.
    pub fn set_open_media_handler(&mut self, handler: OpenMediaSink) {
        self.open_media = Some(handler);
    }

    /// Menutup semua dialog dan membuang isi file yang sedang dipratinjau.
    pub fn on_vault_locked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(viewer) = self.viewer.take().and_then(|v| v.upgrade()) {
            viewer.update(cx, |viewer, cx| viewer.clear(window, cx));
        }
        window.close_all_dialogs(cx);
    }

    pub fn set_mounted_drive(&mut self, drive: Option<char>, cx: &mut Context<Self>) {
        if self.mounted_drive != drive {
            self.mounted_drive = drive;
            cx.notify();
        }
    }

    pub fn filter(&self) -> ExplorerFilter {
        self.filter
    }

    pub fn set_filter(&mut self, filter: ExplorerFilter, cx: &mut Context<Self>) {
        if self.filter != filter {
            self.filter = filter;
            self.move_notice = None;
            self.clear_selection(cx);
            if filter == ExplorerFilter::Photos {
                self.view_mode = ViewMode::Gallery;
            } else if filter == ExplorerFilter::Trash {
                self.view_mode = ViewMode::Table;
                self.current_parent_id = None;
            }
            self.refresh(cx);
            cx.notify();
        }
    }

    pub fn set_telegram_connected(&mut self, connected: bool, cx: &mut Context<Self>) {
        if self.telegram_connected != connected {
            self.telegram_connected = connected;
            cx.notify();
        }
    }

    pub fn refresh(&self, _cx: &mut Context<Self>) {
        let category = match self.filter {
            ExplorerFilter::All => "all",
            ExplorerFilter::Photos => "photos",
            ExplorerFilter::Videos => "videos",
            ExplorerFilter::IsoArchives => "iso",
            ExplorerFilter::Trash => "trash",
        };
        let search = if self.search_query.trim().is_empty() {
            None
        } else {
            Some(self.search_query.trim().to_owned())
        };
        (self.send_command)(EngineCommand::ListNodesFiltered {
            parent_id: if self.filter == ExplorerFilter::Trash {
                None
            } else {
                self.current_parent_id.clone()
            },
            category: Some(category.to_owned()),
            search,
        });
    }

    pub fn on_explorer_snapshot(
        &mut self,
        parent_id: Option<String>,
        breadcrumbs: Vec<NodeRecord>,
        nodes: Vec<NodeRecord>,
        trashed_items: Vec<TrashedNodeRecord>,
        cx: &mut Context<Self>,
    ) {
        if self.filter != ExplorerFilter::Trash {
            self.current_parent_id = parent_id;
        }
        self.breadcrumbs = breadcrumbs;

        // Minta thumbnail terenkripsi yang belum di-cache untuk file gambar/video.
        let missing_thumbs: Vec<String> = nodes
            .iter()
            .filter(|n| {
                n.kind == NodeKind::File
                    && !self.thumbnails.contains_key(&n.id)
                    && n.mime_type
                        .as_deref()
                        .is_some_and(|m| m.starts_with("image/") || m.starts_with("video/"))
            })
            .map(|n| n.id.clone())
            .collect();
        if !missing_thumbs.is_empty() {
            (self.send_command)(EngineCommand::LoadThumbnails {
                node_ids: missing_thumbs,
            });
        }

        self.nodes = nodes;
        // Item yang sudah tidak tampil tidak boleh ikut dipindahkan diam-diam.
        self.selected_ids = self.selected_nodes().into_iter().map(|n| n.id).collect();
        self.trashed_items = trashed_items;
        cx.notify();
    }

    pub fn on_thumbnails_loaded(
        &mut self,
        items: Vec<(String, u32, u32, Vec<u8>)>,
        cx: &mut Context<Self>,
    ) {
        for (node_id, _w, _h, webp_bytes) in items {
            let image = Arc::new(Image::from_bytes(ImageFormat::Webp, webp_bytes));
            self.thumbnails.insert(node_id, image);
        }
        cx.notify();
    }

    pub fn on_nodes_moved(&mut self, renamed: Vec<String>, cx: &mut Context<Self>) {
        self.move_notice = (!renamed.is_empty()).then_some(MoveNotice::Renamed(renamed));
        self.clear_selection(cx);
    }

    pub fn on_move_failed(
        &mut self,
        into_descendant: bool,
        message: String,
        cx: &mut Context<Self>,
    ) {
        self.move_notice = Some(if into_descendant {
            MoveNotice::IntoDescendant
        } else {
            MoveNotice::Failed(message)
        });
        cx.notify();
    }

    pub fn on_all_folders_listed(&mut self, folders: Vec<NodeRecord>, cx: &mut Context<Self>) {
        if let Some(picker) = self.move_picker.take().and_then(|p| p.upgrade()) {
            picker.update(cx, |picker, cx| picker.set_folders(folders, cx));
        }
    }

    fn move_nodes(
        &mut self,
        nodes: &[NodeRecord],
        target_parent_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.move_notice = None;
        cx.notify();
        (self.send_command)(EngineCommand::MoveNodes {
            node_ids: nodes.iter().map(|n| n.id.clone()).collect(),
            target_parent_id,
        });
    }

    /// Item terpilih menurut urutan tampilan.
    fn selected_nodes(&self) -> Vec<NodeRecord> {
        self.nodes
            .iter()
            .filter(|n| self.selected_ids.contains(&n.id))
            .cloned()
            .collect()
    }

    fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.selected_ids.clear();
        self.selection_anchor_id = None;
        cx.notify();
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        self.selected_ids = self.nodes.iter().map(|n| n.id.clone()).collect();
        cx.notify();
    }

    /// Memilih rentang dari jangkar bila Shift ditekan (Ctrl+Shift menambahkannya
    /// ke pilihan yang ada); selain itu membalik pilihan satu item.
    fn select_node(&mut self, id: &str, modifiers: Modifiers, cx: &mut Context<Self>) {
        if modifiers.shift {
            if !modifiers.secondary(cx) {
                self.selected_ids.clear();
            }
            let range = nodes_between(&self.nodes, self.selection_anchor_id.as_deref(), id);
            self.selected_ids.extend(range.iter().map(|n| n.id.clone()));
            self.selection_anchor_id
                .get_or_insert_with(|| id.to_owned());
        } else {
            if !self.selected_ids.remove(id) {
                self.selected_ids.insert(id.to_owned());
            }
            self.selection_anchor_id = Some(id.to_owned());
        }
        cx.notify();
    }

    /// Klik pada baris atau kartu: memilih bila Ctrl/Shift ditekan, selain itu membuka.
    fn click_node(
        &mut self,
        node: &NodeRecord,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if modifiers.shift || modifiers.secondary(cx) {
            self.select_node(&node.id, modifiers, cx);
        } else {
            self.open_node(node.clone(), window, cx);
        }
    }

    /// Masuk ke folder, atau menampilkan isi file di dalam aplikasi.
    fn open_node(&mut self, node: NodeRecord, window: &mut Window, cx: &mut Context<Self>) {
        if node.kind == NodeKind::Folder {
            self.navigate_to(Some(node.id), cx);
        } else {
            self.open_viewer(node, window, cx);
        }
    }

    fn menu_item(
        panel: &WeakEntity<Self>,
        node: &NodeRecord,
        label: &'static str,
        icon: LucideIcon,
        action: NodeAction,
    ) -> PopupMenuItem {
        let (panel, node) = (panel.clone(), node.clone());
        PopupMenuItem::new(label)
            .icon(icon)
            .on_click(move |_, window, cx| {
                let _ = panel.update(cx, |this, cx| action(this, node.clone(), window, cx));
            })
    }

    /// Menu klik kanan untuk satu item vault. Hanya pemindahan yang berlaku untuk
    /// seluruh pilihan; aksi lain untuk item yang diklik.
    fn node_menu(
        panel: WeakEntity<Self>,
        node: NodeRecord,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        move |menu, _, cx| {
            let Some(this) = panel.upgrade() else {
                return menu;
            };
            let this = this.read(cx);
            let is_file = node.kind == NodeKind::File;
            let item = |label, icon, action: NodeAction| {
                Self::menu_item(&panel, &node, tr(cx, label), icon, action)
            };
            menu.item(if is_file {
                item(TextKey::ActionOpenPreview, LucideIcon::Eye, Self::open_node)
            } else {
                item(
                    TextKey::ActionOpenFolder,
                    LucideIcon::FolderOpen,
                    Self::open_node,
                )
            })
            .when(is_file && this.mounted_drive.is_some(), |menu| {
                menu.item(item(
                    TextKey::ActionOpenInDrive,
                    LucideIcon::ExternalLink,
                    |this, node, _, _| this.open_in_drive(&node),
                ))
            })
            .when(is_file, |menu| {
                let download = item(
                    TextKey::ActionDownload,
                    LucideIcon::Download,
                    |this, node, window, cx| this.pick_download(node, window, cx),
                );
                menu.item(download.disabled(!this.telegram_connected))
            })
            .item(item(
                TextKey::ActionMoveTo,
                LucideIcon::FolderInput,
                |this, node, window, cx| {
                    let nodes = if this.selected_ids.contains(&node.id) {
                        this.selected_nodes()
                    } else {
                        vec![node]
                    };
                    this.open_move_dialog(nodes, window, cx);
                },
            ))
            .item(item(
                TextKey::ActionRename,
                LucideIcon::Pencil,
                |this, node, window, cx| this.open_rename_dialog(node, window, cx),
            ))
            .item(item(
                TextKey::ActionDetails,
                LucideIcon::Info,
                |this, node, window, cx| this.open_details_dialog(node, window, cx),
            ))
            .separator()
            .item(
                item(
                    TextKey::ActionDelete,
                    LucideIcon::Trash,
                    |this, node, window, cx| this.open_delete_dialog(node, window, cx),
                )
                .danger(),
            )
        }
    }

    fn trash_menu(
        panel: WeakEntity<Self>,
        node: NodeRecord,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        move |menu, _, cx| {
            menu.item(Self::menu_item(
                &panel,
                &node,
                tr(cx, TextKey::ActionRestore),
                LucideIcon::Undo2,
                |this, node, _, _| {
                    (this.send_command)(EngineCommand::RestoreNode { node_id: node.id });
                },
            ))
            .item(
                Self::menu_item(
                    &panel,
                    &node,
                    tr(cx, TextKey::ActionDeletePermanently),
                    LucideIcon::Trash,
                    |this, node, window, cx| this.open_purge_confirm_dialog(node, window, cx),
                )
                .danger(),
            )
        }
    }

    /// Checkbox tidak mengambil fokus saat diklik; tanpa ini Ctrl+A tetap menuju
    /// kolom pencarian yang terakhir dipakai.
    fn take_focus(&mut self, _: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
    }

    /// Ctrl+A dan Esc selama fokus berada di panel; dialog dan kolom pencarian
    /// menangani tombolnya sendiri lebih dulu.
    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        if key.key == "escape" && !self.selected_ids.is_empty() {
            self.clear_selection(cx);
        } else if key.key == "a"
            && key.modifiers == Modifiers::secondary_key(cx)
            && self.filter != ExplorerFilter::Trash
        {
            self.select_all(cx);
        } else {
            return;
        }
        cx.stop_propagation();
    }

    fn navigate_to(&mut self, parent_id: Option<String>, cx: &mut Context<Self>) {
        self.move_notice = None;
        self.clear_selection(cx);
        self.current_parent_id = parent_id;
        self.filter = ExplorerFilter::All;
        self.refresh(cx);
        cx.notify();
    }

    /// Folder aktif sebagai tujuan drop di area umum Explorer.
    fn current_drop_target(&self, cx: &gpui_kit::App) -> DropTarget {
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

    fn drop_files(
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
        let dropped = filter_dropped_paths(paths.paths(), self.mounted_drive);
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
    fn folder_drop_target<E: gpui_kit::InteractiveElement + gpui_kit::Styled>(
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
    fn render_drop_overlay(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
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

    fn pick_upload_files(&mut self, window: &Window, cx: &mut Context<Self>) {
        let send = self.send_command.clone();
        let parent_id = self.current_parent_id.clone();
        let (tx, rx) = async_channel::bounded(1);
        // Tanpa induk, dialog tidak modal: klik di aplikasi menutupinya.
        let dialog = rfd::FileDialog::new().set_parent(window);
        std::thread::spawn(move || {
            let files = dialog.pick_files();
            let _ = tx.send_blocking(files);
        });
        cx.spawn(async move |_this, _cx| {
            if let Ok(Some(paths)) = rx.recv().await
                && !paths.is_empty()
            {
                (send)(EngineCommand::EnqueueUploads { paths, parent_id });
            }
        })
        .detach();
    }

    fn pick_upload_folder(&mut self, window: &Window, cx: &mut Context<Self>) {
        let send = self.send_command.clone();
        let parent_id = self.current_parent_id.clone();
        let (tx, rx) = async_channel::bounded(1);
        let dialog = rfd::FileDialog::new().set_parent(window);
        std::thread::spawn(move || {
            let folder = dialog.pick_folder();
            let _ = tx.send_blocking(folder);
        });
        cx.spawn(async move |_this, _cx| {
            if let Ok(Some(path)) = rx.recv().await {
                (send)(EngineCommand::EnqueueUploads {
                    paths: vec![path],
                    parent_id,
                });
            }
        })
        .detach();
    }

    fn pick_download(&self, node: NodeRecord, window: &Window, cx: &mut Context<Self>) {
        let send = self.send_command.clone();
        let node_id = node.id;
        let name = node.name;
        let (tx, rx) = async_channel::bounded(1);
        let dialog = rfd::FileDialog::new()
            .set_parent(window)
            .set_file_name(&name);
        std::thread::spawn(move || {
            let dest = dialog.save_file();
            let _ = tx.send_blocking(dest);
        });
        cx.spawn(async move |_this, _cx| {
            if let Ok(Some(dest_path)) = rx.recv().await {
                (send)(EngineCommand::EnqueueDownload { node_id, dest_path });
            }
        })
        .detach();
    }

    fn open_new_folder_dialog(&self, window: &mut Window, cx: &mut Context<Self>) {
        let send = self.send_command.clone();
        let parent_id = self.current_parent_id.clone();
        let title = tr(cx, TextKey::DialogNewFolderTitle);
        let create_label = tr(cx, TextKey::ActionCreate);
        let cancel_label = tr(cx, TextKey::ActionCancel);
        let input = cx.new(|cx| {
            let input = InputState::new(window, cx);
            with_placeholder(input, TextKey::DialogNewFolderPlaceholder, window, cx)
        });

        window.open_dialog(cx, move |dialog, _, _| {
            let input_read = input.clone();
            let send = send.clone();
            let parent_id = parent_id.clone();
            dialog
                .title(title)
                .child(div().py_2().child(Input::new(&input)))
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("dlg-nf-cancel")
                                .cursor_pointer()
                                .label(cancel_label)
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("dlg-nf-create")
                                .primary()
                                .cursor_pointer()
                                .label(create_label)
                                .on_click(move |_, window, cx| {
                                    let name = input_read.read(cx).value().to_string();
                                    if !name.trim().is_empty() {
                                        (send)(EngineCommand::CreateFolder {
                                            parent_id: parent_id.clone(),
                                            name,
                                        });
                                        window.close_dialog(cx);
                                    }
                                }),
                        ),
                )
        });
    }

    fn open_rename_dialog(&self, node: NodeRecord, window: &mut Window, cx: &mut Context<Self>) {
        let send = self.send_command.clone();
        let title = tr(cx, TextKey::DialogRenameTitle);
        let save_label = tr(cx, TextKey::ActionSave);
        let cancel_label = tr(cx, TextKey::ActionCancel);
        let initial_name = node.name.clone();
        let node_id = node.id.clone();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(initial_name));

        window.open_dialog(cx, move |dialog, _, _| {
            let input_read = input.clone();
            let send = send.clone();
            let node_id = node_id.clone();
            dialog
                .title(title)
                .child(div().py_2().child(Input::new(&input)))
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("dlg-rn-cancel")
                                .cursor_pointer()
                                .label(cancel_label)
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("dlg-rn-save")
                                .primary()
                                .cursor_pointer()
                                .label(save_label)
                                .on_click(move |_, window, cx| {
                                    let new_name = input_read.read(cx).value().to_string();
                                    if !new_name.trim().is_empty() {
                                        (send)(EngineCommand::RenameNode {
                                            node_id: node_id.clone(),
                                            new_name,
                                        });
                                        window.close_dialog(cx);
                                    }
                                }),
                        ),
                )
        });
    }

    fn open_move_dialog(
        &mut self,
        nodes: Vec<NodeRecord>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = tr(cx, TextKey::ActionMoveTo);
        let confirm_label = tr(cx, TextKey::DialogMoveConfirm);
        let cancel_label = tr(cx, TextKey::ActionCancel);
        let panel = cx.entity().downgrade();
        let picker = cx.new(|cx| MovePicker::new(nodes, window, cx));
        self.move_picker = Some(picker.downgrade());
        (self.send_command)(EngineCommand::ListAllFolders);

        let content = picker.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let target_id = content.read(cx).selected_target().map(|t| t.id.clone());
            let panel = panel.clone();
            let picker = content.clone();
            dialog.title(title).child(content.clone()).footer(
                DialogFooter::new()
                    .child(
                        Button::new("dlg-mv-cancel")
                            .cursor_pointer()
                            .label(cancel_label)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("dlg-mv-confirm")
                            .debug_selector(|| "move-confirm".to_owned())
                            .primary()
                            .disabled(target_id.is_none())
                            .when(target_id.is_some(), |b| b.cursor_pointer())
                            .label(confirm_label)
                            .on_click(move |_, window, cx| {
                                let Some(target_id) = target_id.clone() else {
                                    return;
                                };
                                let nodes = picker.read(cx).nodes.clone();
                                let _ = panel.update(cx, |panel, cx| {
                                    panel.move_nodes(&nodes, target_id, cx);
                                });
                                window.close_dialog(cx);
                            }),
                    ),
            )
        });
        picker.update(cx, |picker, cx| picker.focus_search(window, cx));
    }

    /// Banner hasil pemindahan: nama yang diganti atau alasan penolakan.
    fn render_move_notice(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let id = "move-notice";
        let alert = match self.move_notice.as_ref()? {
            MoveNotice::Renamed(names) => {
                let shown = names.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
                let more = match names.len().saturating_sub(3) {
                    0 => String::new(),
                    rest => format!(" (+{rest})"),
                };
                let label = tr(cx, TextKey::ExplorerMoveRenamed);
                Alert::info(id, format!("{label} {shown}{more}"))
            }
            MoveNotice::IntoDescendant => {
                Alert::warning(id, tr(cx, TextKey::ExplorerMoveErrorCycle))
            }
            MoveNotice::Failed(message) => Alert::error(
                id,
                format!("{} {message}", tr(cx, TextKey::ExplorerMoveError)),
            ),
        };
        Some(
            div()
                .px_4()
                .pt_2()
                .child(alert.on_close(cx.listener(|this, _, _, cx| {
                    this.move_notice = None;
                    cx.notify();
                }))),
        )
    }

    fn open_in_drive(&self, node: &NodeRecord) {
        if let Some(handler) = &self.on_open_in_drive {
            handler(node.id.clone());
        }
    }

    fn open_viewer(&mut self, node: NodeRecord, window: &mut Window, cx: &mut Context<Self>) {
        let images = self.nodes.iter().filter(|n| viewer::is_image(n));
        let siblings = images.cloned().collect();
        let panel = cx.entity().downgrade();
        let sinks = (self.read_file.clone(), self.open_media.clone());
        let viewer = cx.new(|cx| FileViewer::new(panel, sinks, node, siblings, window, cx));
        self.viewer = Some(viewer.downgrade());
        let focus_handle = viewer.read(cx).focus_handle.clone();
        window.open_dialog(cx, move |dialog, window, cx| {
            dialog
                .title(viewer.read(cx).node.name.clone())
                .w(window.viewport_size().width)
                .centered()
                .child(viewer.clone())
        });
        window.focus(&focus_handle, cx);
    }

    fn open_details_dialog(&self, node: NodeRecord, window: &mut Window, cx: &mut Context<Self>) {
        let title = tr(cx, TextKey::DialogDetailsTitle);
        let close_label = tr(cx, TextKey::ActionClose);
        let name_label = tr(cx, TextKey::ExplorerColName);
        let size_label = tr(cx, TextKey::ExplorerColSize);
        let type_label = tr(cx, TextKey::ExplorerColType);
        let enc_badge = tr(cx, TextKey::ExplorerEncryptedBadge);
        let hash_hex = node
            .blake3_hash
            .map(|h| blake3_hex(&h))
            .unwrap_or_else(|| "—".to_owned());
        let mime = node.mime_type.clone().unwrap_or_else(|| {
            if node.kind == NodeKind::Folder {
                "folder"
            } else {
                "—"
            }
            .to_owned()
        });
        let size_text = if node.kind == NodeKind::Folder {
            "—".to_owned()
        } else {
            format_bytes(node.size_bytes)
        };
        let node_name = node.name.clone();

        window.open_dialog(cx, move |dialog, _, cx| {
            dialog
                .title(title)
                .child(
                    v_flex()
                        .gap_2()
                        .py_2()
                        .child(detail_row(name_label, node_name.clone(), cx))
                        .child(detail_row(size_label, size_text.clone(), cx))
                        .child(detail_row(type_label, mime.clone(), cx))
                        .child(detail_row("Enkripsi", enc_badge.to_owned(), cx))
                        .child(detail_row("BLAKE3", hash_hex.clone(), cx)),
                )
                .footer(
                    DialogFooter::new().child(
                        Button::new("dlg-dt-close")
                            .cursor_pointer()
                            .label(close_label)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
                )
        });
    }

    fn open_delete_dialog(&self, node: NodeRecord, window: &mut Window, cx: &mut Context<Self>) {
        let send = self.send_command.clone();
        let title = format!("{} “{}”?", tr(cx, TextKey::ActionDelete), node.name);
        let trash_body = tr(cx, TextKey::DialogDeleteConfirmBody);
        let perm_checkbox_label = tr(cx, TextKey::DialogDeletePermanentCheckbox);
        let perm_warning = tr(cx, TextKey::DialogDeletePermanentWarning);
        let move_to_trash_label = tr(cx, TextKey::ActionMoveToTrash);
        let perm_delete_label = tr(cx, TextKey::ActionDeletePermanently);
        let cancel_label = tr(cx, TextKey::ActionCancel);
        let node_id = node.id.clone();
        let permanent_state = cx.new(|_| false);

        window.open_dialog(cx, move |dialog, _, cx| {
            let send = send.clone();
            let node_id = node_id.clone();
            let perm_state_toggle = permanent_state.clone();
            let is_permanent = *permanent_state.read(cx);
            let confirm_label = if is_permanent {
                perm_delete_label
            } else {
                move_to_trash_label
            };
            dialog
                .title(title.clone())
                .child(
                    v_flex()
                        .gap_3()
                        .py_2()
                        .child(
                            div()
                                .text_sm()
                                .text_color(if is_permanent {
                                    cx.theme().danger
                                } else {
                                    cx.theme().muted_foreground
                                })
                                .child(if is_permanent {
                                    perm_warning
                                } else {
                                    trash_body
                                }),
                        )
                        .child(
                            Checkbox::new("dlg-del-permanent")
                                .label(perm_checkbox_label)
                                .checked(is_permanent)
                                .on_change(move |checked, window, cx| {
                                    perm_state_toggle.update(cx, |v, cx| {
                                        *v = *checked;
                                        cx.notify();
                                    });
                                    window.refresh();
                                }),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("dlg-del-cancel")
                                .cursor_pointer()
                                .label(cancel_label)
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("dlg-del-confirm")
                                .when(is_permanent, |b| b.danger())
                                .when(!is_permanent, |b| b.primary())
                                .cursor_pointer()
                                .label(confirm_label)
                                .on_click(move |_, window, cx| {
                                    if is_permanent {
                                        (send)(EngineCommand::PurgeNodes {
                                            node_ids: vec![node_id.clone()],
                                        });
                                    } else {
                                        (send)(EngineCommand::DeleteNode {
                                            node_id: node_id.clone(),
                                        });
                                    }
                                    window.close_dialog(cx);
                                }),
                        ),
                )
        });
    }

    fn open_purge_confirm_dialog(
        &self,
        node: NodeRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let send = self.send_command.clone();
        let title = format!(
            "{} “{}”?",
            tr(cx, TextKey::ActionDeletePermanently),
            node.name
        );
        let body = tr(cx, TextKey::DialogDeletePermanentWarning);
        let confirm_label = tr(cx, TextKey::ActionDeletePermanently);
        let cancel_label = tr(cx, TextKey::ActionCancel);
        let node_id = node.id;

        window.open_dialog(cx, move |dialog, _, cx| {
            let send = send.clone();
            let node_id = node_id.clone();
            dialog
                .title(title.clone())
                .child(
                    div()
                        .py_2()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(body),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("dlg-purge-cancel")
                                .cursor_pointer()
                                .label(cancel_label)
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("dlg-purge-confirm")
                                .danger()
                                .cursor_pointer()
                                .label(confirm_label)
                                .on_click(move |_, window, cx| {
                                    (send)(EngineCommand::PurgeNodes {
                                        node_ids: vec![node_id.clone()],
                                    });
                                    window.close_dialog(cx);
                                }),
                        ),
                )
        });
    }

    fn open_empty_trash_dialog(&self, window: &mut Window, cx: &mut Context<Self>) {
        let send = self.send_command.clone();
        let title = tr(cx, TextKey::DialogEmptyTrashTitle);
        let body = tr(cx, TextKey::DialogEmptyTrashBody);
        let confirm_label = tr(cx, TextKey::ActionEmptyTrash);
        let cancel_label = tr(cx, TextKey::ActionCancel);

        window.open_dialog(cx, move |dialog, _, cx| {
            let send = send.clone();
            dialog
                .title(title)
                .child(
                    div()
                        .py_2()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(body),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("dlg-empty-trash-cancel")
                                .cursor_pointer()
                                .label(cancel_label)
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("dlg-empty-trash-confirm")
                                .danger()
                                .cursor_pointer()
                                .label(confirm_label)
                                .on_click(move |_, window, cx| {
                                    (send)(EngineCommand::EmptyTrash);
                                    window.close_dialog(cx);
                                }),
                        ),
                )
        });
    }

    fn node_icon(node: &NodeRecord) -> LucideIcon {
        if node.kind == NodeKind::Folder {
            return LucideIcon::Folder;
        }
        let mime = node.mime_type.as_deref().unwrap_or("");
        if mime.starts_with("image/") {
            LucideIcon::Image
        } else if mime.starts_with("video/") {
            LucideIcon::Video
        } else {
            LucideIcon::File
        }
    }

    fn render_breadcrumbs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut bar = h_flex()
            .flex_1()
            .min_w(px(120.0))
            .gap_1()
            .items_center()
            .flex_wrap()
            .child(
                self.folder_drop_target(
                    div().rounded(cx.theme().radius),
                    None,
                    tr(cx, TextKey::ExplorerRootBreadcrumb),
                    cx,
                )
                .child(
                    Button::new("bc-root")
                        .xsmall()
                        .ghost()
                        .cursor_pointer()
                        .icon(LucideIcon::HardDrive)
                        .label(tr(cx, TextKey::ExplorerRootBreadcrumb))
                        .on_click(cx.listener(|this, _, _, cx| this.navigate_to(None, cx))),
                ),
            );
        for crumb in &self.breadcrumbs {
            let id = crumb.id.clone();
            let bc_id = SharedString::from(format!("bc-{}", crumb.id));
            bar = bar
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("/"),
                )
                .child(
                    self.folder_drop_target(
                        div().rounded(cx.theme().radius),
                        Some(crumb.id.clone()),
                        crumb.name.clone(),
                        cx,
                    )
                    .child(
                        Button::new(bc_id)
                            .xsmall()
                            .ghost()
                            .cursor_pointer()
                            .label(crumb.name.clone())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.navigate_to(Some(id.clone()), cx);
                            })),
                    ),
                );
        }
        // Ikut `flex_wrap`: turun ke baris kedua saat jendela sempit, bukan
        // mendorong tombol unggah keluar layar.
        bar.when(!self.nodes.is_empty(), |bar| {
            bar.child(
                div()
                    .ml_auto()
                    .text_xs()
                    .whitespace_nowrap()
                    .text_color(cx.theme().muted_foreground)
                    .child(self.view_summary(cx)),
            )
        })
    }

    fn view_summary(&self, cx: &Context<Self>) -> String {
        let (folders, files, bytes) = summarize_visible_nodes(&self.nodes);
        if files == 0 {
            return format!("{folders} {}", tr(cx, TextKey::StatusFolderUnit));
        }
        let unit = if folders == 0 {
            TextKey::StatusFileUnit
        } else {
            TextKey::ExplorerViewSummaryItems
        };
        format!(
            "{} {} · {}",
            folders + files,
            tr(cx, unit),
            format_bytes(bytes)
        )
    }

    /// Baris tetap di atas daftar: aksi massal selama ada item terpilih, selain
    /// itu judul kolom Tabel. Tingginya sama agar baris Tabel tidak bergeser.
    fn render_list_header(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let count = self.selected_ids.len();
        if count == 0 && self.view_mode == ViewMode::Gallery {
            return None;
        }
        let all = count > 0 && count == self.nodes.len();
        let select_all_label = tr(cx, TextKey::ActionSelectAll);
        let header = h_flex()
            .w_full()
            .h(px(36.0))
            .flex_none()
            .px_4()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted)
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .child(
                div().w(px(28.0)).flex_none().child(
                    Checkbox::new("pick-all")
                        .debug_selector(|| "pick-all".to_owned())
                        .small()
                        .cursor_pointer()
                        .checked(all)
                        .indeterminate(count > 0 && !all)
                        .tooltip(select_all_label)
                        .accessibility_label(select_all_label)
                        .on_mouse_down(MouseButton::Left, cx.listener(Self::take_focus))
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            if *checked {
                                this.select_all(cx);
                            } else {
                                this.clear_selection(cx);
                            }
                        })),
                ),
            );
        Some(if count == 0 {
            header
                .text_color(cx.theme().muted_foreground)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(tr(cx, TextKey::ExplorerColName)),
                )
                .child(div().w(px(110.0)).child(tr(cx, TextKey::ExplorerColSize)))
                .child(div().w(px(100.0)).child(tr(cx, TextKey::ExplorerColType)))
                .child(
                    div()
                        .w(px(178.0))
                        .child(tr(cx, TextKey::ExplorerColActions)),
                )
        } else {
            header
                .gap_2()
                .child(div().flex_1().min_w_0().truncate().child(format!(
                    "{count} {}",
                    tr(cx, TextKey::ExplorerSelectedCount)
                )))
                .child(
                    Button::new("bulk-move")
                        .debug_selector(|| "bulk-move".to_owned())
                        .xsmall()
                        .primary()
                        .cursor_pointer()
                        .icon(LucideIcon::FolderInput)
                        .label(tr(cx, TextKey::ActionMoveTo))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_move_dialog(this.selected_nodes(), window, cx);
                        })),
                )
                .child(
                    Button::new("bulk-clear")
                        .xsmall()
                        .ghost()
                        .cursor_pointer()
                        .icon(LucideIcon::X)
                        .label(tr(cx, TextKey::ActionClearSelection))
                        .on_click(cx.listener(|this, _, _, cx| this.clear_selection(cx))),
                )
        })
    }

    /// Kotak centang satu item. Shift+Klik di sini juga memilih rentang.
    fn render_node_checkbox(&self, node: &NodeRecord, cx: &mut Context<Self>) -> Checkbox {
        let id = node.id.clone();
        Checkbox::new(SharedString::from(format!("pick-{}", node.id)))
            .debug_selector(|| format!("pick-{}", node.id))
            .small()
            .cursor_pointer()
            .checked(self.selected_ids.contains(&node.id))
            .accessibility_label(node.name.clone())
            .on_mouse_down(MouseButton::Left, cx.listener(Self::take_focus))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.select_node(&id, window.modifiers(), cx);
            }))
    }

    /// Yang ikut terbawa saat `node` ditarik: seluruh pilihan bila `node` terpilih.
    fn dragged_with(&self, node: &NodeRecord, selected: &Rc<[NodeRecord]>) -> DraggedNodes {
        DraggedNodes(if self.selected_ids.contains(&node.id) {
            selected.clone()
        } else {
            Rc::new([node.clone()])
        })
    }

    fn render_table_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let selected: Rc<[NodeRecord]> = self.selected_nodes().into();
        let mut list = v_flex().w_full().min_h_0();

        for node in &self.nodes {
            let is_folder = node.kind == NodeKind::Folder;
            let row_id = SharedString::from(format!("node-row-{}", node.id));
            let dl_id = SharedString::from(format!("node-dl-{}", node.id));
            let rn_id = SharedString::from(format!("node-rn-{}", node.id));
            let dt_id = SharedString::from(format!("node-dt-{}", node.id));
            let del_id = SharedString::from(format!("node-del-{}", node.id));
            let node_main = node.clone();
            let node_mv = node.clone();
            let node_dl = node.clone();
            let node_rn = node.clone();
            let node_dt = node.clone();
            let node_del = node.clone();
            let size_text = if is_folder {
                "—".to_owned()
            } else {
                format_bytes(node.size_bytes)
            };
            let type_text = if is_folder {
                tr(cx, TextKey::ExplorerTypeFolder)
            } else {
                tr(cx, TextKey::ExplorerTypeFile)
            };

            list = list.child(
                h_flex()
                    .id(row_id)
                    .w_full()
                    .px_4()
                    .py_2()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .when(self.selected_ids.contains(&node.id), |row| {
                        row.bg(cx.theme().primary.opacity(0.1))
                    })
                    .hover(|s| s.bg(cx.theme().accent))
                    .map(|row| {
                        if is_folder {
                            self.folder_drop_target(
                                row,
                                Some(node.id.clone()),
                                node.name.clone(),
                                cx,
                            )
                        } else {
                            row
                        }
                    })
                    .child(
                        div()
                            .w(px(28.0))
                            .flex_none()
                            .child(self.render_node_checkbox(node, cx)),
                    )
                    .child(
                        h_flex()
                            .id(SharedString::from(format!("node-main-{}", node.id)))
                            .debug_selector(|| format!("drag-{}", node.id))
                            .on_drag(self.dragged_with(node, &selected), new_drag_preview)
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                                this.click_node(&node_main, event.modifiers(), window, cx);
                            }))
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_2()
                                    .items_center()
                                    .child(Icon::new(Self::node_icon(node)).small().text_color(
                                        if is_folder {
                                            cx.theme().primary
                                        } else {
                                            cx.theme().muted_foreground
                                        },
                                    ))
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(if is_folder {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(cx.theme().foreground)
                                            .truncate()
                                            .child(node.name.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .w(px(110.0))
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_color(cx.theme().muted_foreground)
                                    .child(size_text),
                            )
                            .child(
                                div()
                                    .w(px(100.0))
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(type_text),
                            ),
                    )
                    .child(
                        h_flex()
                            .w(px(178.0))
                            .gap_1()
                            .when(!is_folder && self.mounted_drive.is_some(), |this| {
                                let node_drv = node.clone();
                                let drv_id = SharedString::from(format!("drv-{}", node.id));
                                this.child(
                                    Button::new(drv_id)
                                        .xsmall()
                                        .ghost()
                                        .cursor_pointer()
                                        .icon(LucideIcon::ExternalLink)
                                        .tooltip(tr(cx, TextKey::ActionOpenInDrive))
                                        .on_click(cx.listener(move |this, _, _, _| {
                                            this.open_in_drive(&node_drv);
                                        })),
                                )
                            })
                            .when(!is_folder, |this| {
                                this.child(
                                    Button::new(dl_id)
                                        .xsmall()
                                        .ghost()
                                        .disabled(!self.telegram_connected)
                                        .when(self.telegram_connected, |b| b.cursor_pointer())
                                        .icon(LucideIcon::Download)
                                        .tooltip(tr(cx, TextKey::ActionDownload))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.pick_download(node_dl.clone(), window, cx);
                                        })),
                                )
                            })
                            .child(
                                Button::new(rn_id)
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .icon(LucideIcon::Pencil)
                                    .tooltip(tr(cx, TextKey::ActionRename))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_rename_dialog(node_rn.clone(), window, cx);
                                    })),
                            )
                            .child(
                                Button::new(SharedString::from(format!("node-mv-{}", node.id)))
                                    .debug_selector(|| format!("move-{}", node.id))
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .icon(LucideIcon::FolderInput)
                                    .tooltip(tr(cx, TextKey::ActionMoveTo))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_move_dialog(vec![node_mv.clone()], window, cx);
                                    })),
                            )
                            .child(
                                Button::new(dt_id)
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .icon(LucideIcon::Info)
                                    .tooltip(tr(cx, TextKey::ActionDetails))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_details_dialog(node_dt.clone(), window, cx);
                                    })),
                            )
                            .child(
                                Button::new(del_id)
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .icon(LucideIcon::Trash)
                                    .tooltip(tr(cx, TextKey::ActionDelete))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_delete_dialog(node_del.clone(), window, cx);
                                    })),
                            ),
                    )
                    .context_menu(Self::node_menu(cx.entity().downgrade(), node.clone())),
            );
        }

        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scrollbar()
            .child(list)
    }

    fn render_gallery_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let selected: Rc<[NodeRecord]> = self.selected_nodes().into();
        let mut grid = h_flex().w_full().p_4().gap_3().flex_wrap().items_start();
        for node in &self.nodes {
            let is_folder = node.kind == NodeKind::Folder;
            let card_id = SharedString::from(format!("gal-{}", node.id));
            let is_selected = self.selected_ids.contains(&node.id);
            let node_open = node.clone();
            let node_mv = node.clone();
            let node_rn = node.clone();
            let node_dl = node.clone();
            let node_del = node.clone();
            let thumb_opt = self.thumbnails.get(&node.id).cloned();

            let preview = if let Some(image) = thumb_opt {
                div()
                    .w_full()
                    .h(px(110.0))
                    .rounded(cx.theme().radius)
                    .overflow_hidden()
                    .bg(cx.theme().muted)
                    .child(img(image).size_full())
                    .into_any_element()
            } else {
                v_flex()
                    .w_full()
                    .h(px(110.0))
                    .rounded(cx.theme().radius)
                    .bg(cx.theme().muted)
                    .items_center()
                    .justify_center()
                    .child(
                        Icon::new(Self::node_icon(node))
                            .large()
                            .text_color(if is_folder {
                                cx.theme().primary
                            } else {
                                cx.theme().muted_foreground
                            }),
                    )
                    .into_any_element()
            };

            let sub_text = if is_folder {
                tr(cx, TextKey::ExplorerTypeFolder).to_owned()
            } else {
                format_bytes(node.size_bytes)
            };

            grid = grid.child(
                v_flex()
                    .id(card_id.clone())
                    .group(card_id.clone())
                    .relative()
                    .w(px(164.0))
                    .gap_2()
                    .p_2()
                    .rounded(cx.theme().radius_lg)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().popover)
                    .when(is_selected, |card| {
                        card.border_color(cx.theme().primary)
                            .bg(cx.theme().primary.opacity(0.1))
                    })
                    .hover(|s| s.border_color(cx.theme().primary))
                    .map(|card| {
                        if is_folder {
                            self.folder_drop_target(
                                card,
                                Some(node.id.clone()),
                                node.name.clone(),
                                cx,
                            )
                        } else {
                            card
                        }
                    })
                    .child(
                        v_flex()
                            .id(SharedString::from(format!("gal-open-{}", node.id)))
                            .debug_selector(|| format!("drag-{}", node.id))
                            .on_drag(self.dragged_with(node, &selected), new_drag_preview)
                            .w_full()
                            .gap_2()
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                                this.click_node(&node_open, event.modifiers(), window, cx);
                            }))
                            .child(preview)
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(cx.theme().foreground)
                                    .truncate()
                                    .child(node.name.clone()),
                            ),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(12.0))
                            .left(px(12.0))
                            .when(self.selected_ids.is_empty(), |corner| {
                                corner.invisible().group_hover(card_id, |s| s.visible())
                            })
                            // Kartu di bawahnya tidak boleh ikut terklik atau tertarik.
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(
                                self.render_node_checkbox(node, cx)
                                    .p_1()
                                    .rounded(cx.theme().radius)
                                    .bg(cx.theme().popover),
                            ),
                    )
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(sub_text),
                            )
                            .child(
                                h_flex()
                                    .gap_0p5()
                                    .when(is_folder, |this| {
                                        this.child(
                                            Button::new(SharedString::from(format!(
                                                "grn-{}",
                                                node.id
                                            )))
                                            .xsmall()
                                            .ghost()
                                            .cursor_pointer()
                                            .icon(LucideIcon::Pencil)
                                            .tooltip(tr(cx, TextKey::ActionRename))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.open_rename_dialog(
                                                    node_rn.clone(),
                                                    window,
                                                    cx,
                                                );
                                            })),
                                        )
                                    })
                                    .when(!is_folder && self.mounted_drive.is_some(), |this| {
                                        let node_drv = node.clone();
                                        this.child(
                                            Button::new(SharedString::from(format!(
                                                "gdrive-{}",
                                                node.id
                                            )))
                                            .xsmall()
                                            .ghost()
                                            .cursor_pointer()
                                            .icon(LucideIcon::ExternalLink)
                                            .tooltip(tr(cx, TextKey::ActionOpenInDrive))
                                            .on_click(cx.listener(move |this, _, _, _| {
                                                this.open_in_drive(&node_drv);
                                            })),
                                        )
                                    })
                                    .when(!is_folder, |this| {
                                        this.child(
                                            Button::new(SharedString::from(format!(
                                                "gdl-{}",
                                                node.id
                                            )))
                                            .xsmall()
                                            .ghost()
                                            .disabled(!self.telegram_connected)
                                            .when(self.telegram_connected, |b| b.cursor_pointer())
                                            .icon(LucideIcon::Download)
                                            .tooltip(tr(cx, TextKey::ActionDownload))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.pick_download(node_dl.clone(), window, cx);
                                            })),
                                        )
                                    })
                                    .child(
                                        Button::new(SharedString::from(format!("gmv-{}", node.id)))
                                            .debug_selector(|| format!("move-{}", node.id))
                                            .xsmall()
                                            .ghost()
                                            .cursor_pointer()
                                            .icon(LucideIcon::FolderInput)
                                            .tooltip(tr(cx, TextKey::ActionMoveTo))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.open_move_dialog(
                                                    vec![node_mv.clone()],
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "gdel-{}",
                                            node.id
                                        )))
                                        .xsmall()
                                        .ghost()
                                        .cursor_pointer()
                                        .icon(LucideIcon::Trash)
                                        .tooltip(tr(cx, TextKey::ActionDelete))
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.open_delete_dialog(
                                                    node_del.clone(),
                                                    window,
                                                    cx,
                                                );
                                            }),
                                        ),
                                    ),
                            ),
                    )
                    .context_menu(Self::node_menu(cx.entity().downgrade(), node.clone())),
            );
        }

        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scrollbar()
            .child(grid)
    }

    fn render_trash_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let col_name = tr(cx, TextKey::ExplorerColName);
        let col_origin = tr(cx, TextKey::TrashColOriginalLocation);
        let col_size = tr(cx, TextKey::ExplorerColSize);
        let col_deleted = tr(cx, TextKey::TrashColDeletedAt);
        let col_actions = tr(cx, TextKey::ExplorerColActions);
        let item_unit = tr(cx, TextKey::TrashFolderSummaryItems);
        let restore_tip = tr(cx, TextKey::ActionRestore);
        let purge_tip = tr(cx, TextKey::ActionDeletePermanently);
        let locale = current_locale(cx);

        let mut list = v_flex().w_full().min_h_0().child(
            h_flex()
                .w_full()
                .px_4()
                .py_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().muted)
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(cx.theme().muted_foreground)
                .child(div().flex_1().min_w_0().child(col_name))
                .child(div().w(px(180.0)).child(col_origin))
                .child(div().w(px(100.0)).child(col_size))
                .child(div().w(px(140.0)).child(col_deleted))
                .child(div().w(px(96.0)).child(col_actions)),
        );

        for item in &self.trashed_items {
            let is_folder = item.node.kind == NodeKind::Folder;
            let row_id = SharedString::from(format!("trash-row-{}", item.node.id));
            let restore_id = SharedString::from(format!("trash-restore-{}", item.node.id));
            let purge_id = SharedString::from(format!("trash-purge-{}", item.node.id));
            let restore_node_id = item.node.id.clone();
            let send_restore = self.send_command.clone();
            let node_purge = item.node.clone();
            let size_text = if is_folder && item.total_size_bytes == 0 && item.descendant_count == 0
            {
                "—".to_owned()
            } else {
                format_bytes(item.total_size_bytes)
            };
            let deleted_text = item
                .node
                .deleted_at
                .map(|ts| format_unix_timestamp(ts, locale))
                .unwrap_or_else(|| "—".to_owned());

            list = list.child(
                h_flex()
                    .id(row_id)
                    .debug_selector(|| format!("trash-{}", item.node.id))
                    .w_full()
                    .px_4()
                    .py_2()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .hover(|s| s.bg(cx.theme().accent))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .items_center()
                            .child(Icon::new(Self::node_icon(&item.node)).small().text_color(
                                if is_folder {
                                    cx.theme().primary
                                } else {
                                    cx.theme().muted_foreground
                                },
                            ))
                            .child(
                                v_flex()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(if is_folder {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(cx.theme().foreground)
                                            .truncate()
                                            .child(item.node.name.clone()),
                                    )
                                    .when(is_folder && item.descendant_count > 0, |this| {
                                        this.child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(format!(
                                                    "{} {item_unit}",
                                                    item.descendant_count
                                                )),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .w(px(180.0))
                            .pr_2()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .truncate()
                            .child(item.original_path.clone()),
                    )
                    .child(
                        div()
                            .w(px(100.0))
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(cx.theme().muted_foreground)
                            .child(size_text),
                    )
                    .child(
                        div()
                            .w(px(140.0))
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(deleted_text),
                    )
                    .child(
                        h_flex()
                            .w(px(96.0))
                            .gap_1()
                            .child(
                                Button::new(restore_id)
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .icon(LucideIcon::Undo2)
                                    .tooltip(restore_tip)
                                    .on_click(move |_, _, _| {
                                        (send_restore)(EngineCommand::RestoreNode {
                                            node_id: restore_node_id.clone(),
                                        });
                                    }),
                            )
                            .child(
                                Button::new(purge_id)
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .icon(LucideIcon::Trash)
                                    .tooltip(purge_tip)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_purge_confirm_dialog(
                                            node_purge.clone(),
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    )
                    .context_menu(Self::trash_menu(cx.entity().downgrade(), item.node.clone())),
            );
        }

        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scrollbar()
            .child(list)
    }
}

impl Render for ExplorerPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_trash = self.filter == ExplorerFilter::Trash;
        let upload_files_label = tr(cx, TextKey::ActionUploadFiles);
        let upload_folder_label = tr(cx, TextKey::ActionUploadFolder);
        let new_folder_label = tr(cx, TextKey::ActionNewFolder);

        let body = if is_trash {
            if self.trashed_items.is_empty() {
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .p_8()
                    .gap_3()
                    .child(
                        div()
                            .p_4()
                            .rounded(cx.theme().radius_lg)
                            .bg(cx.theme().muted)
                            .child(
                                Icon::new(LucideIcon::Trash)
                                    .large()
                                    .text_color(cx.theme().muted_foreground),
                            ),
                    )
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child(tr(cx, TextKey::TrashEmptyTitle)),
                    )
                    .child(
                        div()
                            .max_w(px(460.0))
                            .text_sm()
                            .text_center()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr(cx, TextKey::TrashEmptyBody)),
                    )
                    .into_any_element()
            } else {
                self.render_trash_view(cx).into_any_element()
            }
        } else if self.nodes.is_empty() {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .p_8()
                .gap_3()
                .child(
                    div()
                        .p_4()
                        .rounded(cx.theme().radius_lg)
                        .bg(cx.theme().muted)
                        .child(
                            Icon::new(LucideIcon::ShieldCheck)
                                .large()
                                .text_color(cx.theme().primary),
                        ),
                )
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(cx.theme().foreground)
                        .child(tr(cx, TextKey::ExplorerEmptyVaultTitle)),
                )
                .child(
                    div()
                        .max_w(px(460.0))
                        .text_sm()
                        .text_center()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr(cx, TextKey::ExplorerEmptyVaultBody)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr(cx, TextKey::ExplorerDropZoneEmptyHint)),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("empty-upload-files")
                                .small()
                                .primary()
                                .disabled(!self.telegram_connected)
                                .when(self.telegram_connected, |b| b.cursor_pointer())
                                .icon(LucideIcon::Upload)
                                .label(upload_files_label)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.pick_upload_files(window, cx)
                                })),
                        )
                        .child(
                            Button::new("empty-new-folder")
                                .small()
                                .outline()
                                .cursor_pointer()
                                .icon(LucideIcon::FolderPlus)
                                .label(new_folder_label)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_new_folder_dialog(window, cx);
                                })),
                        ),
                )
                .into_any_element()
        } else {
            v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .children(self.render_list_header(cx))
                .child(if self.view_mode == ViewMode::Gallery {
                    self.render_gallery_view(cx).into_any_element()
                } else {
                    self.render_table_view(cx).into_any_element()
                })
                .into_any_element()
        };

        v_flex()
            .debug_selector(|| "explorer-panel".to_owned())
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .bg(cx.theme().background)
            // Fase capture berjalan lebih dulu: tujuan default adalah folder aktif,
            // lalu folder di bawah kursor (fase bubble) menimpanya.
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<ExternalPaths>, window, cx| {
                    let inside = event.bounds.contains(&event.event.position)
                        && !window.has_active_dialog(cx);
                    if inside || this.drop_target.is_some() {
                        this.drop_target = inside.then(|| this.current_drop_target(cx));
                        cx.notify();
                    }
                }),
            )
            .on_file_drop_exit(cx.listener(|this, _, _, cx| {
                this.drop_target = None;
                cx.notify();
            }))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.drop_files(paths, this.current_parent_id.clone(), cx);
            }))
            .child(
                h_flex()
                    .w_full()
                    .px_4()
                    .py_2p5()
                    .gap_3()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(if is_trash {
                        v_flex()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .child(
                                        Icon::new(LucideIcon::Trash)
                                            .small()
                                            .text_color(cx.theme().muted_foreground),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(cx.theme().foreground)
                                            .child(tr(cx, TextKey::NavTrash)),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(tr(cx, TextKey::TrashInfoBanner)),
                            )
                            .into_any_element()
                    } else {
                        self.render_breadcrumbs(cx).into_any_element()
                    })
                    .child(
                        h_flex()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .w(px(210.0))
                                    .min_w_0()
                                    .child(Input::new(&self.search_input)),
                            )
                            .when(is_trash, |this| {
                                let has_items = !self.trashed_items.is_empty();
                                this.child(
                                    Button::new("trash-empty-all")
                                        .small()
                                        .danger()
                                        .disabled(!has_items)
                                        .when(has_items, |b| b.cursor_pointer())
                                        .icon(LucideIcon::Trash)
                                        .label(tr(cx, TextKey::ActionEmptyTrash))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.open_empty_trash_dialog(window, cx);
                                        })),
                                )
                            })
                            .when(!is_trash, |this| {
                                this.child(
                                    h_flex()
                                        .gap_1()
                                        .child(
                                            Button::new("view-mode-table")
                                                .xsmall()
                                                .outline()
                                                .cursor_pointer()
                                                .selected(self.view_mode == ViewMode::Table)
                                                .icon(LucideIcon::List)
                                                .tooltip(tr(cx, TextKey::ExplorerViewTable))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.view_mode = ViewMode::Table;
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Button::new("view-mode-gallery")
                                                .xsmall()
                                                .outline()
                                                .cursor_pointer()
                                                .selected(self.view_mode == ViewMode::Gallery)
                                                .icon(LucideIcon::LayoutGrid)
                                                .tooltip(tr(cx, TextKey::ExplorerViewGallery))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.view_mode = ViewMode::Gallery;
                                                    cx.notify();
                                                })),
                                        ),
                                )
                                .child(
                                    Button::new("explorer-new-folder")
                                        .small()
                                        .outline()
                                        .cursor_pointer()
                                        .icon(LucideIcon::FolderPlus)
                                        .tooltip(new_folder_label)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.open_new_folder_dialog(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("explorer-upload-files")
                                        .small()
                                        .primary()
                                        .disabled(!self.telegram_connected)
                                        .when(self.telegram_connected, |b| b.cursor_pointer())
                                        .icon(LucideIcon::Upload)
                                        .label(upload_files_label)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.pick_upload_files(window, cx)
                                        })),
                                )
                                .child(
                                    Button::new("explorer-upload-folder")
                                        .small()
                                        .disabled(!self.telegram_connected)
                                        .when(self.telegram_connected, |b| b.cursor_pointer())
                                        .icon(LucideIcon::FolderUp)
                                        .label(upload_folder_label)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.pick_upload_folder(window, cx)
                                        })),
                                )
                            }),
                    ),
            )
            .when(self.self_drive_warning, |this| {
                this.child(
                    div().px_4().pt_2().child(
                        Alert::warning(
                            "drop-self-drive-warning",
                            tr(cx, TextKey::ExplorerDropZoneSelfDriveBlocked),
                        )
                        .on_close(cx.listener(|this, _, _, cx| {
                            this.self_drive_warning = false;
                            cx.notify();
                        })),
                    ),
                )
            })
            .children(self.render_move_notice(cx))
            .child(body)
            .children(self.render_drop_overlay(cx))
    }
}

fn new_drag_preview(
    dragged: &DraggedNodes,
    cursor: Point<Pixels>,
    _: &mut Window,
    cx: &mut gpui_kit::App,
) -> Entity<DragPreview> {
    let nodes = dragged.0.clone();
    cx.new(|_| DragPreview { nodes, cursor })
}

fn detail_row(label: &str, value: String, cx: &gpui_kit::App) -> impl IntoElement {
    h_flex()
        .w_full()
        .gap_3()
        .justify_between()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(cx.theme().muted_foreground)
                .child(label.to_owned()),
        )
        .child(
            div()
                .max_w(px(320.0))
                .text_xs()
                .font_family(cx.theme().mono_font_family.clone())
                .text_color(cx.theme().foreground)
                .truncate()
                .child(value),
        )
}

struct FilteredDropPaths {
    valid_paths: Vec<PathBuf>,
    rejected_self_drive_count: usize,
}

/// Memisahkan path yang boleh diunggah dari path di drive virtual NusaDisk
/// sendiri, yang akan membuat aplikasi membaca vault sambil mengunggahnya.
fn filter_dropped_paths(paths: &[PathBuf], mounted_drive: Option<char>) -> FilteredDropPaths {
    // `Prefix` menyamakan `Z:\`, `z:/`, dan bentuk panjang `\\?\Z:\`.
    let on_own_drive = |path: &Path| match (path.components().next(), mounted_drive) {
        (Some(Component::Prefix(prefix)), Some(drive)) => matches!(
            prefix.kind(),
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)
                if char::from(letter).eq_ignore_ascii_case(&drive)
        ),
        _ => false,
    };
    let (own, other): (Vec<PathBuf>, Vec<PathBuf>) =
        paths.iter().cloned().partition(|p| on_own_drive(p));
    FilteredDropPaths {
        valid_paths: other.into_iter().filter(|p| p.exists()).collect(),
        rejected_self_drive_count: own.len(),
    }
}

/// Item dari `anchor` sampai `clicked` menurut urutan tampilan, ke arah mana pun.
/// Tanpa jangkar yang masih tampil, hanya `clicked`.
fn nodes_between<'a>(
    nodes: &'a [NodeRecord],
    anchor: Option<&str>,
    clicked: &str,
) -> &'a [NodeRecord] {
    let position = |id: &str| nodes.iter().position(|n| n.id == id);
    let Some(clicked) = position(clicked) else {
        return &[];
    };
    let anchor = anchor.and_then(position).unwrap_or(clicked);
    &nodes[anchor.min(clicked)..=anchor.max(clicked)]
}

/// Menghitung `(folder, file, total byte file)` dari node yang sedang tampil.
fn summarize_visible_nodes(nodes: &[NodeRecord]) -> (usize, usize, u64) {
    nodes
        .iter()
        .fold((0, 0, 0), |(folders, files, bytes), node| match node.kind {
            NodeKind::Folder => (folders + 1, files, bytes),
            NodeKind::File => (folders, files + 1, bytes + node.size_bytes),
        })
}

fn blake3_hex(bytes: &[u8; 32]) -> String {
    let mut s = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

#[cfg(test)]
#[path = "tests/lib.rs"]
mod tests;
