use super::{BridgeSnapshot, BridgeSnapshotEnvelope, CachedDiscovery, PaintEvidence};

pub(super) const STALE_AFTER_MS: u64 = 2_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DiagnosticReading {
    Unavailable,
    Sequence(u64),
}

impl DiagnosticReading {
    fn from_option(sequence: Option<u64>) -> Self {
        sequence.map_or(Self::Unavailable, Self::Sequence)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DiagnosticCursor {
    #[default]
    Unpublished,
    Single(DiagnosticReading),
    Compared {
        previous: DiagnosticReading,
        latest: DiagnosticReading,
    },
}

impl DiagnosticCursor {
    fn record(&mut self, reading: DiagnosticReading) {
        *self = match *self {
            Self::Unpublished => Self::Single(reading),
            Self::Single(previous)
            | Self::Compared {
                latest: previous, ..
            } => Self::Compared {
                previous,
                latest: reading,
            },
        };
    }

    fn repeated(&self) -> bool {
        matches!(
            self,
            Self::Compared { previous, latest } if previous == latest
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct StaleTracker {
    cursor: DiagnosticCursor,
}

impl StaleTracker {
    pub(super) fn record_publish(&mut self, diagnostic_sequence: Option<u64>) {
        self.cursor
            .record(DiagnosticReading::from_option(diagnostic_sequence));
    }

    pub(super) fn is_stale(
        &self,
        now_wall_clock_unix_ms: u64,
        harvested_wall_clock_unix_ms: u64,
    ) -> bool {
        now_wall_clock_unix_ms.saturating_sub(harvested_wall_clock_unix_ms) > STALE_AFTER_MS
            || self.cursor.repeated()
    }
}

#[derive(Clone, Debug)]
pub(super) struct HarvestedSnapshot {
    pub(super) bridge_sequence: u64,
    pub(super) harvested_wall_clock_unix_ms: u64,
    pub(super) diagnostic_sequence: Option<u64>,
    pub(super) session_generation: Option<u64>,
    pub(super) sensor_clock_us: Option<u64>,
    pub(super) snapshot: BridgeSnapshot,
}

impl HarvestedSnapshot {
    fn envelope(&self, now_wall_clock_unix_ms: u64, stale: bool) -> BridgeSnapshotEnvelope {
        BridgeSnapshotEnvelope {
            bridge_sequence: self.bridge_sequence,
            harvested_wall_clock_unix_ms: self.harvested_wall_clock_unix_ms,
            snapshot_age_ms: now_wall_clock_unix_ms
                .saturating_sub(self.harvested_wall_clock_unix_ms),
            stale,
            diagnostic_sequence: self.diagnostic_sequence,
            session_generation: self.session_generation,
            sensor_clock_us: self.sensor_clock_us,
            snapshot: self.snapshot.clone(),
        }
    }
}

#[derive(Default, PartialEq, Eq)]
pub(super) enum HarvestSlot<T> {
    #[default]
    Missing,
    Present(T),
}

impl<T: Clone> HarvestSlot<T> {
    fn from_option(value: Option<T>) -> Self {
        value.map_or(Self::Missing, Self::Present)
    }

    fn clone_option(&self) -> Option<T> {
        match self {
            Self::Missing => None,
            Self::Present(value) => Some(value.clone()),
        }
    }
}

#[derive(Default, PartialEq, Eq)]
struct HarvestState {
    discovery: HarvestSlot<CachedDiscovery>,
    paint: HarvestSlot<PaintEvidence>,
}

pub(super) struct PublishInput {
    pub(super) bridge_sequence: u64,
    pub(super) discovery: Option<CachedDiscovery>,
    pub(super) paint: Option<PaintEvidence>,
}

#[derive(Default)]
enum Publication {
    #[default]
    Empty,
    Published(Box<HarvestedSnapshot>),
}

#[derive(Default)]
pub(super) struct BridgeState {
    publication: Publication,
    next_bridge_sequence: u64,
    harvest: HarvestState,
    harvest_dirty: bool,
    stale_tracker: StaleTracker,
}

impl BridgeState {
    pub(super) fn with_first_sequence_one() -> Self {
        Self {
            next_bridge_sequence: 1,
            ..Self::default()
        }
    }

    pub(super) fn set_harvest(
        &mut self,
        discovery: Option<CachedDiscovery>,
        paint: Option<PaintEvidence>,
    ) -> bool {
        let next = HarvestState {
            discovery: HarvestSlot::from_option(discovery),
            paint: HarvestSlot::from_option(paint),
        };
        if self.harvest == next {
            return false;
        }
        self.harvest = next;
        self.harvest_dirty = true;
        true
    }

    pub(super) fn harvest_dirty(&self) -> bool {
        self.harvest_dirty
    }

    pub(super) fn begin_publish(&mut self) -> PublishInput {
        let bridge_sequence = self.next_bridge_sequence;
        self.next_bridge_sequence = self.next_bridge_sequence.wrapping_add(1);
        self.harvest_dirty = false;
        PublishInput {
            bridge_sequence,
            discovery: self.harvest.discovery.clone_option(),
            paint: self.harvest.paint.clone_option(),
        }
    }

    pub(super) fn publish(&mut self, harvested: HarvestedSnapshot) {
        self.stale_tracker
            .record_publish(harvested.diagnostic_sequence);
        self.publication = Publication::Published(Box::new(harvested));
    }

    pub(super) fn latest_envelope(
        &self,
        now_wall_clock_unix_ms: u64,
    ) -> Option<BridgeSnapshotEnvelope> {
        let Publication::Published(harvested) = &self.publication else {
            return None;
        };
        let stale = self.stale_tracker.is_stale(
            now_wall_clock_unix_ms,
            harvested.harvested_wall_clock_unix_ms,
        );
        Some(harvested.envelope(now_wall_clock_unix_ms, stale))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_tracker_combines_age_and_diagnostic_sequence_repetition() {
        let mut tracker = StaleTracker::default();
        assert!(!tracker.is_stale(1_000, 1_000));
        tracker.record_publish(Some(1));
        assert!(!tracker.is_stale(3_000, 1_000));
        tracker.record_publish(Some(2));
        assert!(!tracker.is_stale(3_000, 1_000));
        assert!(tracker.is_stale(3_001, 1_000));
        tracker.record_publish(Some(2));
        assert!(tracker.is_stale(1_010, 1_000));
        tracker.record_publish(None);
        tracker.record_publish(None);
        assert!(tracker.is_stale(1_010, 1_000));
        tracker.record_publish(Some(7));
        tracker.record_publish(Some(8));
        assert!(!tracker.is_stale(1_010, 1_000));
    }

    #[test]
    fn bridge_state_holds_one_harvest_and_materializes_envelopes() {
        let mut state = BridgeState::with_first_sequence_one();
        assert!(state.latest_envelope(10).is_none());
        let input = state.begin_publish();
        assert_eq!(input.bridge_sequence, 1);
        assert!(input.discovery.is_none());
        assert!(input.paint.is_none());
        let selection = state.begin_publish();
        assert_eq!(selection.bridge_sequence, 2);
    }

    #[test]
    fn set_harvest_marks_dirty_only_when_inputs_change() {
        let mut state = BridgeState::with_first_sequence_one();
        assert!(!state.set_harvest(None, None));
        assert!(!state.harvest_dirty());
        let discovery = CachedDiscovery::new(
            super::super::BridgeDiscoveryState::NotFound,
            None,
            Vec::new(),
        );
        assert!(state.set_harvest(Some(discovery.clone()), None));
        assert!(state.harvest_dirty());
        let input = state.begin_publish();
        assert_eq!(input.discovery, Some(discovery.clone()));
        assert!(!state.set_harvest(Some(discovery), None));
        assert!(!state.harvest_dirty());
        let paint = PaintEvidence::new(4, 100, 2, 3);
        assert!(state.set_harvest(None, Some(paint)));
        assert!(state.harvest_dirty());
    }
}
