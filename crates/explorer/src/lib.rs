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

mod dialogs;
mod drop_zone;
mod gallery;
mod sort;
mod table;
mod trash;
mod versions;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, WindowExt as _,
    h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, DragMoveEvent, Entity, ExternalPaths, FocusHandle, FontWeight, Image,
    ImageFormat, InteractiveElement as _, IntoElement, KeyDownEvent, Modifiers, MouseButton,
    MouseDownEvent, ParentElement as _, Pixels, Point, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window, div, px,
};
use nusadisk_core::EngineCommand;
use nusadisk_core::db::{NodeKind, NodeRecord, TrashedNodeRecord};
use nusadisk_shared::{ExplorerFilter, TextKey, format_bytes, tr, with_placeholder};

use move_picker::{DragPreview, DraggedNodes, MovePicker};
pub use player::{MediaSource, OpenMediaFuture, OpenMediaSink};
use sort::{Sort, SortKey};
use versions::VersionList;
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

/// Hasil tindakan terakhir yang perlu diketahui pengguna.
enum MoveNotice {
    /// Nama baru item yang namanya sudah terpakai di folder itu.
    Renamed(Vec<String>),
    IntoDescendant,
    Failed(String),
    /// Tindakan selain pemindahan, misalnya unduhan, ditolak mesin.
    ActionFailed(String),
}

