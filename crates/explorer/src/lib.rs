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
mod tests {
    use super::*;

    #[test]
    fn formats_blake3_digest_as_lowercase_64_hex() {
        let mut bytes = [0u8; 32];
        bytes[0] = 0xab;
        bytes[31] = 0x0f;
        let hex = blake3_hex(&bytes);
        assert_eq!(hex.len(), 64);
        assert!(hex.starts_with("ab"));
        assert!(hex.ends_with("0f"));
    }

    #[test]
    fn summarizes_visible_folders_files_and_bytes() {
        let node = |kind, size_bytes| NodeRecord {
            id: String::new(),
            parent_id: None,
            name: String::new(),
            kind,
            size_bytes,
            mime_type: None,
            blake3_hash: None,
            created_at: 0,
            modified_at: 0,
            deleted_at: None,
        };
        assert_eq!(summarize_visible_nodes(&[]), (0, 0, 0));
        let nodes = [
            node(NodeKind::Folder, 0),
            node(NodeKind::File, 100),
            node(NodeKind::File, 25),
        ];
        assert_eq!(summarize_visible_nodes(&nodes), (1, 2, 125));
    }

    #[test]
    fn dropped_paths_from_own_drive_or_missing_are_filtered() {
        let dir = std::env::temp_dir();
        let file = dir.join(format!("nusadisk-drop-filter-{}.txt", std::process::id()));
        std::fs::write(&file, b"x").unwrap();

        // Campuran file + folder dari drive lain lolos; path yang tidak ada dibuang.
        let missing = dir.join("nusadisk-tidak-ada-sama-sekali");
        let mixed = filter_dropped_paths(&[file.clone(), dir.clone(), missing], Some('?'));
        assert_eq!(mixed.valid_paths, vec![file.clone(), dir.clone()]);
        assert_eq!(mixed.rejected_self_drive_count, 0);

        let own: Vec<PathBuf> = [r"Z:\a.txt", "z:/a.txt", r"\\?\Z:\a.txt", r"Z:\"]
            .iter()
            .map(PathBuf::from)
            .collect();
        for drive in ['Z', 'z'] {
            let filtered = filter_dropped_paths(&own, Some(drive));
            assert_eq!(filtered.valid_paths, Vec::<PathBuf>::new());
            assert_eq!(filtered.rejected_self_drive_count, own.len());
        }

        assert_eq!(filter_dropped_paths(&[], None).valid_paths.len(), 0);
        std::fs::remove_file(file).unwrap();
    }

    fn test_node(id: &str, kind: NodeKind) -> NodeRecord {
        NodeRecord {
            id: id.to_owned(),
            parent_id: None,
            name: id.to_owned(),
            kind,
            size_bytes: 1,
            mime_type: None,
            blake3_hash: None,
            created_at: 0,
            modified_at: 0,
            deleted_at: None,
        }
    }

    /// Item di dalam folder aktif milik `test_panel`.
    fn child_node(id: &str, kind: NodeKind) -> NodeRecord {
        NodeRecord {
            parent_id: Some("aktif".to_owned()),
            ..test_node(id, kind)
        }
    }

    type SentCommands = Rc<std::cell::RefCell<Vec<EngineCommand>>>;

    /// Panel online dalam window headless: folder aktif berisi `sub` dan `berkas`.
    fn test_panel(
        cx: &mut gpui_kit::TestAppContext,
    ) -> (
        Entity<ExplorerPanel>,
        SentCommands,
        &mut gpui_kit::VisualTestContext,
    ) {
        let sent = SentCommands::default();
        let sink = sent.clone();
        let send: CommandSink = Rc::new(move |cmd| sink.borrow_mut().push(cmd));
        cx.update(gpui_kit::init);
        let mut panel = None;
        let (_root, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| ExplorerPanel::new(send, window, cx));
            panel = Some(view.clone());
            gpui_kit::component::Root::new(view, window, cx)
        });
        let panel = panel.unwrap();
        panel.update(cx, |p, cx| {
            p.set_telegram_connected(true, cx);
            p.on_explorer_snapshot(
                Some("aktif".to_owned()),
                vec![test_node("aktif", NodeKind::Folder)],
                vec![
                    child_node("sub", NodeKind::Folder),
                    child_node("berkas", NodeKind::File),
                ],
                Vec::new(),
                cx,
            );
        });
        cx.run_until_parked();
        sent.borrow_mut().clear();
        (panel, sent, cx)
    }

    /// Menarik `from` ke `to`, lalu mengembalikan setiap `MoveNodes` yang terkirim.
    fn drag(
        cx: &mut gpui_kit::VisualTestContext,
        sent: &SentCommands,
        from: &'static str,
        to: &'static str,
    ) -> Vec<(String, Option<String>)> {
        use gpui_kit::point;

        let start = cx.debug_bounds(from).expect(from).center();
        let end = cx.debug_bounds(to).expect(to).center();
        let (left, none) = (MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(start, None, none);
        cx.simulate_mouse_down(start, left, none);
        cx.simulate_mouse_move(start + point(px(8.0), px(0.0)), left, none);
        cx.simulate_mouse_move(end, left, none);
        cx.simulate_mouse_up(end, left, none);
        // Drag bukan klik: tidak membuka folder maupun dialog detail.
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
        sent.borrow_mut().drain(..).map(expect_move).collect()
    }

    fn expect_move(cmd: EngineCommand) -> (String, Option<String>) {
        match cmd {
            EngineCommand::MoveNodes {
                node_ids,
                target_parent_id,
            } => (node_ids.join(","), target_parent_id),
            other => panic!("perintah tak terduga: {other:?}"),
        }
    }

    #[gpui_kit::test]
    fn dragging_an_item_moves_it_once_into_the_folder_under_the_cursor(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let (panel, sent, cx) = test_panel(cx);
        let drag = |cx: &mut gpui_kit::VisualTestContext, from, to| drag(cx, &sent, from, to);
        let moved = |id: &str, to: Option<&str>| vec![(id.to_owned(), to.map(str::to_owned))];

        for mode in [ViewMode::Table, ViewMode::Gallery] {
            panel.update(cx, |p, cx| {
                p.view_mode = mode;
                cx.notify();
            });
            cx.run_until_parked();
            assert_eq!(
                drag(cx, "drag-berkas", "drop-sub"),
                moved("berkas", Some("sub"))
            );
            assert_eq!(drag(cx, "drag-sub", "drop-root"), moved("sub", None));
            // Folder asal, diri sendiri, file, dan area kosong bukan tujuan.
            assert_eq!(drag(cx, "drag-berkas", "drop-aktif"), vec![]);
            assert_eq!(drag(cx, "drag-sub", "drag-sub"), vec![]);
            assert_eq!(drag(cx, "drag-sub", "drag-berkas"), vec![]);
            assert_eq!(drag(cx, "drag-berkas", "explorer-panel"), vec![]);
        }

        // Klik biasa tetap berfungsi.
        let berkas = cx.debug_bounds("drag-berkas").unwrap().center();
        cx.simulate_click(berkas, Default::default());
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
    }

    #[test]
    fn range_selection_follows_the_visible_order_in_both_directions() {
        let nodes = ["a", "b", "c", "d"].map(|id| test_node(id, NodeKind::File));
        let range = |anchor, clicked| {
            nodes_between(&nodes, anchor, clicked)
                .iter()
                .map(|n| n.id.as_str())
                .collect::<String>()
        };
        assert_eq!(range(Some("b"), "d"), "bcd");
        assert_eq!(range(Some("c"), "a"), "abc");
        assert_eq!(range(Some("b"), "b"), "b");
        // Tanpa jangkar, atau jangkarnya sudah tidak tampil.
        assert_eq!(range(None, "c"), "c");
        assert_eq!(range(Some("hilang"), "c"), "c");
        assert_eq!(range(Some("a"), "hilang"), "");
    }

    #[gpui_kit::test]
    fn search_placeholder_follows_the_locale_and_keeps_typed_text(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use nusadisk_shared::{Locale, set_locale, t};

        let (panel, _sent, cx) = test_panel(cx);
        let search = panel.read_with(cx, |p, _| p.search_input.clone());
        cx.update(|window, cx| {
            search.update(cx, |input, cx| input.set_value("laporan", window, cx));
        });

        for locale in [Locale::En, Locale::Id] {
            cx.update(|_, cx| set_locale(locale, cx));
            search.read_with(cx, |input, _| {
                let expected = t(locale, TextKey::ExplorerSearchPlaceholder);
                assert_eq!(input.presentation().placeholder().as_ref(), expected);
                assert_eq!(input.value().as_ref(), "laporan");
            });
        }
    }

    fn focus_search(panel: &Entity<ExplorerPanel>, window: &mut Window, cx: &mut gpui_kit::App) {
        let search = panel.read(cx).search_input.clone();
        search.update(cx, |input, cx| input.focus(window, cx));
    }

    #[gpui_kit::test]
    fn several_items_can_be_selected_and_moved_together(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{Modifiers, VisualTestContext};

        let (panel, sent, cx) = test_panel(cx);
        let show = |cx: &mut VisualTestContext, ids: &[&str]| {
            let nodes = ids
                .iter()
                .map(|&id| match id {
                    "sub" => child_node(id, NodeKind::Folder),
                    _ => child_node(id, NodeKind::File),
                })
                .collect();
            panel.update(cx, |p, cx| {
                let crumbs = vec![test_node("aktif", NodeKind::Folder)];
                p.on_explorer_snapshot(Some("aktif".to_owned()), crumbs, nodes, Vec::new(), cx);
            });
            cx.run_until_parked();
        };
        let click = |cx: &mut VisualTestContext, selector: &'static str, modifiers| {
            let position = cx.debug_bounds(selector).expect(selector).center();
            cx.simulate_mouse_move(position, None, modifiers);
            cx.simulate_click(position, modifiers);
            cx.run_until_parked();
            assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
        };
        let hover = |cx: &mut VisualTestContext, selector: &'static str| {
            let position = cx.debug_bounds(selector).expect(selector).center();
            cx.simulate_mouse_move(position, None, Modifiers::default());
            cx.run_until_parked();
        };
        let selected = |cx: &mut VisualTestContext| {
            panel.read_with(cx, |p, _| {
                let ids = p.selected_nodes().into_iter().map(|n| n.id);
                ids.collect::<Vec<_>>().join(",")
            })
        };
        let none = Modifiers::default();
        let ctrl = cx.update(|_, cx| Modifiers::secondary_key(cx));
        let shift = Modifiers::shift();
        let to = |id: &str| Some(id.to_owned());

        for mode in [ViewMode::Table, ViewMode::Gallery] {
            panel.update(cx, |p, _| p.view_mode = mode);
            show(cx, &["sub", "f1", "f2", "f3"]);

            // Ctrl+Klik, Shift+Klik, dan gabungannya.
            click(cx, "drag-f1", ctrl);
            assert_eq!(selected(cx), "f1");
            click(cx, "drag-f3", shift);
            assert_eq!(selected(cx), "f1,f2,f3");
            click(cx, "drag-f2", ctrl);
            assert_eq!(selected(cx), "f1,f3");
            click(cx, "drag-sub", shift);
            assert_eq!(selected(cx), "sub,f1,f2");
            click(cx, "drag-f3", ctrl | shift);
            assert_eq!(selected(cx), "sub,f1,f2,f3");

            // Keyboard dan kotak centang.
            cx.simulate_keystrokes("escape");
            assert_eq!(selected(cx), "");
            cx.simulate_keystrokes("ctrl-a");
            assert_eq!(selected(cx), "sub,f1,f2,f3");
            click(cx, "pick-all", none);
            assert_eq!(selected(cx), "");
            // Di Galeri, kotak centang baru muncul saat kursor di atas kartu.
            hover(cx, "drop-root");
            let hidden = cx.debug_bounds("pick-f1").is_none();
            assert_eq!(hidden, mode == ViewMode::Gallery);
            hover(cx, "drag-f1");
            // Mencentang memindahkan fokus dari kolom pencarian, jadi Ctrl+A
            // memilih item, bukan teks pencarian.
            cx.update(|window, cx| focus_search(&panel, window, cx));
            click(cx, "pick-f1", none);
            cx.simulate_keystrokes("ctrl-a");
            assert_eq!(selected(cx), "sub,f1,f2,f3");
            cx.simulate_keystrokes("escape");
            hover(cx, "drag-f1");
            click(cx, "pick-f1", none);
            click(cx, "pick-f3", none);
            assert_eq!(selected(cx), "f1,f3");
            click(cx, "pick-all", none);
            assert_eq!(selected(cx), "sub,f1,f2,f3");
            click(cx, "pick-f2", none);
            click(cx, "pick-sub", none);
            assert_eq!(selected(cx), "f1,f3");
            assert!(sent.borrow().is_empty());

            // Item terpilih membawa seluruh pilihan; item lain hanya dirinya.
            assert_eq!(
                drag(cx, &sent, "drag-f3", "drop-sub"),
                [("f1,f3".to_owned(), to("sub"))]
            );
            assert_eq!(
                drag(cx, &sent, "drag-f2", "drop-root"),
                [("f2".to_owned(), None)]
            );
            // Folder yang ikut terpilih bukan tujuan yang sah.
            click(cx, "pick-sub", none);
            assert_eq!(drag(cx, &sent, "drag-f1", "drop-sub"), []);

            // Pilihan bertahan saat gagal, dan dibersihkan setelah berhasil.
            panel.update(cx, |p, cx| p.on_move_failed(true, String::new(), cx));
            assert_eq!(selected(cx), "sub,f1,f3");
            panel.update(cx, |p, cx| p.on_nodes_moved(Vec::new(), cx));
            assert_eq!(selected(cx), "");
        }

        // Item yang hilang dari tampilan tidak ikut dipindahkan diam-diam.
        cx.simulate_keystrokes("ctrl-a");
        show(cx, &["sub", "f2"]);
        show(cx, &["sub", "f1", "f2"]);
        assert_eq!(selected(cx), "sub,f2");

        // Tombol di bar memindahkan seluruh pilihan lewat dialog yang sama.
        let bulk = cx.debug_bounds("bulk-move").unwrap().center();
        cx.simulate_click(bulk, none);
        cx.run_until_parked();
        assert!(matches!(
            sent.borrow_mut().drain(..).collect::<Vec<_>>()[..],
            [EngineCommand::ListAllFolders]
        ));
        panel.update(cx, |p, cx| p.on_all_folders_listed(Vec::new(), cx));
        for selector in ["move-target-root", "move-confirm"] {
            cx.executor()
                .advance_clock(std::time::Duration::from_secs(1));
            cx.run_until_parked();
            let position = cx.debug_bounds(selector).expect(selector).center();
            cx.simulate_click(position, none);
        }
        let moves: Vec<_> = sent.borrow_mut().drain(..).map(expect_move).collect();
        assert_eq!(moves, [("sub,f2".to_owned(), None)]);

        // Pindah folder, ganti kategori, dan pencarian membersihkan pilihan.
        let resets: [fn(&mut ExplorerPanel, &mut Context<ExplorerPanel>); 2] = [
            |p, cx| p.navigate_to(None, cx),
            |p, cx| p.set_filter(ExplorerFilter::Videos, cx),
        ];
        for reset in resets {
            panel.update(cx, |p, cx| p.select_all(cx));
            assert_eq!(selected(cx), "sub,f1,f2");
            panel.update(cx, reset);
            assert_eq!(selected(cx), "");
        }
        panel.update(cx, |p, cx| p.select_all(cx));
        cx.update(|window, cx| focus_search(&panel, window, cx));
        assert_eq!(selected(cx), "sub,f1,f2");
        cx.simulate_input("x");
        cx.run_until_parked();
        assert_eq!(selected(cx), "");
    }

    /// Menunggu animasi dialog, unduhan, dan dekode selesai.
    fn settle(cx: &mut gpui_kit::VisualTestContext) {
        for _ in 0..2 {
            cx.executor()
                .advance_clock(std::time::Duration::from_secs(1));
            // Dialog yang menutup baru dilepas saat frame berikutnya digambar.
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }
    }

    fn click(cx: &mut gpui_kit::VisualTestContext, selector: &'static str) {
        let position = cx.debug_bounds(selector).expect(selector).center();
        cx.simulate_click(position, Default::default());
        settle(cx);
    }

    fn has_dialog(cx: &mut gpui_kit::VisualTestContext) -> bool {
        cx.update(|window, cx| window.has_active_dialog(cx))
    }

    /// Mengisi panel dengan file `(nama, ukuran)` dan pembaca file tiruan yang
    /// mencatat setiap permintaan; file yang tidak ada di `contents` gagal dibaca.
    fn show_files(
        panel: &Entity<ExplorerPanel>,
        cx: &mut gpui_kit::VisualTestContext,
        files: &[(&str, u64)],
        contents: HashMap<&'static str, Vec<u8>>,
    ) -> Rc<std::cell::RefCell<Vec<String>>> {
        let reads = Rc::new(std::cell::RefCell::new(Vec::new()));
        let log = reads.clone();
        let mime = |name: &str| match name.rsplit_once('.')?.1 {
            "mp4" | "mkv" => Some("video/mp4".to_owned()),
            "mp3" => Some("audio/mpeg".to_owned()),
            _ => None,
        };
        let nodes = files.iter().map(|&(name, size_bytes)| NodeRecord {
            size_bytes,
            mime_type: mime(name),
            ..child_node(name, NodeKind::File)
        });
        let nodes = nodes.collect();
        panel.update(cx, |p, cx| {
            p.set_read_file_handler(Rc::new(move |id, limit| {
                let result = match contents.get(id.as_str()) {
                    Some(bytes) if bytes.len() as u64 <= limit => Ok(bytes.clone().into()),
                    _ => Err("koneksi putus".to_owned()),
                };
                log.borrow_mut().push(id);
                Box::pin(async move { result })
            }));
            let crumbs = vec![test_node("aktif", NodeKind::Folder)];
            p.on_explorer_snapshot(Some("aktif".to_owned()), crumbs, nodes, Vec::new(), cx);
        });
        cx.run_until_parked();
        reads
    }

    #[gpui_kit::test]
    fn clicking_an_image_opens_the_viewer_and_arrows_walk_the_images(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let (panel, _sent, cx) = test_panel(cx);
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(30, 20)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png = png.into_inner();
        let reads = show_files(
            &panel,
            cx,
            &[("a.png", 9), ("b.txt", 9), ("c.png", 9), ("d.png", 9)],
            HashMap::from([
                ("a.png", png.clone()),
                ("b.txt", b"halo".to_vec()),
                ("c.png", png),
            ]),
        );
        let viewer = |cx: &mut gpui_kit::VisualTestContext| {
            panel.read_with(cx, |p, _| p.viewer.as_ref().and_then(|v| v.upgrade()))
        };
        let info = |cx: &mut gpui_kit::VisualTestContext| {
            let viewer = viewer(cx).unwrap();
            viewer.read_with(cx, |v, _| format!("{}: {}", v.node.name, v.info_text()))
        };

        for mode in [ViewMode::Table, ViewMode::Gallery] {
            panel.update(cx, |p, cx| {
                p.view_mode = mode;
                cx.notify();
            });
            cx.run_until_parked();

            click(cx, "drag-a.png");
            assert_eq!(info(cx), "a.png: 30 × 20 · 9 B");
            cx.simulate_keystrokes("left");
            settle(cx);
            assert_eq!(info(cx), "a.png: 30 × 20 · 9 B");
            // Teks di antaranya dilewati; perbesaran kembali ke semula.
            click(cx, "viewer-zoom-actual");
            click(cx, "viewer-zoom-in");
            assert_eq!(info(cx), "a.png: 30 × 20 · 9 B · 125%");
            cx.simulate_keystrokes("right");
            settle(cx);
            assert_eq!(info(cx), "c.png: 30 × 20 · 9 B");
            click(cx, "viewer-zoom-in");
            click(cx, "viewer-rotate");
            assert_eq!(info(cx), "c.png: 20 × 30 · 9 B");
            // Yang gagal dibaca tetap bisa ditinggalkan.
            click(cx, "viewer-next");
            assert_eq!(info(cx), "d.png: 9 B");
            click(cx, "viewer-prev");
            assert_eq!(info(cx), "c.png: 30 × 20 · 9 B");
            assert_eq!(
                reads.borrow_mut().drain(..).collect::<Vec<_>>(),
                ["a.png", "c.png", "d.png", "c.png"]
            );

            // Detail bertumpuk di atas penampil; Esc menutup satu per satu.
            click(cx, "viewer-details");
            cx.simulate_keystrokes("escape");
            settle(cx);
            assert!(has_dialog(cx) && viewer(cx).is_some());
            cx.simulate_keystrokes("escape");
            settle(cx);
            assert!(!has_dialog(cx));
            assert!(viewer(cx).is_none(), "isi file masih tertahan di RAM");
        }
    }

    #[gpui_kit::test]
    fn zooming_keeps_the_picture_centred_and_the_toolbar_still(cx: &mut gpui_kit::TestAppContext) {
        let (panel, _sent, cx) = test_panel(cx);
        let mut png = std::io::Cursor::new(Vec::new());
        image::GrayImage::new(3000, 4000)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let contents = HashMap::from([("a.png", png.into_inner())]);
        show_files(&panel, cx, &[("a.png", 9)], contents);
        click(cx, "drag-a.png");

        let bounds = |cx: &mut gpui_kit::VisualTestContext, id| cx.debug_bounds(id).unwrap();
        let (stage, button) = (bounds(cx, "viewer-stage"), bounds(cx, "viewer-zoom-in"));
        let mut previous = px(0.0);
        for step in 0..9 {
            let image = bounds(cx, "viewer-image");
            let drift = image.center() - stage.center();
            assert!(
                drift.x.abs() < px(1.5) && drift.y.abs() < px(1.5),
                "langkah {step}: bergeser {drift:?}"
            );
            assert!(image.size.height > previous, "langkah {step}");
            assert_eq!(bounds(cx, "viewer-zoom-in"), button, "langkah {step}");
            previous = image.size.height;
            click(cx, "viewer-zoom-in");
        }
    }

    #[gpui_kit::test]
    fn pdf_pages_turn_jump_zoom_and_rotate(cx: &mut gpui_kit::TestAppContext) {
        let (panel, _sent, cx) = test_panel(cx);
        // Tiap halaman dikenali dari bentuknya: tegak, mendatar, persegi.
        let pages = ["100 200", "200 100", "150 150"].map(|size| format!("/MediaBox [0 0 {size}]"));
        let pdf = pdf::tests::sample_pdf(&pages.each_ref().map(|page| (page.as_str(), "")));
        let contents = HashMap::from([("a.pdf", pdf), ("rusak.pdf", b"bukan pdf".to_vec())]);
        show_files(
            &panel,
            cx,
            &[
                ("a.pdf", 9),
                ("rusak.pdf", 9),
                ("besar.pdf", 100 * 1024 * 1024 + 1),
            ],
            contents,
        );
        click(cx, "drag-a.pdf");
        settle(cx);

        let size = |cx: &mut gpui_kit::VisualTestContext| {
            let size = cx.debug_bounds("viewer-image").expect("halaman").size;
            (f32::from(size.width), f32::from(size.height))
        };
        let ratio = |cx: &mut gpui_kit::VisualTestContext| {
            let (width, height) = size(cx);
            (width / height * 100.0).round() / 100.0
        };
        // Halaman memenuhi layar tanpa melebihinya.
        let stage = cx.debug_bounds("viewer-stage").unwrap().size;
        assert!((size(cx).1 - f32::from(stage.height)).abs() < 1.5);
        assert_eq!(ratio(cx), 0.5);

        for (key, expected) in [
            ("left", 0.5),
            ("right", 2.0),
            ("pagedown", 1.0),
            ("right", 1.0),
            ("pageup", 2.0),
        ] {
            cx.simulate_keystrokes(key);
            settle(cx);
            assert_eq!(ratio(cx), expected, "{key}");
        }
        click(cx, "viewer-next");
        assert_eq!(ratio(cx), 1.0);
        click(cx, "viewer-prev");

        // Lompat halaman; angka berlebih ke halaman terakhir, bukan angka diabaikan.
        for (typed, expected) in [("1", 0.5), ("99", 1.0), ("x", 1.0), ("0", 0.5), ("2", 2.0)] {
            click(cx, "viewer-page");
            cx.simulate_keystrokes("ctrl-a");
            cx.simulate_input(typed);
            cx.simulate_keystrokes("enter");
            settle(cx);
            assert_eq!(ratio(cx), expected, "{typed}");
        }
        // Setelah Enter panah kembali membalik halaman.
        cx.simulate_keystrokes("left");
        settle(cx);
        assert_eq!(ratio(cx), 0.5);

        // 100% berarti 96 piksel per inci, dan putaran menukar sisinya.
        let close = |(w, h): (f32, f32), expected: (f32, f32)| {
            (w - expected.0).abs() < 1.0 && (h - expected.1).abs() < 1.0
        };
        click(cx, "viewer-zoom-actual");
        assert!(close(size(cx), (133.3, 266.7)), "{:?}", size(cx));
        click(cx, "viewer-zoom-in");
        assert!(close(size(cx), (166.7, 333.3)), "{:?}", size(cx));
        click(cx, "viewer-rotate");
        assert_eq!(ratio(cx), 2.0);
        cx.simulate_keystrokes("escape");
        settle(cx);
        assert!(!has_dialog(cx));
        assert!(panel.read_with(cx, |p, _| p.viewer.as_ref().unwrap().upgrade().is_none()));

        for name in ["drag-rusak.pdf", "drag-besar.pdf"] {
            click(cx, name);
            assert!(cx.debug_bounds("file-viewer").is_some(), "{name}");
            assert!(cx.debug_bounds("viewer-stage").is_none(), "{name}");
            cx.simulate_keystrokes("escape");
            settle(cx);
        }
    }

    #[gpui_kit::test]
    fn text_is_copied_in_full_and_other_files_are_never_downloaded(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let (panel, _sent, cx) = test_panel(cx);
        const MIB: u64 = 1024 * 1024;
        let text = "baris satu\nbaris dua — é\n";
        let reads = show_files(
            &panel,
            cx,
            &[
                ("a.md", 9),
                ("besar.log", 4 * MIB + 1),
                ("besar.png", 50 * MIB + 1),
                ("film.mp4", 9),
                ("arsip.zip", 9),
            ],
            HashMap::from([("a.md", text.as_bytes().to_vec())]),
        );

        click(cx, "drag-a.md");
        click(cx, "viewer-copy");
        let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()));
        assert_eq!(copied.as_deref(), Some(text));
        // Mengetik tidak mengubah isi, dan Esc tetap menutup.
        cx.simulate_input("x");
        click(cx, "viewer-copy");
        let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()));
        assert_eq!(copied.as_deref(), Some(text));
        cx.simulate_keystrokes("escape");
        settle(cx);
        assert!(!has_dialog(cx));
        assert_eq!(reads.borrow_mut().drain(..).collect::<Vec<_>>(), ["a.md"]);

        for name in [
            "drag-besar.log",
            "drag-besar.png",
            "drag-film.mp4",
            "drag-arsip.zip",
        ] {
            click(cx, name);
            assert!(cx.debug_bounds("file-viewer").is_some(), "{name}");
            cx.simulate_keystrokes("escape");
            settle(cx);
            assert!(!has_dialog(cx), "{name}");
        }
        assert!(reads.borrow().is_empty());

        // Mengunci vault menutup penampil dan membuang isinya.
        click(cx, "drag-a.md");
        cx.update(|window, cx| panel.update(cx, |p, cx| p.on_vault_locked(window, cx)));
        settle(cx);
        assert!(!has_dialog(cx));
        assert!(panel.read_with(cx, |p, _| p.viewer.is_none()));
    }

    #[gpui_kit::test]
    fn media_is_opened_once_and_released_when_the_viewer_closes(cx: &mut gpui_kit::TestAppContext) {
        let (panel, _sent, cx) = test_panel(cx);
        show_files(
            &panel,
            cx,
            &[("film.mp4", 9), ("lagu.mp3", 9), ("rusak.mkv", 9)],
            HashMap::new(),
        );
        let opened = Rc::new(std::cell::RefCell::new(Vec::new()));
        let held = Rc::new(());
        let (log, guard) = (opened.clone(), held.clone());
        panel.update(cx, |p, _| {
            p.set_open_media_handler(Rc::new(move |id| {
                let guard = guard.clone();
                let result = match id.as_str() {
                    "rusak.mkv" => Err("koneksi putus".to_owned()),
                    // Port 9 tidak menjawab; yang diuji hanya kepemilikannya.
                    _ => Ok(MediaSource {
                        url: "http://127.0.0.1:9/".to_owned(),
                        take_error: Box::new(move || {
                            let _ = &guard;
                            None
                        }),
                    }),
                };
                log.borrow_mut().push(id);
                Box::pin(async move { result })
            }));
        });

        for (name, lock) in [("drag-film.mp4", false), ("drag-lagu.mp3", true)] {
            click(cx, name);
            assert!(cx.debug_bounds("player-stage").is_some(), "{name}");
            assert!(cx.debug_bounds("player-toggle").is_some(), "{name}");
            // Tombol tetap aman ditekan dalam keadaan apa pun.
            cx.simulate_keystrokes("space right left");
            click(cx, "player-mute");
            if lock {
                cx.update(|window, cx| panel.update(cx, |p, cx| p.on_vault_locked(window, cx)));
                assert_eq!(Rc::strong_count(&held), 2, "langsung ditutup saat dikunci");
            } else {
                cx.simulate_keystrokes("escape");
            }
            settle(cx);
            assert!(!has_dialog(cx), "{name}");
            assert_eq!(Rc::strong_count(&held), 2, "{name} masih terbuka");
        }

        click(cx, "drag-rusak.mkv");
        assert!(cx.debug_bounds("player-error").is_some());
        assert_eq!(*opened.borrow(), ["film.mp4", "lagu.mp3", "rusak.mkv"]);
    }

    #[gpui_kit::test]
    fn video_fills_the_screen_until_escape_or_lock(cx: &mut gpui_kit::TestAppContext) {
        fn is_fullscreen(cx: &mut gpui_kit::VisualTestContext) -> bool {
            settle(cx);
            cx.update(|window, _| window.is_fullscreen())
        }
        let (panel, _sent, cx) = test_panel(cx);
        show_files(
            &panel,
            cx,
            &[("film.mp4", 9), ("lagu.mp3", 9)],
            HashMap::new(),
        );
        panel.update(cx, |p, _| {
            p.set_open_media_handler(Rc::new(|_| Box::pin(async { Err("putus".to_owned()) })));
        });

        click(cx, "drag-film.mp4");
        click(cx, "player-fullscreen");
        assert!(is_fullscreen(cx));
        let screen = cx.update(|window, _| window.viewport_size());
        let stage = cx.debug_bounds("player-stage").unwrap();
        assert_eq!((stage.origin, stage.size), (Default::default(), screen));
        // Tepi layar berada di luar dialog; mengekliknya tidak boleh menutupnya.
        cx.simulate_click(gpui_kit::point(px(3.0), px(3.0)), Default::default());
        assert!(is_fullscreen(cx));
        assert!(has_dialog(cx));

        // Esc pertama hanya keluar dari layar penuh.
        cx.simulate_keystrokes("escape");
        assert!(!is_fullscreen(cx));
        assert!(has_dialog(cx));
        assert!(cx.debug_bounds("player-stage").unwrap().size != screen);
        cx.simulate_keystrokes("f");
        assert!(is_fullscreen(cx));
        cx.simulate_keystrokes("f11");
        assert!(!is_fullscreen(cx));

        cx.simulate_keystrokes("f");
        assert!(is_fullscreen(cx));
        cx.update(|window, cx| panel.update(cx, |p, cx| p.on_vault_locked(window, cx)));
        assert!(!is_fullscreen(cx));
        assert!(!has_dialog(cx));

        // Audio tidak punya apa pun untuk ditampilkan selayar penuh.
        click(cx, "drag-lagu.mp3");
        assert!(cx.debug_bounds("player-fullscreen").is_none());
        cx.simulate_keystrokes("f");
        assert!(!is_fullscreen(cx));
        cx.simulate_keystrokes("escape");
        settle(cx);
        assert!(!has_dialog(cx));
    }

    /// Klik kanan pada `selector`, lalu pilih item ke-`nth` lewat keyboard.
    fn choose_menu(cx: &mut gpui_kit::VisualTestContext, selector: &'static str, nth: usize) {
        let position = cx.debug_bounds(selector).expect(selector).center();
        let none = Modifiers::default();
        cx.simulate_mouse_move(position, None, none);
        cx.simulate_mouse_down(position, MouseButton::Right, none);
        cx.simulate_mouse_up(position, MouseButton::Right, none);
        settle(cx);
        for _ in 0..nth {
            cx.simulate_keystrokes("down");
        }
        cx.simulate_keystrokes("enter");
        settle(cx);
    }

    #[gpui_kit::test]
    fn right_click_menu_acts_on_the_clicked_item(cx: &mut gpui_kit::TestAppContext) {
        let (panel, sent, cx) = test_panel(cx);
        let opened = Rc::new(std::cell::RefCell::new(Vec::new()));
        let log = opened.clone();
        panel.update(cx, |p, _| {
            p.set_open_in_drive_handler(Rc::new(move |id| log.borrow_mut().push(id)));
        });
        let ctrl = cx.update(|_, cx| Modifiers::secondary_key(cx));
        let commands = |cx: &mut gpui_kit::VisualTestContext| {
            cx.run_until_parked();
            sent.borrow_mut().drain(..).collect::<Vec<_>>()
        };

        for mode in [ViewMode::Table, ViewMode::Gallery] {
            panel.update(cx, |p, cx| {
                p.view_mode = mode;
                p.set_mounted_drive(None, cx);
                p.on_explorer_snapshot(
                    Some("aktif".to_owned()),
                    vec![test_node("aktif", NodeKind::Folder)],
                    vec![
                        child_node("sub", NodeKind::Folder),
                        child_node("berkas", NodeKind::File),
                        child_node("lain", NodeKind::File),
                    ],
                    Vec::new(),
                    cx,
                );
            });
            cx.run_until_parked();

            // File: Pratinjau, Unduh, Pindahkan ke…, Ganti Nama, Detail, Hapus.
            choose_menu(cx, "drag-berkas", 1);
            assert!(cx.debug_bounds("file-viewer").is_some());
            cx.simulate_keystrokes("escape");
            settle(cx);
            choose_menu(cx, "drag-berkas", 3);
            assert!(matches!(commands(cx)[..], [EngineCommand::ListAllFolders]));
            cx.simulate_keystrokes("escape");
            settle(cx);
            assert!(!has_dialog(cx));

            // Item terpilih memindahkan seluruh pilihan; item lain hanya dirinya.
            for id in ["drag-berkas", "drag-lain"] {
                let position = cx.debug_bounds(id).unwrap().center();
                cx.simulate_click(position, ctrl);
            }
            for (clicked, expected) in [("drag-lain", "berkas,lain"), ("drag-sub", "sub")] {
                let nth = if clicked == "drag-sub" { 2 } else { 3 };
                choose_menu(cx, clicked, nth);
                panel.update(cx, |p, cx| p.on_all_folders_listed(Vec::new(), cx));
                settle(cx);
                click(cx, "move-target-root");
                click(cx, "move-confirm");
                let moves: Vec<_> = commands(cx)
                    .into_iter()
                    .filter(|c| matches!(c, EngineCommand::MoveNodes { .. }))
                    .map(expect_move)
                    .collect();
                assert_eq!(moves, [(expected.to_owned(), None)]);
            }

            // "Buka di Drive" hanya ada saat drive terpasang.
            assert!(opened.borrow().is_empty());
            panel.update(cx, |p, cx| p.set_mounted_drive(Some('Z'), cx));
            cx.run_until_parked();
            choose_menu(cx, "drag-berkas", 2);
            assert_eq!(
                opened.borrow_mut().drain(..).collect::<Vec<_>>(),
                ["berkas"]
            );

            // Folder: item pertama membukanya.
            choose_menu(cx, "drag-sub", 1);
            assert!(matches!(
                &commands(cx)[..],
                [EngineCommand::ListNodesFiltered { parent_id: Some(id), .. }] if id == "sub"
            ));
        }

        // Sampah: hanya Pulihkan dan Hapus Permanen, dan klik biasa diam saja.
        let trashed = TrashedNodeRecord {
            node: test_node("buang", NodeKind::File),
            original_path: String::new(),
            total_size_bytes: 1,
            descendant_count: 0,
        };
        panel.update(cx, |p, cx| {
            p.set_filter(ExplorerFilter::Trash, cx);
            p.on_explorer_snapshot(None, Vec::new(), Vec::new(), vec![trashed], cx);
        });
        commands(cx);
        click(cx, "trash-buang");
        assert!(!has_dialog(cx) && commands(cx).is_empty());
        choose_menu(cx, "trash-buang", 1);
        assert!(matches!(
            &commands(cx)[..],
            [EngineCommand::RestoreNode { node_id }] if node_id == "buang"
        ));
        choose_menu(cx, "trash-buang", 2);
        assert!(has_dialog(cx) && commands(cx).is_empty());
    }

    #[test]
    fn move_targets_are_nested_and_disable_origin_and_own_subtree() {
        let folder = |id: &str, parent: Option<&str>| NodeRecord {
            parent_id: parent.map(str::to_owned),
            ..test_node(id, NodeKind::Folder)
        };
        // Urutan masukan menurut nama, seperti `list_all_folders`.
        let folders = vec![
            folder("A", None),
            folder("A1", Some("A")),
            folder("A2", Some("A1")),
            folder("B", None),
            folder("Yatim", Some("tidak-ada")),
        ];
        let summary = |moving: &[NodeRecord]| {
            move_picker::build_move_targets(folders.clone(), moving, "Vault")
                .into_iter()
                .map(|t| (t.path, t.depth, t.enabled))
                .collect::<Vec<_>>()
        };
        let row = |path: &str, depth, enabled| (path.to_owned(), depth, enabled);
        assert_eq!(
            summary(&[folder("A1", Some("A"))]),
            [
                row("Vault", 0, true),
                row("Vault / A", 1, false),
                row("Vault / A / A1", 2, false),
                row("Vault / A / A1 / A2", 3, false),
                row("Vault / B", 1, true),
            ]
        );
        // Dua item dari folder berbeda: folder asal salah satunya tetap sah.
        let (x, y) = (folder("X", None), folder("Y", Some("B")));
        assert!(summary(&[x, y]).iter().all(|(_, _, enabled)| *enabled));
    }

    #[gpui_kit::test]
    fn move_dialog_sends_the_chosen_folder(cx: &mut gpui_kit::TestAppContext) {
        let (panel, sent, cx) = test_panel(cx);
        let taken = || sent.borrow_mut().drain(..).collect::<Vec<_>>();
        let click = |cx: &mut gpui_kit::VisualTestContext, selector: &'static str| {
            let position = cx.debug_bounds(selector).expect(selector).center();
            cx.simulate_click(position, Default::default());
            cx.run_until_parked();
        };
        let settle = |cx: &mut gpui_kit::VisualTestContext| {
            cx.executor()
                .advance_clock(std::time::Duration::from_secs(1));
            cx.run_until_parked();
        };

        click(cx, "move-berkas");
        assert!(matches!(taken()[..], [EngineCommand::ListAllFolders]));
        panel.update(cx, |p, cx| {
            let sub = NodeRecord {
                parent_id: Some("aktif".to_owned()),
                ..test_node("sub", NodeKind::Folder)
            };
            p.on_all_folders_listed(vec![test_node("aktif", NodeKind::Folder), sub], cx);
        });
        settle(cx);

        // Kolom pencarian langsung terfokus dan mencocokkan path, bukan hanya nama.
        assert!(cx.debug_bounds("move-target-root").is_some());
        cx.simulate_input("AKT");
        settle(cx);
        assert!(cx.debug_bounds("move-target-root").is_none());

        // Belum memilih, lalu memilih folder asal: tombol tidak melakukan apa pun.
        click(cx, "move-confirm");
        click(cx, "move-target-aktif");
        click(cx, "move-confirm");
        assert!(sent.borrow().is_empty());

        // Mengubah pencarian membatalkan pilihan.
        click(cx, "move-target-sub");
        click(cx, "move-search");
        cx.simulate_input("I");
        settle(cx);
        click(cx, "move-confirm");
        assert!(sent.borrow().is_empty());

        click(cx, "move-target-sub");
        click(cx, "move-confirm");
        settle(cx);
        match &sent.borrow()[..] {
            [
                EngineCommand::MoveNodes {
                    node_ids,
                    target_parent_id,
                },
            ] => {
                assert_eq!(node_ids, &["berkas"]);
                assert_eq!(target_parent_id.as_deref(), Some("sub"));
            }
            other => panic!("perintah tak terduga: {other:?}"),
        }
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
    }

    /// Mengirim event drop file sungguhan lewat window headless dan memastikan
    /// setiap drop menghasilkan tepat satu (atau nol) `EnqueueUploads`.
    #[gpui_kit::test]
    fn file_drop_enqueues_once_into_the_target_under_the_cursor(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::FileDropEvent;

        let (panel, sent, cx) = test_panel(cx);
        let file = std::env::temp_dir();
        let drop_on = |cx: &mut gpui_kit::VisualTestContext, selector: &'static str| {
            let position = cx.debug_bounds(selector).expect(selector).center();
            cx.simulate_event(FileDropEvent::Entered {
                position,
                paths: ExternalPaths([file.clone()].into_iter().collect()),
            });
            cx.simulate_event(FileDropEvent::Pending { position });
            let hovered = panel.read_with(cx, |p, _| {
                p.drop_target.as_ref().and_then(|t| t.parent_id.clone())
            });
            cx.simulate_event(FileDropEvent::Submit { position });
            assert!(panel.read_with(cx, |p, _| p.drop_target.is_none()));
            let mut sent = sent.borrow_mut();
            let uploads = sent.drain(..).filter_map(|cmd| match cmd {
                EngineCommand::EnqueueUploads { parent_id, .. } => Some(parent_id),
                _ => None,
            });
            (hovered, uploads.collect::<Vec<_>>())
        };
        let id = |s: &str| Some(s.to_owned());

        for mode in [ViewMode::Table, ViewMode::Gallery] {
            panel.update(cx, |p, cx| {
                p.view_mode = mode;
                cx.notify();
            });
            cx.run_until_parked();
            assert_eq!(drop_on(cx, "drop-sub"), (id("sub"), vec![id("sub")]));
            assert_eq!(
                drop_on(cx, "explorer-panel"),
                (id("aktif"), vec![id("aktif")])
            );
            assert_eq!(drop_on(cx, "drop-aktif"), (id("aktif"), vec![id("aktif")]));
            assert_eq!(drop_on(cx, "drop-root"), (None, vec![None]));
        }

        // Drag yang keluar jendela tidak meninggalkan overlay.
        let position = cx.debug_bounds("explorer-panel").unwrap().center();
        cx.simulate_event(FileDropEvent::Entered {
            position,
            paths: ExternalPaths::default(),
        });
        assert!(panel.read_with(cx, |p, _| p.drop_target.is_some()));
        cx.simulate_event(FileDropEvent::Exited);
        assert!(panel.read_with(cx, |p, _| p.drop_target.is_none()));

        // Drive virtual sendiri: ditolak dengan peringatan.
        let own_drive = std::env::temp_dir().to_string_lossy().chars().next();
        panel.update(cx, |p, cx| p.set_mounted_drive(own_drive, cx));
        assert_eq!(drop_on(cx, "drop-sub").1, Vec::new());
        assert!(panel.read_with(cx, |p, _| p.self_drive_warning));
        panel.update(cx, |p, cx| p.set_mounted_drive(None, cx));
        assert_eq!(drop_on(cx, "drop-sub").1, vec![id("sub")]);
        assert!(!panel.read_with(cx, |p, _| p.self_drive_warning));

        // Offline dan Sampah: tidak ada yang diantrekan.
        panel.update(cx, |p, cx| p.set_telegram_connected(false, cx));
        cx.run_until_parked();
        assert_eq!(drop_on(cx, "drop-sub").1, Vec::new());
        panel.update(cx, |p, cx| {
            p.set_telegram_connected(true, cx);
            p.set_filter(ExplorerFilter::Trash, cx);
        });
        cx.run_until_parked();
        assert_eq!(drop_on(cx, "explorer-panel").1, Vec::new());
    }

    #[test]
    fn explorer_filters_have_unique_element_ids() {
        let ids: std::collections::HashSet<&str> =
            ExplorerFilter::ALL.iter().map(|f| f.element_id()).collect();
        assert_eq!(ids.len(), ExplorerFilter::ALL.len());
    }
}
