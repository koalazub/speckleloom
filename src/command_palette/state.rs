use super::catalog::PaletteEntry;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CommandPaletteState {
    pub(crate) query: String,
    pub(crate) selected: usize,
}

impl CommandPaletteState {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn set_query(&mut self, query: String) {
        self.query = query;
        self.selected = 0;
    }

    pub(crate) fn move_selection(&mut self, delta: isize, count: usize) {
        if count == 0 {
            self.selected = 0;
            return;
        }
        let next = self.selected as isize + delta;
        self.selected = next.clamp(0, count as isize - 1) as usize;
    }

    pub(crate) fn selected_entry<'a>(
        &self,
        palette_entries: &'a [PaletteEntry],
    ) -> Option<&'a PaletteEntry> {
        palette_entries.get(self.selected)
    }
}
