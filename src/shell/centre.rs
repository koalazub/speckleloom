use crate::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CentrePaneKind {
    Events,
    Contact,
    Needle,
}

impl CentrePaneKind {
    pub(crate) const ALL: [Self; 3] = [Self::Events, Self::Contact, Self::Needle];

    pub(crate) fn from_centre_view(view: CentreView) -> Option<Self> {
        match view {
            CentreView::Events => Some(Self::Events),
            CentreView::Piezo => Some(Self::Contact),
            CentreView::Needle => Some(Self::Needle),
            CentreView::Split => None,
        }
    }

    pub(crate) fn centre_view(self) -> CentreView {
        match self {
            Self::Events => CentreView::Events,
            Self::Contact => CentreView::Piezo,
            Self::Needle => CentreView::Needle,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Events => "Events",
            Self::Contact => "Contact",
            Self::Needle => "Needle",
        }
    }

    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Events => "Event preview",
            Self::Contact => "Piezo contact",
            Self::Needle => "Needle and LVDT",
        }
    }

    pub(crate) fn description(self) -> &'static str {
        match self {
            Self::Events => {
                "Event preview pane. Click to show events alone, or drag to reorder the split."
            }
            Self::Contact => {
                "Piezo contact pane. Click to show contact alone, or drag to reorder the split."
            }
            Self::Needle => {
                "Needle and LVDT pane. Click to show needle alone, or drag to reorder the split."
            }
        }
    }

    pub(crate) fn tab_debug_id(self) -> &'static str {
        match self {
            Self::Events => "centre-pane-tab-events",
            Self::Contact => "centre-pane-tab-contact",
            Self::Needle => "centre-pane-tab-needle",
        }
    }

    pub(crate) fn remove_debug_id(self) -> &'static str {
        match self {
            Self::Events => "centre-pane-remove-events",
            Self::Contact => "centre-pane-remove-contact",
            Self::Needle => "centre-pane-remove-needle",
        }
    }

    pub(crate) fn add_debug_id(self) -> &'static str {
        match self {
            Self::Events => "centre-pane-add-events",
            Self::Contact => "centre-pane-add-contact",
            Self::Needle => "centre-pane-add-needle",
        }
    }

    pub(crate) fn slot_debug_id(self) -> &'static str {
        match self {
            Self::Events => "centre-pane-slot-events",
            Self::Contact => "centre-pane-slot-contact",
            Self::Needle => "centre-pane-slot-needle",
        }
    }

    pub(crate) fn add_label(self) -> &'static str {
        match self {
            Self::Events => "Add Events",
            Self::Contact => "Add Contact",
            Self::Needle => "Add Needle",
        }
    }

    pub(crate) fn add_description(self) -> &'static str {
        match self {
            Self::Events => "Add the event preview to the split layout.",
            Self::Contact => "Add the piezo contact view to the split layout.",
            Self::Needle => "Add the needle and LVDT view to the split layout.",
        }
    }

    pub(crate) fn remove_label(self) -> &'static str {
        match self {
            Self::Events => "Remove Events view",
            Self::Contact => "Remove Contact view",
            Self::Needle => "Remove Needle view",
        }
    }

    pub(crate) fn remove_description(self) -> &'static str {
        match self {
            Self::Events => "Remove the event preview from the split layout.",
            Self::Contact => "Remove the piezo contact view from the split layout.",
            Self::Needle => "Remove the needle and LVDT view from the split layout.",
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct CentrePaneList {
    pub(crate) items: [CentrePaneKind; 3],
    pub(crate) len: usize,
}

impl CentrePaneList {
    pub(crate) fn single(kind: CentrePaneKind) -> Self {
        Self {
            items: [kind; 3],
            len: 1,
        }
    }

    pub(crate) fn from_split(layout: &CentrePaneLayout) -> Self {
        let mut items = [CentrePaneKind::Events; 3];
        let slice = layout.split_slice();
        for (index, kind) in slice.iter().copied().enumerate() {
            if let Some(slot) = items.get_mut(index) {
                *slot = kind;
            }
        }
        Self {
            items,
            len: slice.len().min(items.len()),
        }
    }

    pub(crate) fn as_slice(&self) -> &[CentrePaneKind] {
        match self.items.get(..self.len.min(self.items.len())) {
            Some(slice) => slice,
            None => &[],
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn contains(&self, kind: CentrePaneKind) -> bool {
        self.as_slice().contains(&kind)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CentrePaneLayout {
    pub(crate) split_views: [CentrePaneKind; 3],
    pub(crate) split_len: usize,
}

impl Default for CentrePaneLayout {
    fn default() -> Self {
        Self {
            split_views: [
                CentrePaneKind::Events,
                CentrePaneKind::Contact,
                CentrePaneKind::Needle,
            ],
            split_len: 2,
        }
    }
}

impl CentrePaneLayout {
    pub(crate) fn split_slice(&self) -> &[CentrePaneKind] {
        match self
            .split_views
            .get(..self.split_len.min(self.split_views.len()))
        {
            Some(slice) => slice,
            None => &[],
        }
    }

    pub(crate) fn panes(&self, view: CentreView) -> CentrePaneList {
        match CentrePaneKind::from_centre_view(view) {
            Some(kind) => CentrePaneList::single(kind),
            None => CentrePaneList::from_split(self),
        }
    }

    pub(crate) fn ensure_split_has_two(&mut self, fallback: CentrePaneKind) {
        if self.split_len >= 2 {
            return;
        }
        let mut ordered = [fallback; 3];
        let mut len = 0;
        if self.split_len == 1
            && let Some(&first) = self.split_slice().first()
            && let Some(slot) = ordered.get_mut(len)
        {
            *slot = first;
            len += 1;
        }
        for kind in CentrePaneKind::ALL {
            if len >= 2 {
                break;
            }
            let contains = ordered
                .get(..len)
                .is_some_and(|slice| slice.contains(&kind));
            if !contains && let Some(slot) = ordered.get_mut(len) {
                *slot = kind;
                len += 1;
            }
        }
        self.split_views = ordered;
        self.split_len = len;
    }

    pub(crate) fn set_split_pair(&mut self, first: CentrePaneKind, second: CentrePaneKind) {
        if first == second {
            return;
        }
        let missing = CentrePaneKind::ALL
            .into_iter()
            .find(|kind| *kind != first && *kind != second)
            .unwrap_or(CentrePaneKind::Needle);
        self.split_views = [first, second, missing];
        self.split_len = 2;
    }

    pub(crate) fn add(&mut self, kind: CentrePaneKind) -> bool {
        if self.split_len >= self.split_views.len() || self.split_slice().contains(&kind) {
            return false;
        }
        let Some(slot) = self.split_views.get_mut(self.split_len) else {
            return false;
        };
        *slot = kind;
        self.split_len += 1;
        true
    }

    pub(crate) fn remove(&mut self, kind: CentrePaneKind) -> usize {
        let Some(index) = self.split_slice().iter().position(|item| *item == kind) else {
            return self.split_len;
        };
        for next in index..self.split_len.saturating_sub(1) {
            let Some(value) = self.split_views.get(next + 1).copied() else {
                break;
            };
            if let Some(slot) = self.split_views.get_mut(next) {
                *slot = value;
            }
        }
        self.split_len = self.split_len.saturating_sub(1);
        self.split_len
    }

    pub(crate) fn place_at(&mut self, kind: CentrePaneKind, index: usize) {
        if self.split_slice().contains(&kind) {
            self.move_to(kind, index);
            return;
        }
        if self.split_len >= self.split_views.len() {
            return;
        }
        let target = index.min(self.split_len);
        let mut cursor = self.split_len;
        while cursor > target {
            let Some(value) = self.split_views.get(cursor - 1).copied() else {
                break;
            };
            if let Some(slot) = self.split_views.get_mut(cursor) {
                *slot = value;
            }
            cursor -= 1;
        }
        if let Some(slot) = self.split_views.get_mut(target) {
            *slot = kind;
            self.split_len += 1;
        }
    }

    pub(crate) fn move_to(&mut self, kind: CentrePaneKind, index: usize) {
        let Some(existing) = self.split_slice().iter().position(|item| *item == kind) else {
            return;
        };
        let target = index.min(self.split_len.saturating_sub(1));
        if existing == target {
            return;
        }
        if existing < target {
            for next in existing..target {
                let Some(value) = self.split_views.get(next + 1).copied() else {
                    break;
                };
                if let Some(slot) = self.split_views.get_mut(next) {
                    *slot = value;
                }
            }
        } else {
            for next in (target + 1..=existing).rev() {
                let Some(value) = self.split_views.get(next - 1).copied() else {
                    break;
                };
                if let Some(slot) = self.split_views.get_mut(next) {
                    *slot = value;
                }
            }
        }
        if let Some(slot) = self.split_views.get_mut(target) {
            *slot = kind;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CentrePaneDrag {
    pub(crate) kind: CentrePaneKind,
}

pub(crate) fn centre_preview_title(panes: &[CentrePaneKind]) -> &'static str {
    match panes {
        [CentrePaneKind::Events] => "Event preview",
        [CentrePaneKind::Contact] => "Piezo contact",
        [CentrePaneKind::Needle] => "Needle and LVDT",
        [CentrePaneKind::Events, CentrePaneKind::Contact]
        | [CentrePaneKind::Contact, CentrePaneKind::Events] => "Events + piezo contact",
        [CentrePaneKind::Events, CentrePaneKind::Needle]
        | [CentrePaneKind::Needle, CentrePaneKind::Events] => "Events + needle",
        [CentrePaneKind::Contact, CentrePaneKind::Needle]
        | [CentrePaneKind::Needle, CentrePaneKind::Contact] => "Piezo contact + needle",
        [
            CentrePaneKind::Events,
            CentrePaneKind::Contact,
            CentrePaneKind::Needle,
        ]
        | [
            CentrePaneKind::Events,
            CentrePaneKind::Needle,
            CentrePaneKind::Contact,
        ]
        | [
            CentrePaneKind::Contact,
            CentrePaneKind::Events,
            CentrePaneKind::Needle,
        ]
        | [
            CentrePaneKind::Contact,
            CentrePaneKind::Needle,
            CentrePaneKind::Events,
        ]
        | [
            CentrePaneKind::Needle,
            CentrePaneKind::Events,
            CentrePaneKind::Contact,
        ]
        | [
            CentrePaneKind::Needle,
            CentrePaneKind::Contact,
            CentrePaneKind::Events,
        ] => "Events + piezo contact + needle",
        _ => "Centre views",
    }
}
