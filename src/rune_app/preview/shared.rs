use std::collections::VecDeque;
use std::fmt::{Display, Formatter};
use std::sync::{Arc, Mutex, MutexGuard};

use rune::FrameOutcome;

use crate::rune_app::preview::frame::{MAX_PREVIEW_MEMORY_BYTES, PreviewFrame, PreviewFrameError};
use crate::rune_app::preview::state::{PreviewEvent, PreviewMode};

pub const DEFAULT_PREVIEW_QUEUE_FRAMES: usize = 2;

fn saturating_u64(value: usize) -> u64 {
    match u64::try_from(value) {
        Ok(value) => value,
        Err(_) => u64::MAX,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewError {
    Frame(PreviewFrameError),
    BudgetExceeded {
        required_bytes: usize,
        limit_bytes: usize,
    },
    QueueBudgetExceeded {
        requested_bytes: usize,
        limit_bytes: usize,
    },
    GpuBudgetExceeded {
        required_bytes: usize,
        limit_bytes: usize,
    },
    InvalidTransition {
        from: PreviewMode,
        event: PreviewEvent,
    },
    NoFrameAvailable,
    GpuFeatureUnavailable {
        feature: rune_gpu::Features,
        available: rune_gpu::Features,
    },
    ImmediateSizeTooSmall {
        available: u32,
        required: u32,
    },
    TextureDimensionTooSmall {
        available: u32,
        required: u32,
    },
    StorageBufferLimitTooSmall {
        available: u64,
        required: u64,
    },
    InvalidFrameDimensions {
        width: u32,
        height: u32,
    },
    DeviceLost,
    FrameTextureUnavailable,
    StatePoisoned,
    InvalidUploadRange {
        offset: usize,
        length: usize,
    },
}

impl Display for PreviewError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Frame(error) => write!(formatter, "preview frame rejected: {error}"),
            Self::BudgetExceeded {
                required_bytes,
                limit_bytes,
            } => write!(
                formatter,
                "preview memory budget exceeded: need {required_bytes} bytes, limit {limit_bytes} bytes"
            ),
            Self::QueueBudgetExceeded {
                requested_bytes,
                limit_bytes,
            } => write!(
                formatter,
                "preview frame queue budget exceeded: need {requested_bytes} bytes, limit {limit_bytes} bytes"
            ),
            Self::GpuBudgetExceeded {
                required_bytes,
                limit_bytes,
            } => write!(
                formatter,
                "preview GPU budget exceeded: need {required_bytes} bytes, limit {limit_bytes} bytes"
            ),
            Self::InvalidTransition { from, event } => {
                write!(
                    formatter,
                    "preview transition {event:?} is invalid from {from:?}"
                )
            }
            Self::NoFrameAvailable => {
                formatter.write_str("no preview frame is available for this operation")
            }
            Self::GpuFeatureUnavailable { feature, available } => write!(
                formatter,
                "preview GPU feature {feature:?} is unavailable; device reports {available:?}"
            ),
            Self::ImmediateSizeTooSmall {
                available,
                required,
            } => write!(
                formatter,
                "preview immediate payload requires {required} bytes; device limit is {available}"
            ),
            Self::TextureDimensionTooSmall {
                available,
                required,
            } => write!(
                formatter,
                "preview texture dimension requires {required} pixels; device limit is {available}"
            ),
            Self::StorageBufferLimitTooSmall {
                available,
                required,
            } => write!(
                formatter,
                "preview storage buffer requires {required} bytes; device limit is {available}"
            ),
            Self::InvalidFrameDimensions { width, height } => write!(
                formatter,
                "preview frame dimensions {width}x{height} are outside the preview texture bounds"
            ),
            Self::DeviceLost => formatter.write_str("preview GPU device was lost"),
            Self::FrameTextureUnavailable => {
                formatter.write_str("preview frame texture is unavailable for upload")
            }
            Self::StatePoisoned => formatter.write_str("preview state lock was poisoned"),
            Self::InvalidUploadRange { offset, length } => write!(
                formatter,
                "preview upload range {offset}+{length} is outside the frame payload"
            ),
        }
    }
}

