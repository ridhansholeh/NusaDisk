//! Urutan daftar file.

use std::cmp::Ordering;

use gpui_kit::{Div, Stateful};

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SortKey {
    Name,
    Modified,
    Size,
    Type,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Sort {
    pub(crate) key: SortKey,
    pub(crate) descending: bool,
}

impl Sort {
    /// Arah pertama untuk `key`: yang terbaru dan terbesar lebih dulu.
    pub(crate) fn by(key: SortKey) -> Self {
        Self {
            key,
            descending: matches!(key, SortKey::Modified | SortKey::Size),
        }
    }

    /// Folder selalu di atas, dan yang nilainya sama diurutkan menurut nama.
    pub(crate) fn apply(self, nodes: &mut [NodeRecord]) {
        nodes.sort_by_cached_key(|n| n.name.to_lowercase());
        let direction = |order: Ordering| {
            if self.descending {
                order.reverse()
            } else {
                order
            }
        };
        match self.key {
            SortKey::Name if self.descending => nodes.reverse(),
            SortKey::Name => {}
            SortKey::Modified => {
                nodes.sort_by(|a, b| direction(a.modified_at.cmp(&b.modified_at)));
            }
            SortKey::Size => nodes.sort_by(|a, b| direction(a.size_bytes.cmp(&b.size_bytes))),
            SortKey::Type => {
                nodes.sort_by(|a, b| direction(extension(a).cmp(&extension(b))));
            }
        }
        nodes.sort_by_key(|n| n.kind != NodeKind::Folder);
    }
}

fn extension(node: &NodeRecord) -> Option<String> {
    let (stem, extension) = node.name.rsplit_once('.')?;
    (node.kind == NodeKind::File && !stem.is_empty()).then(|| extension.to_lowercase())
}

impl ExplorerPanel {
    /// Tabel dan Galeri mengingat urutannya masing-masing.
    pub(super) fn sort(&self) -> Sort {
        match self.view_mode {
            ViewMode::Table => self.table_sort,
            ViewMode::Gallery => self.gallery_sort,
        }
    }

    pub(super) fn set_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        self.view_mode = mode;
        self.sort().apply(&mut self.nodes);
        cx.notify();
    }

    /// Memilih kunci yang sama lagi membalik arahnya.
    fn sort_by(&mut self, key: SortKey, cx: &mut Context<Self>) {
        let mut next = Sort::by(key);
        let current = self.sort();
        if current.key == key {
            next.descending = !current.descending;
        }
        match self.view_mode {
            ViewMode::Table => self.table_sort = next,
            ViewMode::Gallery => self.gallery_sort = next,
        }
        next.apply(&mut self.nodes);
        cx.notify();
    }

    /// Judul kolom yang mengurutkan daftar saat diklik.
    pub(super) fn sort_header(
        &self,
        key: SortKey,
        label: TextKey,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let sort = self.sort();
        let active = sort.key == key;
        h_flex()
            .id(SharedString::from(format!("sort-{key:?}")))
            .debug_selector(|| format!("sort-{key:?}"))
            .gap_1()
            .items_center()
            .cursor_pointer()
            .rounded(cx.theme().radius)
            .text_color(if active {
                cx.theme().foreground
            } else {
                cx.theme().muted_foreground
            })
            .hover(|s| s.text_color(cx.theme().foreground))
            .tab_index(0)
            .focus_visible(|s| s.bg(cx.theme().accent))
            .child(tr(cx, label))
            .when(active, |header| {
                header.child(
                    Icon::new(if sort.descending {
                        LucideIcon::ArrowDown
                    } else {
                        LucideIcon::ArrowUp
                    })
                    .xsmall(),
                )
            })
            .on_click(cx.listener(move |this, _, _, cx| this.sort_by(key, cx)))
    }
}
