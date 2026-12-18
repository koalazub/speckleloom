use std::time::Duration;

use super::time::ReplayTime;

pub const DIAGNOSTICS_MIN_INTERVAL: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticsPriority {
    Coalesced,
    Forced,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiagnosticsTicket {
    pub forced: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingDiagnostics {
    forced: bool,
    due_at: ReplayTime,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiagnosticsCounters {
    pub requested: u64,
    pub published: u64,
    pub coalesced: u64,
    pub forced: u64,
}

impl DiagnosticsCounters {
    pub fn render(&self) -> String {
        format!(
            "diagnostics_requested={} diagnostics_published={} diagnostics_coalesced={} diagnostics_forced={}",
            self.requested, self.published, self.coalesced, self.forced
        )
    }
}

#[derive(Debug, Default)]
pub struct DiagnosticsScheduler {
    pending: Option<PendingDiagnostics>,
    last_published: Option<ReplayTime>,
    counters: DiagnosticsCounters,
}

impl DiagnosticsScheduler {
    fn open_at(&self, now: ReplayTime) -> ReplayTime {
        match self.last_published {
            Some(previous) => match previous.checked_add(DIAGNOSTICS_MIN_INTERVAL) {
                Some(deadline) => deadline.max(now),
                None => now,
            },
            None => now,
        }
    }

    pub fn request(&mut self, now: ReplayTime, priority: DiagnosticsPriority) {
        self.counters.requested = self.counters.requested.saturating_add(1);
        let forced = priority == DiagnosticsPriority::Forced;
        match &mut self.pending {
            Some(pending) => {
                self.counters.coalesced = self.counters.coalesced.saturating_add(1);
                if forced {
                    pending.forced = true;
                    pending.due_at = now;
                }
            }
            None => {
                self.pending = Some(PendingDiagnostics {
                    forced,
                    due_at: if forced { now } else { self.open_at(now) },
                });
            }
        }
    }

    pub fn take(&mut self, now: ReplayTime) -> Option<DiagnosticsTicket> {
        let pending = self.pending?;
        if now < pending.due_at {
            return None;
        }
        self.pending = None;
        Some(DiagnosticsTicket {
            forced: pending.forced,
        })
    }

    pub fn complete(&mut self, now: ReplayTime, ticket: DiagnosticsTicket) {
        self.counters.published = self.counters.published.saturating_add(1);
        if ticket.forced {
            self.counters.forced = self.counters.forced.saturating_add(1);
        }
        self.last_published = Some(now);
    }

    pub fn flush(&mut self, now: ReplayTime) {
        if let Some(pending) = &mut self.pending {
            pending.due_at = now;
        }
    }

    pub fn pending_deadline(&self) -> Option<ReplayTime> {
        self.pending.map(|pending| pending.due_at)
    }

    pub fn counters(&self) -> DiagnosticsCounters {
        self.counters
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WakeCounters {
    pub immediate_rounds: u64,
    pub timed_waits: u64,
    pub idle_waits: u64,
    pub control_events: u64,
    pub deadline_wakes: u64,
    pub frames_emitted: u64,
}

impl WakeCounters {
    pub fn render(&self) -> String {
        format!(
            "immediate_rounds={} timed_waits={} idle_waits={} control_events={} deadline_wakes={} frames_emitted={}",
            self.immediate_rounds,
            self.timed_waits,
            self.idle_waits,
            self.control_events,
            self.deadline_wakes,
            self.frames_emitted
        )
    }

    pub fn note_immediate_round(&mut self) {
        self.immediate_rounds = self.immediate_rounds.saturating_add(1);
    }

    pub fn note_timed_wait(&mut self) {
        self.timed_waits = self.timed_waits.saturating_add(1);
    }

    pub fn note_idle_wait(&mut self) {
        self.idle_waits = self.idle_waits.saturating_add(1);
    }

    pub fn note_control_event(&mut self) {
        self.control_events = self.control_events.saturating_add(1);
    }

    pub fn note_deadline_wake(&mut self) {
        self.deadline_wakes = self.deadline_wakes.saturating_add(1);
    }

    pub fn note_frame_emitted(&mut self) {
        self.frames_emitted = self.frames_emitted.saturating_add(1);
    }
}
