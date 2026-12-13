#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SelectionState<Point, Value> {
    #[default]
    Empty,
    Draft {
        anchor: Point,
        current: Point,
        previous: Option<Value>,
    },
    Committed {
        value: Value,
    },
}

impl<Point: Copy, Value: Copy> SelectionState<Point, Value> {
    pub fn begin(&mut self, point: Point) {
        let previous = match self {
            Self::Draft { previous, .. } => *previous,
            Self::Committed { value } => Some(*value),
            Self::Empty => None,
        };
        *self = Self::Draft {
            anchor: point,
            current: point,
            previous,
        };
    }

    pub fn update(&mut self, point: Point) {
        if let Self::Draft { current, .. } = self {
            *current = point;
        }
    }

    pub fn draft(&self) -> Option<(Point, Point)> {
        match self {
            Self::Draft {
                anchor, current, ..
            } => Some((*anchor, *current)),
            Self::Empty | Self::Committed { .. } => None,
        }
    }

    pub fn is_drafting(&self) -> bool {
        matches!(self, Self::Draft { .. })
    }

    pub fn committed(&self) -> Option<Value> {
        match self {
            Self::Committed { value } => Some(*value),
            Self::Empty | Self::Draft { .. } => None,
        }
    }

    pub fn commit(&mut self, value: Option<Value>) -> Option<Value> {
        let Self::Draft { previous, .. } = *self else {
            return None;
        };
        *self = match value {
            Some(value) => Self::Committed { value },
            None => match previous {
                Some(value) => Self::Committed { value },
                None => Self::Empty,
            },
        };
        value
    }

    pub fn cancel_draft(&mut self) {
        if let Self::Draft { previous, .. } = *self {
            *self = match previous {
                Some(value) => Self::Committed { value },
                None => Self::Empty,
            };
        }
    }

    pub fn clear(&mut self) {
        *self = Self::Empty;
    }
}

pub fn normalized_pair<T: Ord>(first: T, second: T) -> (T, T) {
    if first <= second {
        (first, second)
    } else {
        (second, first)
    }
}

#[cfg(test)]
mod tests {
    use super::{SelectionState, normalized_pair};

    #[test]
    fn draft_commits_cancels_and_clears() {
        let mut selection: SelectionState<u64, (u64, u64)> = SelectionState::Empty;
        assert_eq!(selection.draft(), None);
        selection.begin(800);
        selection.update(200);
        assert_eq!(selection.draft(), Some((800, 200)));
        assert_eq!(
            selection.commit(Some(normalized_pair(800, 200))),
            Some((200, 800))
        );
        assert_eq!(selection.committed(), Some((200, 800)));
        selection.begin(50);
        selection.cancel_draft();
        assert_eq!(selection.committed(), Some((200, 800)));
        selection.begin(10);
        assert_eq!(selection.commit(None), None);
        assert_eq!(selection.committed(), Some((200, 800)));
        assert_eq!(selection.draft(), None);
        selection.clear();
        assert_eq!(selection.committed(), None);
    }

    #[test]
    fn update_without_a_draft_is_a_noop() {
        let mut selection: SelectionState<u64, (u64, u64)> = SelectionState::Empty;
        selection.update(5);
        assert_eq!(selection, SelectionState::Empty);
        selection.begin(1);
        selection.commit(Some((1, 2)));
        selection.update(9);
        assert_eq!(selection.committed(), Some((1, 2)));
    }
}
