use std::collections::VecDeque;
use std::time::Duration;

use crate::category::FailureCategory;
use crate::queue::QueueLifecycle;
use crate::time::MonoTime;

pub const OUTPUT_CONTROL_LIMIT: usize = 32;
pub const DIAGNOSTICS_MIN_INTERVAL: Duration = Duration::from_millis(150);
pub const CLEANUP_BUDGET: Duration = Duration::from_secs(4);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutputPublishError {
    Closed,
    ControlQueueFull,
    Protocol(capture_protocol_core::ProtocolError),
}

impl std::fmt::Display for OutputPublishError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed => formatter.write_str("worker output is closed"),
            Self::ControlQueueFull => formatter.write_str("worker output control queue is full"),
            Self::Protocol(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for OutputPublishError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Protocol(error) => Some(error),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticsPriority {
    Coalesced,
    Forced,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiagnosticsTicket {
    pub generation: u64,
    pub forced: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiagnosticsScheduled {
    pub due_at: MonoTime,
    pub forced: bool,
}

struct PendingDiagnostics {
    forced: bool,
    due_at: MonoTime,
}

enum DiagnosticsSchedule {
    Idle,
    Pending(PendingDiagnostics),
    InFlight {
        generation: u64,
        pending: Option<PendingDiagnostics>,
    },
}

pub struct DiagnosticsCoalescerCore {
    schedule: DiagnosticsSchedule,
    requested_generation: u64,
    last_published: Option<MonoTime>,
    counters: DiagnosticsCounters,
}

impl Default for DiagnosticsCoalescerCore {
    fn default() -> Self {
        Self {
            schedule: DiagnosticsSchedule::Idle,
            requested_generation: 0,
            last_published: None,
            counters: DiagnosticsCounters::default(),
        }
    }
}

impl DiagnosticsCoalescerCore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn request(&mut self, now: MonoTime, priority: DiagnosticsPriority) {
        self.requested_generation = self.requested_generation.saturating_add(1);
        self.counters.requested = self.counters.requested.saturating_add(1);
        let forced = priority == DiagnosticsPriority::Forced;
        match &mut self.schedule {
            DiagnosticsSchedule::Idle => {
                self.schedule = DiagnosticsSchedule::Pending(PendingDiagnostics {
                    forced,
                    due_at: if forced { now } else { self.open_at(now) },
                });
            }
            DiagnosticsSchedule::Pending(pending) => {
                self.counters.coalesced = self.counters.coalesced.saturating_add(1);
                if forced {
                    pending.forced = true;
                    pending.due_at = now;
                }
            }
            DiagnosticsSchedule::InFlight {
                generation,
                pending,
            } => {
                let generation = *generation;
                match pending {
                    Some(pending) => {
                        self.counters.coalesced = self.counters.coalesced.saturating_add(1);
                        if forced {
                            pending.forced = true;
                            pending.due_at = now;
                        }
                    }
                    None => {
                        self.schedule = DiagnosticsSchedule::InFlight {
                            generation,
                            pending: Some(PendingDiagnostics {
                                forced,
                                due_at: now,
                            }),
                        };
                    }
                }
            }
        }
    }

    fn open_at(&self, now: MonoTime) -> MonoTime {
        self.last_published.map_or(now, |previous| {
            match previous.checked_add_duration(DIAGNOSTICS_MIN_INTERVAL) {
                Some(deadline) => deadline.max(now),
                None => now,
            }
        })
    }

    pub fn take(&mut self, now: MonoTime) -> Option<DiagnosticsTicket> {
        let DiagnosticsSchedule::Pending(pending) = &self.schedule else {
            return None;
        };
        if now < pending.due_at {
            return None;
        }
        let ticket = DiagnosticsTicket {
            generation: self.requested_generation,
            forced: pending.forced,
        };
        self.schedule = DiagnosticsSchedule::InFlight {
            generation: ticket.generation,
            pending: None,
        };
        Some(ticket)
    }

    pub fn complete(&mut self, now: MonoTime, ticket: DiagnosticsTicket) {
        let DiagnosticsSchedule::InFlight {
            generation,
            pending,
        } = std::mem::replace(&mut self.schedule, DiagnosticsSchedule::Idle)
        else {
            return;
        };
        if generation != ticket.generation {
            return;
        }
        self.counters.published = self.counters.published.saturating_add(1);
        if ticket.forced {
            self.counters.forced = self.counters.forced.saturating_add(1);
        }
        self.last_published = Some(now);
        self.schedule = match pending {
            Some(mut pending) => {
                if !pending.forced {
                    pending.due_at = self.open_at(now);
                }
                DiagnosticsSchedule::Pending(pending)
            }
            None => DiagnosticsSchedule::Idle,
        };
    }

    pub fn next_deadline(&self, now: MonoTime) -> Option<MonoTime> {
        let due_at = match &self.schedule {
            DiagnosticsSchedule::Idle => None,
            DiagnosticsSchedule::Pending(pending) => Some(pending.due_at),
            DiagnosticsSchedule::InFlight { pending, .. } => {
                pending.as_ref().map(|pending| pending.due_at)
            }
        }?;
        (due_at > now).then_some(due_at)
    }

    pub fn scheduled(&self) -> Option<DiagnosticsScheduled> {
        match &self.schedule {
            DiagnosticsSchedule::Idle => None,
            DiagnosticsSchedule::Pending(pending) => Some(DiagnosticsScheduled {
                due_at: pending.due_at,
                forced: pending.forced,
            }),
            DiagnosticsSchedule::InFlight { pending, .. } => {
                pending.as_ref().map(|pending| DiagnosticsScheduled {
                    due_at: pending.due_at,
                    forced: pending.forced,
                })
            }
        }
    }

    pub fn flush(&mut self, now: MonoTime) {
        match &mut self.schedule {
            DiagnosticsSchedule::Pending(pending) => pending.due_at = now,
            DiagnosticsSchedule::InFlight {
                pending: Some(pending),
                ..
            } => pending.due_at = now,
            DiagnosticsSchedule::Idle | DiagnosticsSchedule::InFlight { pending: None, .. } => {}
        }
    }

    pub fn clear(&mut self) {
        self.schedule = DiagnosticsSchedule::Idle;
    }

    pub fn counters(&self) -> DiagnosticsCounters {
        self.counters
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutputFailure {
    Write {
        detail: String,
    },
    Report {
        category: FailureCategory,
        message: String,
        reason: String,
    },
}

impl OutputFailure {
    pub fn message(&self) -> String {
        match self {
            Self::Write { detail } => format!("native protocol output failed: {detail}"),
            Self::Report {
                category,
                message,
                reason,
            } => format!(
                "native protocol output failed: could not publish {category} error because {reason}; undelivered error: {message}"
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputLimits {
    pub control_limit: usize,
    pub diagnostics_min_interval: Duration,
    pub cleanup_budget: Duration,
}

impl Default for OutputLimits {
    fn default() -> Self {
        Self {
            control_limit: OUTPUT_CONTROL_LIMIT,
            diagnostics_min_interval: DIAGNOSTICS_MIN_INTERVAL,
            cleanup_budget: CLEANUP_BUDGET,
        }
    }
}

pub enum OutputItem {
    Packet(Vec<u8>),
    Diagnostics(DiagnosticsTicket),
}

enum FailurePublication {
    None,
    Pending(Vec<u8>),
    Reported,
}

pub struct OutputBusCore {
    critical: VecDeque<Vec<u8>>,
    recording_failure: FailurePublication,
    diagnostics: DiagnosticsCoalescerCore,
    frame: Option<Vec<u8>>,
    piezo: Option<Vec<u8>>,
    terminal: Option<Vec<u8>>,
    output_failure: Option<OutputFailure>,
    drain_deadline: Option<MonoTime>,
    lifecycle: QueueLifecycle,
    limits: OutputLimits,
}

impl Default for OutputBusCore {
    fn default() -> Self {
        Self::new(OutputLimits::default())
    }
}

impl OutputBusCore {
    pub fn new(limits: OutputLimits) -> Self {
        Self {
            critical: VecDeque::new(),
            recording_failure: FailurePublication::None,
            diagnostics: DiagnosticsCoalescerCore::new(),
            frame: None,
            piezo: None,
            terminal: None,
            output_failure: None,
            drain_deadline: None,
            lifecycle: QueueLifecycle::Open,
            limits,
        }
    }

    pub fn lifecycle(&self) -> QueueLifecycle {
        self.lifecycle
    }

    pub fn fail_output(&mut self, failure: OutputFailure) {
        if self.output_failure.is_none() {
            self.output_failure = Some(failure);
        }
        self.lifecycle = QueueLifecycle::Closed;
    }

    pub fn output_failure(&self) -> Option<&OutputFailure> {
        self.output_failure.as_ref()
    }

    pub fn output_error(&self) -> Option<String> {
        self.output_failure.as_ref().map(OutputFailure::message)
    }

    pub fn clear_frame(&mut self) {
        self.frame = None;
    }

    pub fn publish_recording_failure(
        &mut self,
        category: FailureCategory,
        message: &str,
        now: MonoTime,
    ) -> Result<(), OutputPublishError> {
        if self.lifecycle == QueueLifecycle::Closed {
            return Err(OutputPublishError::Closed);
        }
        if matches!(self.recording_failure, FailurePublication::None) {
            let bounded = message.chars().take(512).collect::<String>();
            let packet = capture_protocol_core::encode_session_error(category.as_str(), &bounded)
                .map_err(OutputPublishError::Protocol)?;
            self.recording_failure = FailurePublication::Pending(packet);
            self.diagnostics.request(now, DiagnosticsPriority::Forced);
        }
        Ok(())
    }

    pub fn publish_critical(&mut self, packet: Vec<u8>) -> Result<(), OutputPublishError> {
        if self.lifecycle == QueueLifecycle::Closed {
            return Err(OutputPublishError::Closed);
        }
        if self.critical.len() >= self.limits.control_limit {
            return Err(OutputPublishError::ControlQueueFull);
        }
        self.critical.push_back(packet);
        Ok(())
    }

    pub fn publish_error(&mut self, category: FailureCategory, message: &str, now: MonoTime) {
        let bounded = message.chars().take(512).collect::<String>();
        let result = capture_protocol_core::encode_session_error(category.as_str(), &bounded)
            .map_err(OutputPublishError::Protocol)
            .and_then(|packet| self.publish_critical(packet));
        match result {
            Ok(()) => self.diagnostics.request(now, DiagnosticsPriority::Forced),
            Err(reason) => self.fail_output(OutputFailure::Report {
                category,
                message: bounded,
                reason: reason.to_string(),
            }),
        }
    }

    pub fn publish_terminal(
        &mut self,
        packet: Vec<u8>,
        now: MonoTime,
    ) -> Result<(), OutputPublishError> {
        if self.lifecycle == QueueLifecycle::Closed {
            return Err(OutputPublishError::Closed);
        }
        self.frame = None;
        self.piezo = None;
        self.diagnostics.clear();
        self.terminal = Some(packet);
        self.lifecycle = QueueLifecycle::Closed;
        self.drain_deadline = Some(now.saturating_add_duration(self.limits.cleanup_budget));
        Ok(())
    }

    pub fn request_diagnostics(&mut self, now: MonoTime) {
        self.request_diagnostics_with(now, DiagnosticsPriority::Coalesced);
    }

    pub fn force_diagnostics(&mut self, now: MonoTime) {
        self.request_diagnostics_with(now, DiagnosticsPriority::Forced);
    }

    fn request_diagnostics_with(&mut self, now: MonoTime, priority: DiagnosticsPriority) {
        if self.lifecycle == QueueLifecycle::Closed {
            return;
        }
        self.diagnostics.request(now, priority);
    }

    pub fn complete_diagnostics(&mut self, now: MonoTime, ticket: DiagnosticsTicket) {
        self.diagnostics.complete(now, ticket);
    }

    pub fn diagnostics_counters(&self) -> DiagnosticsCounters {
        self.diagnostics.counters()
    }

    pub fn publish_frame(&mut self, packet: Vec<u8>) -> bool {
        if self.lifecycle == QueueLifecycle::Closed {
            return false;
        }
        self.frame.replace(packet).is_some()
    }

    pub fn publish_piezo(&mut self, packet: Vec<u8>) -> bool {
        if self.lifecycle == QueueLifecycle::Closed {
            return false;
        }
        self.piezo.replace(packet).is_some()
    }

    pub fn close(&mut self, now: MonoTime) {
        self.lifecycle = QueueLifecycle::Closed;
        if self.drain_deadline.is_none() {
            self.drain_deadline = Some(now.saturating_add_duration(self.limits.cleanup_budget));
        }
    }

    pub fn write_deadline(&self, initial: MonoTime) -> MonoTime {
        self.drain_deadline
            .map_or(initial, |deadline| initial.min(deadline))
    }

    pub fn next_item(&mut self, now: MonoTime) -> Option<OutputItem> {
        if let FailurePublication::Pending(packet) = &self.recording_failure {
            let packet = packet.clone();
            self.recording_failure = FailurePublication::Reported;
            return Some(OutputItem::Packet(packet));
        }
        if let Some(packet) = self.critical.pop_front() {
            return Some(OutputItem::Packet(packet));
        }
        if let Some(packet) = self.terminal.take() {
            return Some(OutputItem::Packet(packet));
        }
        if let Some(packet) = self.frame.take() {
            return Some(OutputItem::Packet(packet));
        }
        if let Some(packet) = self.piezo.take() {
            return Some(OutputItem::Packet(packet));
        }
        if self.lifecycle == QueueLifecycle::Closed {
            self.diagnostics.flush(now);
        }
        if let Some(ticket) = self.diagnostics.take(now) {
            return Some(OutputItem::Diagnostics(ticket));
        }
        None
    }

    pub fn next_deadline(&self, now: MonoTime) -> Option<MonoTime> {
        self.diagnostics.next_deadline(now)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DiagnosticsCoalescerCore, DiagnosticsPriority, DiagnosticsScheduled, OUTPUT_CONTROL_LIMIT,
        OutputBusCore, OutputFailure,
    };
    use crate::category::FailureCategory;
    use crate::time::MonoTime;

    #[test]
    fn coalescer_flushes_forced_and_publishes_interval_bound() {
        let mut coalescer = DiagnosticsCoalescerCore::default();
        let start = MonoTime::ZERO;
        coalescer.request(start, DiagnosticsPriority::Coalesced);
        let initial = coalescer.take(start).expect("initial publication");
        assert!(!initial.forced);
        coalescer.complete(start, initial);
        let early = start + std::time::Duration::from_millis(20);
        coalescer.request(early, DiagnosticsPriority::Coalesced);
        assert!(coalescer.take(early).is_none());
        coalescer.request(early, DiagnosticsPriority::Forced);
        let forced = coalescer.take(early).expect("forced publication");
        assert!(forced.forced);
        coalescer.complete(early, forced);
        let counters = coalescer.counters();
        assert_eq!(counters.published, 2);
        assert_eq!(counters.coalesced, 1);
        assert_eq!(counters.forced, 1);
    }

    #[test]
    fn coalescer_bounds_repeated_high_rate_requests() {
        let mut coalescer = DiagnosticsCoalescerCore::default();
        let start = MonoTime::ZERO;
        let mut clock = start;
        let mut publications = 0_u64;
        for frame in 0..600_u64 {
            coalescer.request(clock, DiagnosticsPriority::Coalesced);
            while let Some(ticket) = coalescer.take(clock) {
                coalescer.complete(clock, ticket);
                publications += 1;
            }
            clock = start + std::time::Duration::from_millis(frame * 8 + 1);
        }
        assert!((20..=40).contains(&publications), "{publications}");
        let counters = coalescer.counters();
        assert_eq!(counters.requested, 600);
        assert_eq!(counters.published, publications);
        assert!(counters.coalesced > 500);
    }

    #[test]
    fn coalescer_coalesces_in_flight_requests_into_one_successor(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut coalescer = DiagnosticsCoalescerCore::new();
        let start = MonoTime::ZERO;
        coalescer.request(start, DiagnosticsPriority::Coalesced);
        let initial = coalescer
            .take(start)
            .ok_or_else(|| std::io::Error::other("initial publication was not due"))?;
        let during = start + std::time::Duration::from_millis(1);
        for _ in 0..64 {
            coalescer.request(during, DiagnosticsPriority::Coalesced);
        }
        assert_eq!(
            coalescer.scheduled(),
            Some(DiagnosticsScheduled {
                due_at: during,
                forced: false,
            })
        );
        coalescer.complete(during, initial);
        assert!(coalescer.take(during).is_none());
        let after_interval = during + super::DIAGNOSTICS_MIN_INTERVAL;
        assert_eq!(
            coalescer.scheduled(),
            Some(DiagnosticsScheduled {
                due_at: after_interval,
                forced: false,
            })
        );
        assert_eq!(coalescer.next_deadline(during), Some(after_interval));
        let successor = coalescer
            .take(after_interval)
            .ok_or_else(|| std::io::Error::other("coalesced successor request was lost"))?;
        assert!(!successor.forced);
        coalescer.complete(after_interval, successor);
        assert!(coalescer.take(after_interval).is_none());
        let counters = coalescer.counters();
        assert_eq!(counters.requested, 65);
        assert_eq!(counters.published, 2);
        assert_eq!(counters.coalesced, 63);
        assert_eq!(counters.forced, 0);
        Ok(())
    }

    #[test]
    fn output_bus_preserves_control_limit_and_drains_terminal_before_frame() {
        let mut bus = OutputBusCore::default();
        for _ in 0..OUTPUT_CONTROL_LIMIT {
            bus.publish_critical(vec![1]).unwrap();
        }
        bus.publish_error(
            FailureCategory::Visualization,
            "rerun stopped",
            MonoTime::ZERO,
        );
        assert!(matches!(
            bus.output_failure(),
            Some(OutputFailure::Report { .. })
        ));
        assert_eq!(bus.lifecycle(), crate::queue::QueueLifecycle::Closed);
        let mut bus = OutputBusCore::default();
        bus.publish_frame(vec![2]);
        bus.publish_terminal(vec![3], MonoTime::ZERO).unwrap();
        assert!(!bus.publish_frame(vec![4]));
        assert_eq!(bus.output_error(), None);
    }
}
