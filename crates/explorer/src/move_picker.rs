//! Memindahkan item vault: payload drag & drop internal dan isi dialog
//! pemilih folder "Pindahkan ke…".

use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, Point, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, UniformListScrollHandle, Window,
    assets::IconName as LucideIcon,
    component::{
        ActiveTheme as _, Icon, Sizable as _, h_flex,
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, uniform_list,
};
use nusadisk_core::db::NodeRecord;
use nusadisk_shared::{TextKey, tr, with_placeholder};

use crate::ExplorerPanel;

/// Item vault yang sedang ditarik di dalam aplikasi.
pub(crate) struct DraggedNodes(pub(crate) Rc<[NodeRecord]>);

/// `false` bila tujuan adalah salah satu item itu sendiri, atau semua item
/// sudah berada di sana. Subfolder yang lebih dalam ditolak oleh database.
pub(crate) fn can_move_into(nodes: &[NodeRecord], target: Option<&str>) -> bool {
    nodes.iter().all(|n| Some(n.id.as_str()) != target)
        && nodes.iter().any(|n| n.parent_id.as_deref() != target)
}

/// Ikon dan nama satu item, atau `"{N} {unit}"` untuk beberapa item.
fn describe_nodes(nodes: &[NodeRecord], unit: &str) -> (LucideIcon, String) {
    match nodes {
        [node] => (ExplorerPanel::node_icon(node), node.name.clone()),
        _ => (LucideIcon::Files, format!("{} {unit}", nodes.len())),
    }
}

/// Label yang mengikuti kursor selama item ditarik.
pub(crate) struct DragPreview {
    pub(crate) nodes: Rc<[NodeRecord]>,
    /// Posisi kursor di dalam baris/kartu; GPUI menggambar pratinjau dari sudutnya.
    pub(crate) cursor: Point<Pixels>,
}

impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let unit = tr(cx, TextKey::ExplorerViewSummaryItems);
        let (icon, label) = describe_nodes(&self.nodes, unit);
        div()
            .pl(self.cursor.x + px(12.0))
            .pt(self.cursor.y + px(12.0))
            .child(
                h_flex()
                    .max_w(px(260.0))
                    .px_2()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().primary)
                    .bg(cx.theme().popover)
                    .shadow_md()
                    .text_sm()
                    .text_color(cx.theme().popover_foreground)
                    .child(Icon::new(icon).small())
                    .child(div().min_w_0().truncate().child(label)),
            )
    }
}

/// Satu baris tujuan di dialog; `id: None` adalah root vault.
pub(crate) struct MoveTarget {
    pub(crate) id: Option<String>,
    pub(crate) name: String,
    pub(crate) path: String,
    pub(crate) depth: usize,
    pub(crate) enabled: bool,
    /// Semua item yang dipindahkan sudah berada di folder ini.
    pub(crate) is_origin: bool,
}

/// Menyusun folder menjadi daftar berjenjang (induk mendahului anak, urutan
/// saudara mengikuti `folders`). Folder yang ikut pindah beserta seluruh isinya
/// dan folder asal tidak bisa dipilih.
pub(crate) fn build_move_targets(
    folders: Vec<NodeRecord>,
    moving: &[NodeRecord],
    root_label: &str,
) -> Vec<MoveTarget> {
    let mut children: HashMap<Option<String>, Vec<NodeRecord>> = HashMap::new();
    for folder in folders {
        children
            .entry(folder.parent_id.clone())
            .or_default()
            .push(folder);
    }

    let mut targets = Vec::new();
    // (id, nama, path, kedalaman, berada di dalam folder yang ikut pindah)
    let mut stack = vec![(None, root_label.to_owned(), root_label.to_owned(), 0, false)];
    while let Some((id, name, path, depth, inside_moving)) = stack.pop() {
        let inside_moving = inside_moving || moving.iter().any(|n| Some(&n.id) == id.as_ref());
        for child in children.remove(&id).unwrap_or_default().into_iter().rev() {
            let child_path = format!("{path} / {}", child.name);
            stack.push((
                Some(child.id),
                child.name,
                child_path,
                depth + 1,
                inside_moving,
            ));
        }
        targets.push(MoveTarget {
            enabled: !inside_moving && can_move_into(moving, id.as_deref()),
            is_origin: moving.iter().all(|n| n.parent_id == id),
            id,
            name,
            path,
            depth,
        });
    }
    targets
}

/// Isi dialog "Pindahkan ke…": pencarian dan daftar folder.
pub(crate) struct MovePicker {
    pub(crate) nodes: Vec<NodeRecord>,
    targets: Vec<MoveTarget>,
    selected: Option<usize>,
    search: Entity<InputState>,
    scroll: UniformListScrollHandle,
    _search_sub: Subscription,
}