impl std::error::Error for PreviewError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Frame(error) => Some(error),
            Self::BudgetExceeded { .. }
            | Self::QueueBudgetExceeded { .. }
            | Self::GpuBudgetExceeded { .. }
            | Self::InvalidTransition { .. }
            | Self::NoFrameAvailable
            | Self::GpuFeatureUnavailable { .. }
            | Self::ImmediateSizeTooSmall { .. }
            | Self::TextureDimensionTooSmall { .. }
            | Self::StorageBufferLimitTooSmall { .. }
            | Self::InvalidFrameDimensions { .. }
            | Self::DeviceLost
            | Self::FrameTextureUnavailable
            | Self::StatePoisoned
            | Self::InvalidUploadRange { .. } => None,
        }
    }
}

impl From<PreviewFrameError> for PreviewError {
    fn from(error: PreviewFrameError) -> Self {
        Self::Frame(error)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PaintEvidence {
    pub paint_generation: u64,
    pub sequence: u64,
    pub sensor_clock_us: u64,
    pub positive_count: u64,
    pub negative_count: u64,
    pub width: u32,
    pub height: u32,
    pub sensor_width: u32,
    pub sensor_height: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PreviewCounters {
    pub received_frames: u64,
    pub rejected_frames: u64,
    pub taken_frames: u64,
    pub dropped_frames: u64,
    pub dropped_bytes: u64,
    pub backlog_frames: usize,
    pub backlog_bytes: usize,
    pub max_backlog_frames: usize,
    pub uploaded_frames: u64,
    pub upload_failed_frames: u64,
    pub painted_frames: u64,
    pub presented_frames: u64,
    pub uploaded_sequence: u64,
    pub painted_sequence: u64,
    pub presented_sequence: u64,
    pub paint_generation: u64,
    pub encoded_frames: u64,
    pub encoded_drawn_frames: u64,
    pub platform_presented_frames: u64,
    pub last_platform_presented_seq: Option<u64>,
    pub last_platform_presented_at_available: bool,
    pub gpu_bytes: usize,
    pub gpu_peak_bytes: usize,
    pub error_events: u64,
    pub last_error: Option<PreviewError>,
    pub paint_evidence: Option<PaintEvidence>,
    pub presented_evidence: Option<PaintEvidence>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingPaint {
    generation: u64,
    evidence: PaintEvidence,
}

#[derive(Default)]
struct PaintState {
    pending: Option<PendingPaint>,
    acked_generation: u64,
}

struct PreviewSharedState {
    queue: VecDeque<Arc<PreviewFrame>>,
    queued_bytes: usize,
    max_frames: usize,
    max_bytes: usize,
    hidden: bool,
    display_active: bool,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    counters: PreviewCounters,
    paint: PaintState,
}

impl PreviewSharedState {
    fn refresh_backlog(&mut self) {
        self.counters.backlog_frames = self.queue.len();
        self.counters.backlog_bytes = self.queued_bytes;
        if self.queue.len() > self.counters.max_backlog_frames {
            self.counters.max_backlog_frames = self.queue.len();
        }
    }

    fn drop_queued(&mut self) {
        while let Some(frame) = self.queue.pop_front() {
            let bytes = frame.byte_len();
            self.counters.dropped_frames = self.counters.dropped_frames.saturating_add(1);
            self.counters.dropped_bytes = self
                .counters
                .dropped_bytes
                .saturating_add(saturating_u64(bytes));
        }
        self.queued_bytes = 0;
        self.refresh_backlog();
    }
}

pub struct PreviewShared {
    state: Mutex<PreviewSharedState>,
}

impl Default for PreviewShared {
    fn default() -> Self {
        Self::with_limits(DEFAULT_PREVIEW_QUEUE_FRAMES, MAX_PREVIEW_MEMORY_BYTES)
    }
}

impl PreviewShared {
    pub fn with_limits(max_frames: usize, max_bytes: usize) -> Self {
        Self {
            state: Mutex::new(PreviewSharedState {
                queue: VecDeque::new(),
                queued_bytes: 0,
                max_frames: max_frames.max(1),
                max_bytes,
                hidden: false,
                display_active: true,
                wake: None,
                counters: PreviewCounters::default(),
                paint: PaintState::default(),
            }),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, PreviewSharedState> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                let mut guard = poisoned.into_inner();
                guard.counters.error_events = guard.counters.error_events.saturating_add(1);
                guard.counters.last_error = Some(PreviewError::StatePoisoned);
                guard
            }
        }
    }

    pub fn install_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        let mut state = self.lock_state();
        if state.wake.is_none() {
            state.wake = Some(wake);
        }
    }

    pub fn submit_frame(&self, frame: Arc<PreviewFrame>) -> Result<u64, PreviewError> {
        let sequence = frame.sequence;
        let frame_bytes = frame.byte_len();
        let wake = {
            let mut state = self.lock_state();
            state.counters.received_frames = state.counters.received_frames.saturating_add(1);
            if frame_bytes > state.max_bytes {
                state.counters.rejected_frames = state.counters.rejected_frames.saturating_add(1);
                state.counters.error_events = state.counters.error_events.saturating_add(1);
                let error = PreviewError::QueueBudgetExceeded {
                    requested_bytes: frame_bytes,
                    limit_bytes: state.max_bytes,
                };
                state.counters.last_error = Some(error);
                return Err(error);
            }
            if state.hidden {
                state.counters.dropped_frames = state.counters.dropped_frames.saturating_add(1);
                state.counters.dropped_bytes = state
                    .counters
                    .dropped_bytes
                    .saturating_add(saturating_u64(frame_bytes));
                None
            } else {
                while state.queue.len() >= state.max_frames
                    || state.queued_bytes.saturating_add(frame_bytes) > state.max_bytes
                {
                    let Some(evicted) = state.queue.pop_front() else {
                        break;
                    };
                    let evicted_bytes = evicted.byte_len();
                    state.queued_bytes = state.queued_bytes.saturating_sub(evicted_bytes);
                    state.counters.dropped_frames = state.counters.dropped_frames.saturating_add(1);
                    state.counters.dropped_bytes = state
                        .counters
                        .dropped_bytes
                        .saturating_add(saturating_u64(evicted_bytes));
                }
                state.queued_bytes = state.queued_bytes.saturating_add(frame_bytes);
                state.queue.push_back(frame);
                state.refresh_backlog();
                if state.display_active && !state.hidden {
                    state.wake.clone()
                } else {
                    None
                }
            }
        };
        if let Some(wake) = wake {
            wake();
        }
        Ok(sequence)
    }

    pub fn take_latest_pending(&self) -> Option<Arc<PreviewFrame>> {
        let mut state = self.lock_state();
        let newest = state.queue.pop_back()?;
        state.counters.taken_frames = state.counters.taken_frames.saturating_add(1);
        while let Some(skipped) = state.queue.pop_front() {
            let bytes = skipped.byte_len();
            state.counters.dropped_frames = state.counters.dropped_frames.saturating_add(1);
            state.counters.dropped_bytes = state
                .counters
                .dropped_bytes
                .saturating_add(saturating_u64(bytes));
        }
        state.queued_bytes = 0;
        state.refresh_backlog();
        Some(newest)
    }

    pub fn set_hidden(&self, hidden: bool) {
        let mut state = self.lock_state();
        if state.hidden == hidden {
            return;
        }
        state.hidden = hidden;
        if hidden {
            state.drop_queued();
        }
    }

    pub fn set_display_active(&self, active: bool) {
        let mut state = self.lock_state();
        state.display_active = active;
    }

    pub fn has_pending_for_display(&self) -> bool {
        let state = self.lock_state();
        state.display_active && !state.hidden && !state.queue.is_empty()
    }

    pub fn begin_render_frame(&self) {
        let mut state = self.lock_state();
        state.paint.pending = None;
    }

    pub fn record_uploaded(&self, frame: &PreviewFrame, gpu_bytes: usize) {
        let mut state = self.lock_state();
        state.counters.uploaded_frames = state.counters.uploaded_frames.saturating_add(1);
        state.counters.uploaded_sequence = frame.sequence;
        state.counters.gpu_bytes = gpu_bytes;
        if gpu_bytes > state.counters.gpu_peak_bytes {
            state.counters.gpu_peak_bytes = gpu_bytes;
        }
    }

    pub fn record_upload_failure(&self, _frame: &PreviewFrame, error: PreviewError) {
        let mut state = self.lock_state();
        state.counters.upload_failed_frames = state.counters.upload_failed_frames.saturating_add(1);
        state.counters.error_events = state.counters.error_events.saturating_add(1);
        state.counters.last_error = Some(error);
    }

    pub fn record_paint(&self, frame: &PreviewFrame) -> PaintEvidence {
        let mut state = self.lock_state();
        let generation = state.counters.paint_generation.saturating_add(1);
        state.counters.paint_generation = generation;
        state.counters.painted_frames = state.counters.painted_frames.saturating_add(1);
        state.counters.painted_sequence = frame.sequence;
        let evidence = PaintEvidence {
            paint_generation: generation,
            sequence: frame.sequence,
            sensor_clock_us: frame.sensor_clock_us,
            positive_count: frame.positive_count,
            negative_count: frame.negative_count,
            width: frame.width,
            height: frame.height,
            sensor_width: frame.sensor_width,
            sensor_height: frame.sensor_height,
        };
        state.counters.paint_evidence = Some(evidence);
        state.paint.pending = Some(PendingPaint {
            generation,
            evidence,
        });
        evidence
    }

    pub fn confirm_frame_drawn(&self) -> bool {
        let mut state = self.lock_state();
        let Some(pending) = state.paint.pending.take() else {
            return false;
        };
        if pending.generation <= state.paint.acked_generation {
            return false;
        }
        state.paint.acked_generation = pending.generation;
        state.counters.presented_frames = state.counters.presented_frames.saturating_add(1);
        state.counters.presented_sequence = pending.evidence.sequence;
        state.counters.presented_evidence = Some(pending.evidence);
        true
    }

    pub fn record_encoded_frame(&self, encoded: &rune::FrameEncoded) {
        let mut state = self.lock_state();
        state.counters.encoded_frames = state.counters.encoded_frames.saturating_add(1);
        if matches!(encoded.outcome(), FrameOutcome::Drawn) {
            state.counters.encoded_drawn_frames =
                state.counters.encoded_drawn_frames.saturating_add(1);
        }
    }

    pub fn record_encoded_outcome(&self, outcome: FrameOutcome) {
        let mut state = self.lock_state();
        state.counters.encoded_frames = state.counters.encoded_frames.saturating_add(1);
        if matches!(outcome, FrameOutcome::Drawn) {
            state.counters.encoded_drawn_frames =
                state.counters.encoded_drawn_frames.saturating_add(1);
        }
    }

    pub fn record_frame_presented(&self, presented: &rune::FramePresented) {
        self.record_platform_presented(presented.seq(), presented.presented_at().is_some());
    }

    pub fn record_platform_presented(&self, sequence: u64, timestamp_available: bool) {
        let mut state = self.lock_state();
        state.counters.platform_presented_frames =
            state.counters.platform_presented_frames.saturating_add(1);
        state.counters.last_platform_presented_seq = Some(sequence);
        state.counters.last_platform_presented_at_available = timestamp_available;
    }

    pub fn update_gpu_bytes(&self, gpu_bytes: usize) {
        let mut state = self.lock_state();
        state.counters.gpu_bytes = gpu_bytes;
        if gpu_bytes > state.counters.gpu_peak_bytes {
            state.counters.gpu_peak_bytes = gpu_bytes;
        }
    }

    pub fn latch_error(&self, error: PreviewError) {
        let mut state = self.lock_state();
        state.counters.error_events = state.counters.error_events.saturating_add(1);
        state.counters.last_error = Some(error);
    }

    pub fn clear_error(&self) {
        let mut state = self.lock_state();
        state.counters.last_error = None;
    }

    pub fn counters(&self) -> PreviewCounters {
        self.lock_state().counters
    }

    pub fn last_error(&self) -> Option<PreviewError> {
        self.lock_state().counters.last_error
    }
}

#[derive(Clone)]
pub struct PreviewFrameSender {
    shared: Arc<PreviewShared>,
}

impl PreviewFrameSender {
    pub(crate) fn new(shared: Arc<PreviewShared>) -> Self {
        Self { shared }
    }

    pub fn submit(&self, frame: PreviewFrame) -> Result<u64, PreviewError> {
        self.submit_shared(Arc::new(frame))
    }

    pub fn submit_shared(&self, frame: Arc<PreviewFrame>) -> Result<u64, PreviewError> {
        self.shared.submit_frame(frame)
    }

    pub fn counters(&self) -> PreviewCounters {
        self.shared.counters()
    }

    pub fn last_error(&self) -> Option<PreviewError> {
        self.shared.last_error()
    }

    pub fn clear_error(&self) {
        self.shared.clear_error();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(sequence: u64, width: u32, height: u32) -> PreviewFrame {
        PreviewFrame::from_compact(
            sequence,
            sequence.saturating_mul(10),
            vec![1; (width * height) as usize],
            width,
            height,
            width,
            height,
        )
        .expect("shared preview frame fixture")
    }

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn sender_and_state_support_are_send_sync() {
        assert_send_sync::<PreviewFrameSender>();
        assert_send_sync::<Arc<PreviewShared>>();
        assert_send_sync::<PreviewFrame>();
    }

    #[test]
    fn bounded_latest_queue_reports_backlog_drops_and_bytes_truthfully() {
        let shared = Arc::new(PreviewShared::with_limits(2, MAX_PREVIEW_MEMORY_BYTES));
        let sender = PreviewFrameSender::new(Arc::clone(&shared));
        let first = frame(1, 4, 2);
        let second = frame(2, 4, 2);
        let third = frame(3, 4, 2);
        let first_bytes = first.byte_len();
        let second_bytes = second.byte_len();
        let third_bytes = third.byte_len();
        assert_eq!(sender.submit(first).expect("submit first"), 1);
        assert_eq!(sender.submit(second).expect("submit second"), 2);
        let counters = sender.counters();
        assert_eq!(counters.received_frames, 2);
        assert_eq!(counters.dropped_frames, 0);
        assert_eq!(counters.backlog_frames, 2);
        assert_eq!(counters.backlog_bytes, first_bytes + second_bytes);
        assert_eq!(counters.max_backlog_frames, 2);
        assert_eq!(sender.submit(third).expect("submit third"), 3);
        let counters = sender.counters();
        assert_eq!(counters.received_frames, 3);
        assert_eq!(counters.dropped_frames, 1);
        assert_eq!(counters.dropped_bytes, first_bytes as u64);
        assert_eq!(counters.backlog_frames, 2);
        assert_eq!(counters.backlog_bytes, second_bytes + third_bytes);
        assert!(counters.backlog_bytes <= MAX_PREVIEW_MEMORY_BYTES);
        let newest = shared.take_latest_pending().expect("latest pending frame");
        assert_eq!(newest.sequence, 3);
        let counters = sender.counters();
        assert_eq!(counters.taken_frames, 1);
        assert_eq!(counters.dropped_frames, 2);
        assert_eq!(counters.dropped_bytes, (first_bytes + second_bytes) as u64);
        assert_eq!(counters.backlog_frames, 0);
        assert_eq!(counters.backlog_bytes, 0);
        assert!(shared.take_latest_pending().is_none());
    }

    #[test]
    fn queue_budget_rejects_oversized_frames_and_preserves_accounting() {
        let shared = PreviewShared::with_limits(4, 8);
        let sender = PreviewFrameSender::new(Arc::new(shared));
        let oversized = frame(1, 3, 3);
        assert_eq!(oversized.byte_len(), 9);
        assert!(matches!(
            sender.submit(oversized),
            Err(PreviewError::QueueBudgetExceeded {
                requested_bytes: 9,
                limit_bytes: 8
            })
        ));
        let counters = sender.counters();
        assert_eq!(counters.received_frames, 1);
        assert_eq!(counters.rejected_frames, 1);
        assert_eq!(counters.dropped_frames, 0);
        assert_eq!(counters.backlog_frames, 0);
        assert_eq!(counters.error_events, 1);
        assert!(matches!(
            counters.last_error,
            Some(PreviewError::QueueBudgetExceeded { .. })
        ));
        assert_eq!(sender.submit(frame(2, 4, 2)).expect("submit fits"), 2);
        assert_eq!(sender.submit(frame(3, 4, 2)).expect("submit fits"), 3);
        let counters = sender.counters();
        assert_eq!(counters.received_frames, 3);
        assert_eq!(counters.rejected_frames, 1);
        assert_eq!(counters.dropped_frames, 1);
        assert_eq!(counters.dropped_bytes, 8);
        assert_eq!(counters.backlog_frames, 1);
        assert_eq!(counters.backlog_bytes, 8);
        sender.clear_error();
        assert!(sender.last_error().is_none());
    }

    #[test]
    fn hidden_queue_drops_new_and_queued_frames_without_waking() {
        let shared = Arc::new(PreviewShared::with_limits(2, MAX_PREVIEW_MEMORY_BYTES));
        let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let wake_counter = Arc::clone(&wakes);
        shared.install_wake(Arc::new(move || {
            wake_counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        let sender = PreviewFrameSender::new(Arc::clone(&shared));
        sender.submit(frame(1, 2, 2)).expect("submit visible frame");
        assert_eq!(wakes.load(std::sync::atomic::Ordering::SeqCst), 1);
        shared.set_hidden(true);
        assert_eq!(sender.counters().backlog_frames, 0);
        assert_eq!(sender.counters().dropped_frames, 1);
        assert_eq!(sender.counters().dropped_bytes, 4);
        sender.submit(frame(2, 2, 2)).expect("hidden frame dropped");
        let counters = sender.counters();
        assert_eq!(counters.received_frames, 2);
        assert_eq!(counters.dropped_frames, 2);
        assert_eq!(counters.dropped_bytes, 8);
        assert_eq!(counters.backlog_frames, 0);
        assert_eq!(counters.backlog_bytes, 0);
        assert_eq!(wakes.load(std::sync::atomic::Ordering::SeqCst), 1);
        shared.set_hidden(false);
        sender.submit(frame(3, 2, 2)).expect("submit after show");
        assert_eq!(wakes.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(sender.counters().backlog_frames, 1);
    }

    #[test]
    fn paused_or_frozen_submissions_queue_without_waking_until_active() {
        let shared = Arc::new(PreviewShared::with_limits(2, MAX_PREVIEW_MEMORY_BYTES));
        let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let wake_counter = Arc::clone(&wakes);
        shared.install_wake(Arc::new(move || {
            wake_counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        let sender = PreviewFrameSender::new(Arc::clone(&shared));
        shared.set_display_active(false);
        sender.submit(frame(1, 2, 2)).expect("submit paused frame");
        sender.submit(frame(2, 2, 2)).expect("submit paused frame");
        assert_eq!(wakes.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(sender.counters().backlog_frames, 2);
        assert_eq!(sender.counters().dropped_frames, 0);
        assert!(!shared.has_pending_for_display());
        shared.set_display_active(true);
        assert!(shared.has_pending_for_display());
        sender.submit(frame(3, 2, 2)).expect("submit active frame");
        assert_eq!(wakes.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(sender.counters().dropped_frames, 1);
        assert_eq!(shared.take_latest_pending().expect("newest").sequence, 3);
        assert!(!shared.has_pending_for_display());
    }

    #[test]
    fn presented_ack_waits_for_drawn_frame_after_actual_paint() {
        let shared = Arc::new(PreviewShared::with_limits(2, MAX_PREVIEW_MEMORY_BYTES));
        let sender = PreviewFrameSender::new(Arc::clone(&shared));
        assert_eq!(sender.counters().presented_frames, 0);
        let frame_one = frame(10, 2, 2);
        let frame_two = frame(11, 2, 2);
        shared.record_uploaded(&frame_one, 64);
        shared.begin_render_frame();
        let evidence = shared.record_paint(&frame_one);
        assert_eq!(evidence.sequence, 10);
        let counters = shared.counters();
        assert_eq!(counters.painted_sequence, 10);
        assert_eq!(counters.presented_sequence, 0);
        assert_eq!(counters.painted_frames, 1);
        assert_eq!(counters.presented_frames, 0);
        assert!(counters.paint_evidence.is_some());
        assert!(counters.presented_evidence.is_none());
        assert!(shared.confirm_frame_drawn());
        let counters = shared.counters();
        assert_eq!(counters.presented_sequence, 10);
        assert_eq!(counters.presented_frames, 1);
        assert_eq!(
            counters
                .presented_evidence
                .map(|evidence| evidence.sequence),
            Some(10)
        );
        assert!(!shared.confirm_frame_drawn());
        shared.begin_render_frame();
        assert!(!shared.confirm_frame_drawn());
        assert_eq!(shared.counters().presented_sequence, 10);
        shared.begin_render_frame();
        shared.record_paint(&frame_two);
        assert_eq!(shared.counters().presented_sequence, 10);
        shared.begin_render_frame();
        assert!(!shared.confirm_frame_drawn());
        assert_eq!(shared.counters().presented_sequence, 10);
        shared.record_paint(&frame_two);
        assert!(shared.confirm_frame_drawn());
        let counters = shared.counters();
        assert_eq!(counters.painted_sequence, 11);
        assert_eq!(counters.presented_sequence, 11);
        assert_eq!(counters.presented_frames, 2);
        assert_eq!(counters.paint_generation, 3);
    }

    #[test]
    fn platform_frame_hooks_record_encoded_and_presented_evidence() {
        let shared = PreviewShared::with_limits(2, MAX_PREVIEW_MEMORY_BYTES);
        shared.record_encoded_outcome(FrameOutcome::Drawn);
        shared.record_encoded_outcome(FrameOutcome::Unchanged);
        shared.record_encoded_outcome(FrameOutcome::Skipped);
        shared.record_platform_presented(7, true);
        let counters = shared.counters();
        assert_eq!(counters.encoded_frames, 3);
        assert_eq!(counters.encoded_drawn_frames, 1);
        assert_eq!(counters.platform_presented_frames, 1);
        assert_eq!(counters.last_platform_presented_seq, Some(7));
        assert!(counters.last_platform_presented_at_available);
        shared.record_platform_presented(8, false);
        let counters = shared.counters();
        assert_eq!(counters.platform_presented_frames, 2);
        assert_eq!(counters.last_platform_presented_seq, Some(8));
        assert!(!counters.last_platform_presented_at_available);
    }

    #[test]
    fn concurrent_worker_submissions_stay_bounded_and_accounted() {
        let shared = Arc::new(PreviewShared::with_limits(2, 1024));
        let sender = PreviewFrameSender::new(Arc::clone(&shared));
        let worker_sender = sender.clone();
        let worker = std::thread::spawn(move || {
            for sequence in 1..=64 {
                worker_sender
                    .submit(frame(sequence, 4, 4))
                    .expect("bounded worker submit");
            }
        });
        let mut taken = 0_u64;
        for _ in 0..256 {
            if shared.take_latest_pending().is_some() {
                taken += 1;
                assert!(shared.counters().backlog_frames <= 2);
                assert!(shared.counters().backlog_bytes <= 1024);
            }
            std::thread::yield_now();
        }
        worker.join().expect("worker join");
        while let Some(remaining) = shared.take_latest_pending() {
            drop(remaining);
            taken += 1;
        }
        let counters = shared.counters();
        assert_eq!(counters.received_frames, 64);
        assert_eq!(counters.rejected_frames, 0);
        assert_eq!(counters.dropped_frames + counters.taken_frames, 64);
        assert_eq!(counters.taken_frames, taken);
        assert_eq!(counters.backlog_frames, 0);
        assert_eq!(counters.backlog_bytes, 0);
        assert!(counters.max_backlog_frames <= 2);
    }
}
