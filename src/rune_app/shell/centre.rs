#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CentrePaneKind {
    Events,
    Contact,
    Needle,
}

impl CentrePaneKind {
    pub const ALL: [Self; 3] = [Self::Events, Self::Contact, Self::Needle];

    pub fn from_centre_view(view: CentreView) -> Option<Self> {
        match view {
            CentreView::Events => Some(Self::Events),
            CentreView::Piezo => Some(Self::Contact),
            CentreView::Needle => Some(Self::Needle),
            CentreView::Split => None,
        }
    }

    pub fn centre_view(self) -> CentreView {
        match self {
            Self::Events => CentreView::Events,
            Self::Contact => CentreView::Piezo,
            Self::Needle => CentreView::Needle,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Events => "Events",
            Self::Contact => "Contact",
            Self::Needle => "Needle",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Events => "Event preview",
            Self::Contact => "Piezo contact",
            Self::Needle => "Needle and LVDT",
        }
    }

    pub fn description(self) -> &'static str {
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

    pub fn tab_key(self) -> &'static str {
        match self {
            Self::Events => "centre-pane-tab-events",
            Self::Contact => "centre-pane-tab-contact",
            Self::Needle => "centre-pane-tab-needle",
        }
    }

    pub fn remove_key(self) -> &'static str {
        match self {
            Self::Events => "centre-pane-remove-events",
            Self::Contact => "centre-pane-remove-contact",
            Self::Needle => "centre-pane-remove-needle",
        }
    }

    pub fn add_key(self) -> &'static str {
        match self {
            Self::Events => "centre-pane-add-events",
            Self::Contact => "centre-pane-add-contact",
            Self::Needle => "centre-pane-add-needle",
        }
    }

    pub fn slot_key(self) -> &'static str {
        match self {
            Self::Events => "centre-pane-slot-events",
            Self::Contact => "centre-pane-slot-contact",
            Self::Needle => "centre-pane-slot-needle",
        }
    }

    pub fn add_label(self) -> &'static str {
        match self {
            Self::Events => "Add Events",
            Self::Contact => "Add Contact",
            Self::Needle => "Add Needle",
        }
    }

    pub fn add_description(self) -> &'static str {
        match self {
            Self::Events => "Add the event preview to the split layout.",
            Self::Contact => "Add the piezo contact view to the split layout.",
            Self::Needle => "Add the needle and LVDT view to the split layout.",
        }
    }

    pub fn remove_label(self) -> &'static str {
        match self {
            Self::Events => "Remove Events view",
            Self::Contact => "Remove Contact view",
            Self::Needle => "Remove Needle view",
        }
    }

    pub fn remove_description(self) -> &'static str {
        match self {
            Self::Events => "Remove the event preview from the split layout.",
            Self::Contact => "Remove the piezo contact view from the split layout.",
            Self::Needle => "Remove the needle and LVDT view from the split layout.",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CentreView {
    #[default]
    Events,
    Split,
    Piezo,
    Needle,
}

impl CentreView {
    pub fn label(self) -> &'static str {
        match self {
            Self::Events => "Events",
            Self::Split => "Split",
            Self::Piezo => "Contact",
            Self::Needle => "Needle",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Events => "Show events only.",
            Self::Split => "Show events above the piezo contact graph.",
            Self::Piezo => "Show the piezo contact graph only.",
            Self::Needle => "Show the animated shaker and LVDT bench view.",
        }
    }

    pub fn toggled(self) -> Self {
        match self {
            Self::Events => Self::Split,
            Self::Split => Self::Piezo,
            Self::Piezo => Self::Needle,
            Self::Needle => Self::Events,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Events => "centre-view-events",
            Self::Split => "centre-view-split",
            Self::Piezo => "centre-view-piezo",
            Self::Needle => "centre-view-needle",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CentrePaneList {
    items: [CentrePaneKind; 3],
    len: usize,
}

impl CentrePaneList {
    pub fn single(kind: CentrePaneKind) -> Self {
        Self {
            items: [kind; 3],
            len: 1,
        }
    }

    pub fn from_split(layout: &CentrePaneLayout) -> Self {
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

    pub fn as_slice(&self) -> &[CentrePaneKind] {
        match self.items.get(..self.len.min(self.items.len())) {
            Some(slice) => slice,
            None => &[],
        }
    }

    pub fn len(&self) -> usize {
        self.as_slice().len()
    }

    pub fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }

    pub fn contains(&self, kind: CentrePaneKind) -> bool {
        self.as_slice().contains(&kind)
    }

    pub fn first(&self) -> Option<CentrePaneKind> {
        self.as_slice().first().copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CentrePaneLayout {
    split_views: [CentrePaneKind; 3],
    split_len: usize,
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
    pub fn split_slice(&self) -> &[CentrePaneKind] {
        match self
            .split_views
            .get(..self.split_len.min(self.split_views.len()))
        {
            Some(slice) => slice,
            None => &[],
        }
    }

    pub fn panes(&self, view: CentreView) -> CentrePaneList {
        match CentrePaneKind::from_centre_view(view) {
            Some(kind) => CentrePaneList::single(kind),
            None => CentrePaneList::from_split(self),
        }
    }

    pub fn ensure_split_has_two(&mut self, fallback: CentrePaneKind) {
        if self.split_len >= 2 {
            return;
        }
        let mut ordered = [fallback; 3];
        let mut len = 0usize;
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

    pub fn set_split_pair(&mut self, first: CentrePaneKind, second: CentrePaneKind) {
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

    pub fn add(&mut self, kind: CentrePaneKind) -> bool {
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

    pub fn remove(&mut self, kind: CentrePaneKind) -> usize {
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

    pub fn place_at(&mut self, kind: CentrePaneKind, index: usize) {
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

    pub fn move_to(&mut self, kind: CentrePaneKind, index: usize) {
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CentrePaneDragState {
    pane: Option<CentrePaneKind>,
    start_slot: usize,
    target_slot: Option<usize>,
}

impl CentrePaneDragState {
    pub fn is_dragging(&self) -> bool {
        self.pane.is_some()
    }

    pub fn pane(&self) -> Option<CentrePaneKind> {
        self.pane
    }

    pub fn start_slot(&self) -> usize {
        self.start_slot
    }

    pub fn target_slot(&self) -> Option<usize> {
        self.target_slot
    }

    pub fn begin(&mut self, pane: CentrePaneKind, start_slot: usize) {
        self.pane = Some(pane);
        self.start_slot = start_slot;
        self.target_slot = Some(start_slot);
    }

    pub fn set_target(&mut self, target_slot: usize) {
        if self.pane.is_some() {
            self.target_slot = Some(target_slot);
        }
    }

    pub fn advance_by(&mut self, delta_x: f32, rem_size: f32, stride_rem: f32, slot_count: usize) {
        if self.pane.is_none() || slot_count == 0 || !delta_x.is_finite() {
            return;
        }
        if !rem_size.is_finite() || rem_size <= 0.0 || !stride_rem.is_finite() || stride_rem <= 0.0
        {
            return;
        }
        let stride = rem_size * stride_rem;
        let steps = (delta_x / stride).round() as isize;
        let base = self.start_slot as isize + steps;
        let last = slot_count.saturating_sub(1) as isize;
        let target = base.clamp(0, last) as usize;
        self.target_slot = Some(target);
    }

    pub fn clear(&mut self) {
        self.pane = None;
        self.start_slot = 0;
        self.target_slot = None;
    }
}

pub fn centre_preview_title(panes: &[CentrePaneKind]) -> &'static str {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_pair_order_add_remove_and_reorder_are_bounded() -> Result<(), String> {
        let mut layout = CentrePaneLayout::default();
        if layout.split_slice() != [CentrePaneKind::Events, CentrePaneKind::Contact] {
            return Err("unexpected default split layout".into());
        }
        if layout.add(CentrePaneKind::Events) {
            return Err("duplicate pane must be rejected".into());
        }
        if !layout.add(CentrePaneKind::Needle) {
            return Err("third pane should be added".into());
        }
        if layout.add(CentrePaneKind::Needle) {
            return Err("fourth pane must be rejected".into());
        }
        layout.move_to(CentrePaneKind::Needle, 0);
        if layout.split_slice()
            != [
                CentrePaneKind::Needle,
                CentrePaneKind::Events,
                CentrePaneKind::Contact,
            ]
        {
            return Err("move_to did not reorder the split".into());
        }
        if layout.remove(CentrePaneKind::Events) != 2 {
            return Err("remove should leave two panes".into());
        }
        layout.set_split_pair(CentrePaneKind::Contact, CentrePaneKind::Contact);
        if layout.split_slice() != [CentrePaneKind::Needle, CentrePaneKind::Contact] {
            return Err("equal split pair must be rejected".into());
        }
        layout.set_split_pair(CentrePaneKind::Contact, CentrePaneKind::Events);
        if layout.split_slice() != [CentrePaneKind::Contact, CentrePaneKind::Events] {
            return Err("split pair was not applied".into());
        }
        layout.remove(CentrePaneKind::Events);
        layout.ensure_split_has_two(CentrePaneKind::Contact);
        if layout.split_slice().len() != 2
            || !layout.split_slice().contains(&CentrePaneKind::Contact)
        {
            return Err("ensure_split_has_two lost its fallback".into());
        }
        layout.place_at(CentrePaneKind::Needle, 0);
        if layout.split_slice().first().copied() != Some(CentrePaneKind::Needle) {
            return Err("place_at did not place a missing pane".into());
        }
        Ok(())
    }

    #[test]
    fn pane_drag_tracks_target_slots_and_clamps_to_split() -> Result<(), String> {
        let mut drag = CentrePaneDragState::default();
        if drag.is_dragging() {
            return Err("fresh drag should be idle".into());
        }
        drag.begin(CentrePaneKind::Events, 0);
        drag.advance_by(16.0 * 6.5, 16.0, 6.5, 3);
        if drag.target_slot() != Some(1) {
            return Err("drag should advance one slot".into());
        }
        drag.advance_by(16.0 * 65.0, 16.0, 6.5, 3);
        if drag.target_slot() != Some(2) {
            return Err("drag should clamp to the last slot".into());
        }
        drag.set_target(1);
        if drag.target_slot() != Some(1) {
            return Err("hover target should override drag delta".into());
        }
        drag.advance_by(f32::NAN, 16.0, 6.5, 3);
        if drag.target_slot() != Some(1) {
            return Err("non-finite drag must not corrupt the target".into());
        }
        drag.clear();
        if drag.is_dragging() {
            return Err("clear should end the drag".into());
        }
        Ok(())
    }

    #[test]
    fn centre_views_cycle_in_contract_order() {
        assert_eq!(CentreView::Events.toggled(), CentreView::Split);
        assert_eq!(CentreView::Split.toggled(), CentreView::Piezo);
        assert_eq!(CentreView::Piezo.toggled(), CentreView::Needle);
        assert_eq!(CentreView::Needle.toggled(), CentreView::Events);
        assert_eq!(
            CentrePaneKind::from_centre_view(CentreView::Piezo),
            Some(CentrePaneKind::Contact)
        );
        assert_eq!(CentrePaneKind::from_centre_view(CentreView::Split), None);
        assert_eq!(
            CentrePaneList::from_split(&CentrePaneLayout::default()).len(),
            2
        );
    }
}