/// Panel utama Explorer & Galeri yang dimiliki sebagai `Entity<ExplorerPanel>`.
pub struct ExplorerPanel {
    filter: ExplorerFilter,
    view_mode: ViewMode,
    table_sort: Sort,
    gallery_sort: Sort,
    current_parent_id: Option<String>,
    breadcrumbs: Vec<NodeRecord>,
    nodes: Vec<NodeRecord>,
    /// Item terpilih; selalu bagian dari `nodes`.
    selected_ids: HashSet<String>,
    /// Item yang terakhir dipilih tanpa Shift: ujung tetap untuk Shift+Klik.
    selection_anchor_id: Option<String>,
    focus_handle: FocusHandle,
    trashed_items: Vec<TrashedNodeRecord>,
    /// Hanya untuk file di `nodes`.
    thumbnails: HashMap<String, Arc<Image>>,
    /// Jendela sedang di tray.
    thumbnails_paused: bool,
    search_input: Entity<InputState>,
    search_query: String,
    telegram_connected: bool,
    mounted_drive: Option<PathBuf>,
    drop_target: Option<DropTarget>,
    self_drive_warning: bool,
    move_notice: Option<MoveNotice>,
    /// Dialog "Pindahkan ke…" yang menunggu daftar folder.
    move_picker: Option<WeakEntity<MovePicker>>,
    /// Dialog "Riwayat Versi" yang menunggu daftar versi.
    version_list: Option<WeakEntity<VersionList>>,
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
            table_sort: Sort::by(SortKey::Name),
            gallery_sort: Sort::by(SortKey::Modified),
            current_parent_id: None,
            breadcrumbs: Vec::new(),
            nodes: Vec::new(),
            selected_ids: HashSet::new(),
            selection_anchor_id: None,
            focus_handle: cx.focus_handle(),
            trashed_items: Vec::new(),
            thumbnails: HashMap::new(),
            thumbnails_paused: false,
            search_input,
            search_query: String::new(),
            telegram_connected: false,
            mounted_drive: None,
            drop_target: None,
            self_drive_warning: false,
            move_notice: None,
            move_picker: None,
            version_list: None,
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
        self.release_thumbnails(cx);
    }

    /// Membuang semua thumbnail dan tidak memintanya lagi sampai
    /// [`Self::resume_thumbnails`]; dipakai selama jendela berada di tray.
    pub fn pause_thumbnails(&mut self, cx: &mut Context<Self>) {
        self.thumbnails_paused = true;
        self.release_thumbnails(cx);
    }

    pub fn resume_thumbnails(&mut self) {
        self.thumbnails_paused = false;
        self.request_missing_thumbnails();
    }

    /// GPUI menyimpan hasil dekodenya sampai diminta membuangnya; teksturnya ikut
    /// terhapus saat jendela berikutnya digambar.
    pub fn release_thumbnails(&mut self, cx: &mut Context<Self>) {
        for (_, image) in self.thumbnails.drain() {
            image.release_asset(cx);
        }
        cx.notify();
    }

    /// Meminta thumbnail terenkripsi yang belum ada untuk file gambar/video.
    fn request_missing_thumbnails(&self) {
        if self.thumbnails_paused {
            return;
        }
        let node_ids: Vec<String> = self
            .nodes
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
        if !node_ids.is_empty() {
            (self.send_command)(EngineCommand::LoadThumbnails { node_ids });
        }
    }

    pub fn set_mounted_drive(&mut self, drive: Option<PathBuf>, cx: &mut Context<Self>) {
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
                self.set_view_mode(ViewMode::Gallery, cx);
            } else if filter == ExplorerFilter::Trash {
                self.set_view_mode(ViewMode::Table, cx);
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

        self.nodes = nodes;
        self.sort().apply(&mut self.nodes);
        let shown: HashSet<&str> = self.nodes.iter().map(|n| n.id.as_str()).collect();
        for (_, image) in self
            .thumbnails
            .extract_if(|id, _| !shown.contains(id.as_str()))
        {
            image.release_asset(cx);
        }
        self.request_missing_thumbnails();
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
        if self.thumbnails_paused {
            return;
        }
        let shown: HashSet<&str> = self.nodes.iter().map(|n| n.id.as_str()).collect();
        for (node_id, _w, _h, webp_bytes) in items {
            if shown.contains(node_id.as_str()) && !self.thumbnails.contains_key(&node_id) {
                let image = Arc::new(Image::from_bytes(ImageFormat::Webp, webp_bytes));
                // Foto yang isinya sama berbagi satu hasil dekode.
                image.claim_asset(cx);
                self.thumbnails.insert(node_id, image);
            }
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

    pub fn on_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.move_notice = Some(MoveNotice::ActionFailed(message));
        cx.notify();
    }

    pub fn on_all_folders_listed(&mut self, folders: Vec<NodeRecord>, cx: &mut Context<Self>) {
        if let Some(picker) = self.move_picker.take().and_then(|p| p.upgrade()) {
            picker.update(cx, |picker, cx| picker.set_folders(folders, cx));
        }
    }

    pub fn on_versions_listed(
        &mut self,
        node_id: &str,
        versions: Vec<NodeRecord>,
        cx: &mut Context<Self>,
    ) {
        if let Some(list) = self.version_list.as_ref().and_then(|l| l.upgrade())
            && list.read(cx).node.id == node_id
        {
            list.update(cx, |list, cx| list.set_versions(versions, cx));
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

    /// Seluruh pilihan bila `node` terpilih, selain itu hanya `node`.
    fn acting_on(&self, node: NodeRecord) -> Vec<NodeRecord> {
        if self.selected_ids.contains(&node.id) {
            self.selected_nodes()
        } else {
            vec![node]
        }
    }

    /// Menu klik kanan untuk satu item vault. Unduh, pindah, dan hapus berlaku
    /// untuk seluruh pilihan; aksi lain untuk item yang diklik.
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
            .item(
                item(
                    TextKey::ActionDownload,
                    LucideIcon::Download,
                    |this, node, window, cx| {
                        this.pick_download(this.acting_on(node), window, cx);
                    },
                )
                .disabled(!this.telegram_connected),
            )
            .item(item(
                TextKey::ActionMoveTo,
                LucideIcon::FolderInput,
                |this, node, window, cx| {
                    this.open_move_dialog(this.acting_on(node), window, cx);
                },
            ))
            .item(item(
                TextKey::ActionRename,
                LucideIcon::Pencil,
                |this, node, window, cx| this.open_rename_dialog(node, window, cx),
            ))
            .when(is_file, |menu| {
                menu.item(item(
                    TextKey::ActionVersions,
                    LucideIcon::Files,
                    |this, node, window, cx| this.open_versions_dialog(node, window, cx),
                ))
            })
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
                    |this, node, window, cx| {
                        this.open_delete_dialog(this.acting_on(node), window, cx);
                    },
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
            MoveNotice::ActionFailed(message) => Alert::error(
                id,
                format!("{} {message}", tr(cx, TextKey::ExplorerActionError)),
            ),
        };
        Some(
            div()
                .debug_selector(|| "notice".to_owned())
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
                .child(self.render_list_header(cx))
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
                                                    this.set_view_mode(ViewMode::Table, cx);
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
                                                    this.set_view_mode(ViewMode::Gallery, cx);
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

fn blake3_hex(bytes: &[u8; 32]) -> String {
    let mut s = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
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

#[cfg(test)]
#[path = "tests/lib.rs"]
mod tests;