impl MovePicker {
    pub(crate) fn new(nodes: Vec<NodeRecord>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| {
            let input = InputState::new(window, cx);
            with_placeholder(input, TextKey::DialogMoveSearchPlaceholder, window, cx)
        });
        let search_sub = cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                // Pilihan bisa tersaring keluar; jangan memindahkan ke folder yang tak terlihat.
                this.selected = None;
                cx.notify();
            }
        });
        Self {
            nodes,
            targets: Vec::new(),
            selected: None,
            search,
            scroll: UniformListScrollHandle::new(),
            _search_sub: search_sub,
        }
    }

    pub(crate) fn focus_search(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .update(cx, |search, cx| search.focus(window, cx));
    }

    pub(crate) fn set_folders(&mut self, folders: Vec<NodeRecord>, cx: &mut Context<Self>) {
        let root_label = tr(cx, TextKey::ExplorerRootBreadcrumb);
        self.targets = build_move_targets(folders, &self.nodes, root_label);
        self.selected = None;
        cx.notify();
    }

    pub(crate) fn selected_target(&self) -> Option<&MoveTarget> {
        self.selected.and_then(|ix| self.targets.get(ix))
    }

    fn render_target(
        &self,
        ix: usize,
        searching: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let target = &self.targets[ix];
        let selected = self.selected == Some(ix);
        // Batasi indentasi agar nama di folder yang sangat dalam tetap terbaca.
        let depth = if searching { 0 } else { target.depth.min(8) };
        let icon = if target.id.is_none() {
            LucideIcon::HardDrive
        } else {
            LucideIcon::Folder
        };
        let note = if target.is_origin {
            Some(tr(cx, TextKey::DialogMoveCurrentLocation).into())
        } else {
            searching.then(|| SharedString::from(target.path.clone()))
        };
        h_flex()
            .id(("move-target", ix))
            .debug_selector(|| format!("move-target-{}", target.id.as_deref().unwrap_or("root")))
            .w_full()
            .h(px(32.0))
            .pr_3()
            .pl(px(8.0 + 16.0 * depth as f32))
            .gap_2()
            .items_center()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(gpui_kit::transparent_black())
            .text_sm()
            .text_color(cx.theme().foreground)
            .child(
                Icon::new(icon)
                    .small()
                    .flex_shrink_0()
                    .text_color(cx.theme().primary),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(target.name.clone()),
            )
            .children(note.map(|note: SharedString| {
                div()
                    .max_w(px(200.0))
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(note)
            }))
            .when(selected, |row| {
                row.bg(cx.theme().accent)
                    .child(Icon::new(LucideIcon::Check).small().flex_shrink_0())
            })
            .when(!target.enabled, |row| row.opacity(0.5))
            .when(target.enabled, |row| {
                row.cursor_pointer()
                    .hover(|s| s.bg(cx.theme().accent))
                    .tab_index(0)
                    .focus_visible(|s| s.border_color(cx.theme().ring))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected = Some(ix);
                        cx.notify();
                    }))
            })
    }
}

impl Render for MovePicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.search.read(cx).value().trim().to_lowercase();
        let searching = !query.is_empty();
        let visible: Vec<usize> = (0..self.targets.len())
            .filter(|&ix| !searching || self.targets[ix].path.to_lowercase().contains(&query))
            .collect();
        let no_match = visible.is_empty() && !self.targets.is_empty();
        let (icon, label) = describe_nodes(&self.nodes, tr(cx, TextKey::ExplorerSelectedCount));

        v_flex()
            .gap_3()
            .py_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(Icon::new(icon).small())
                    .child(div().min_w_0().truncate().child(label)),
            )
            .child(
                div()
                    .debug_selector(|| "move-search".to_owned())
                    .child(Input::new(&self.search)),
            )
            .child(
                div()
                    .relative()
                    .h(px(288.0))
                    .child(
                        uniform_list(
                            "move-targets",
                            visible.len(),
                            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                                visible[range]
                                    .iter()
                                    .map(|&ix| this.render_target(ix, searching, cx))
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .size_full()
                        .track_scroll(&self.scroll),
                    )
                    .vertical_scrollbar(&self.scroll)
                    .when(no_match, |list| {
                        list.child(
                            v_flex()
                                .absolute()
                                .inset_0()
                                .items_center()
                                .justify_center()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(tr(cx, TextKey::DialogMoveNoMatch)),
                        )
                    }),
            )
    }
}
