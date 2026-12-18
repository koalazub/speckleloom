use std::collections::VecDeque;
use std::fmt::{Display, Formatter};
use std::path::{Path, PathBuf};

use capture_protocol_core::ProtocolError;
use capture_protocol_core::wire;
use flatbuffers::FlatBufferBuilder;

pub const MAX_PENDING_REPLAY_REQUESTS: usize = 16;
const SENSOR_TIME_END_EXCLUSIVE_MAX: u128 = 1_u128 << 64;
const RANGE_END_HIGH_MAX: u64 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ReplayRequestId(u64);

impl ReplayRequestId {
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    pub const fn raw(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayOutcome {
    Applied,
    Rejected,
    Exported,
    ExportFailed,
    ExportCancelled,
}

impl ReplayOutcome {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::Rejected => "rejected",
            Self::Exported => "exported",
            Self::ExportFailed => "export_failed",
            Self::ExportCancelled => "export_cancelled",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayClipProgress {
    pub input_events: u64,
    pub input_triggers: u64,
    pub selected_events: u64,
    pub selected_triggers: u64,
    pub decoded_sensor_bytes: u64,
    pub output_payload_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplaySupervisorEventKind {
    Progress(ReplayClipProgress),
    Result {
        outcome: ReplayOutcome,
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplaySupervisorEvent {
    pub generation: u64,
    pub request_id: u64,
    pub kind: ReplaySupervisorEventKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayClipExportMode {
    OriginalEvents,
    FilteredDerived,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ReplayAnalysisOperation {
    SetPlayback {
        playing: bool,
    },
    Seek {
        sensor_time_us: u64,
        reset_temporal_state: bool,
    },
    SetRate {
        rate: f64,
    },
    SetInPoint {
        sensor_time_us: u64,
    },
    SetOutPoint {
        end_us_exclusive: u128,
    },
    SetRange {
        start_us: u64,
        end_us_exclusive: u128,
    },
    SetPlaybackLoop {
        enabled: bool,
    },
    SetBypass {
        bypassed: bool,
        preserve_original_events: bool,
        reset_temporal_state: bool,
    },
    ResetFilters {
        preserve_original_events: bool,
        reset_temporal_state: bool,
    },
    ExportClip {
        start_us: u64,
        end_us_exclusive: u128,
        output_path: String,
        mode: ReplayClipExportMode,
        source_generation: u64,
    },
    RelocateSource {
        path: PathBuf,
    },
}

#[derive(Debug)]
pub enum ReplayAnalysisError {
    InvalidGeneration,
    GenerationRequestZero,
    NotReady {
        expected: Option<u64>,
        observed: u64,
    },
    MissingSourcePath,
    InvalidSourcePath,
    QueueFull,
    UnknownRequest,
    InvalidRange,
    SensorTimeBoundary,
    RelocatedPathMismatch,
    InvalidPlaybackRate {
        source: event_filters::PlaybackRateError,
    },
    Encoding {
        source: ProtocolError,
    },
}

impl Display for ReplayAnalysisError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidGeneration => formatter.write_str("replay generation must be nonzero"),
            Self::GenerationRequestZero => {
                formatter.write_str("replay generation and request id must be nonzero")
            }
            Self::NotReady { expected, observed } => {
                write!(
                    formatter,
                    "replay ready generation {expected:?} does not match requested generation {observed}"
                )
            }
            Self::MissingSourcePath => formatter.write_str("replay source path is not set"),
            Self::InvalidSourcePath => formatter.write_str("replay source path is invalid"),
            Self::QueueFull => formatter.write_str("replay request queue is full"),
            Self::UnknownRequest => formatter.write_str("replay request is not pending"),
            Self::InvalidRange => formatter.write_str("replay sensor-time range is invalid"),
            Self::SensorTimeBoundary => {
                formatter.write_str("replay sensor-time endpoint exceeds the exclusive maximum")
            }
            Self::RelocatedPathMismatch => {
                formatter.write_str("relocated replay source path does not match the bound source")
            }
            Self::InvalidPlaybackRate { source } => source.fmt(formatter),
            Self::Encoding { source } => source.fmt(formatter),
        }
    }
}

impl std::error::Error for ReplayAnalysisError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidPlaybackRate { source } => Some(source),
            Self::Encoding { source } => Some(source),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayProgressRecord {
    pub generation: u64,
    pub request_id: ReplayRequestId,
    pub progress: ReplayClipProgress,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayResultRecord {
    pub generation: u64,
    pub request_id: ReplayRequestId,
    pub outcome: ReplayOutcome,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayEventRecord {
    Progress(ReplayProgressRecord),
    Result(ReplayResultRecord),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingReplayRequest {
    generation: u64,
    request_id: u64,
    export: bool,
}

pub struct ReplayAnalysisManager {
    source_path: Option<PathBuf>,
    session_generation: u64,
    ready_generation: Option<u64>,
    next_request_id: u64,
    pending: VecDeque<PendingReplayRequest>,
    last_progress: Option<ReplayProgressRecord>,
    last_result: Option<ReplayResultRecord>,
    stale_events: u64,
    dropped_events: u64,
}

impl Default for ReplayAnalysisManager {
    fn default() -> Self {
        Self {
            source_path: None,
            session_generation: 0,
            ready_generation: None,
            next_request_id: 1,
            pending: VecDeque::new(),
            last_progress: None,
            last_result: None,
            stale_events: 0,
            dropped_events: 0,
        }
    }
}

impl ReplayAnalysisManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn replay_source_path(&self) -> Option<&Path> {
        self.source_path.as_deref()
    }

    pub fn ready_generation(&self) -> Option<u64> {
        self.ready_generation
    }

    pub fn is_ready(&self) -> bool {
        self.ready_generation
            .is_some_and(|ready| self.session_generation != 0 && ready == self.session_generation)
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    pub fn stale_events(&self) -> u64 {
        self.stale_events
    }

    pub fn dropped_events(&self) -> u64 {
        self.dropped_events
    }

    pub fn last_progress(&self) -> Option<&ReplayProgressRecord> {
        self.last_progress.as_ref()
    }

    pub fn last_result(&self) -> Option<&ReplayResultRecord> {
        self.last_result.as_ref()
    }

    pub fn bind_source(&mut self, path: PathBuf) {
        self.source_path = Some(path);
        self.ready_generation = None;
        self.session_generation = 0;
        self.pending.clear();
        self.last_progress = None;
        self.last_result = None;
    }

    pub fn clear_source(&mut self) {
        self.source_path = None;
        self.ready_generation = None;
        self.session_generation = 0;
        self.pending.clear();
        self.last_progress = None;
        self.last_result = None;
    }

    pub fn observe_session_generation(&mut self, generation: u64) -> bool {
        if generation == 0 || generation == self.session_generation {
            return false;
        }
        self.session_generation = generation;
        self.ready_generation = None;
        self.pending.clear();
        self.last_progress = None;
        self.last_result = None;
        true
    }

    pub fn observe_ready(&mut self, generation: u64) -> bool {
        if generation == 0 {
            return false;
        }
        if self.session_generation != 0 && self.session_generation != generation {
            return false;
        }
        self.session_generation = generation;
        if self.ready_generation == Some(generation) {
            return false;
        }
        self.ready_generation = Some(generation);
        self.pending.clear();
        self.last_progress = None;
        self.last_result = None;
        true
    }

    fn allocate_request_id(&mut self) -> u64 {
        for _ in 0..MAX_PENDING_REPLAY_REQUESTS {
            let candidate = self.next_request_id;
            self.next_request_id = self.next_request_id.wrapping_add(1).max(1);
            if candidate != 0
                && !self
                    .pending
                    .iter()
                    .any(|pending| pending.request_id == candidate)
            {
                return candidate;
            }
        }
        self.next_request_id
    }

    pub fn prepare_request(
        &mut self,
        session_generation: u64,
        operation: ReplayAnalysisOperation,
    ) -> Result<(ReplayRequestId, Vec<u8>), ReplayAnalysisError> {
        if session_generation == 0 {
            return Err(ReplayAnalysisError::InvalidGeneration);
        }
        let ready = self.ready_generation;
        if ready != Some(session_generation) {
            return Err(ReplayAnalysisError::NotReady {
                expected: ready,
                observed: session_generation,
            });
        }
        if self.pending.len() >= MAX_PENDING_REPLAY_REQUESTS {
            return Err(ReplayAnalysisError::QueueFull);
        }
        let source = self
            .source_path
            .as_deref()
            .ok_or(ReplayAnalysisError::MissingSourcePath)?
            .to_path_buf();
        let request_id = self.allocate_request_id();
        let bytes = encode_request_payload(session_generation, request_id, &source, &operation)?;
        let export = matches!(&operation, ReplayAnalysisOperation::ExportClip { .. });
        self.pending.push_back(PendingReplayRequest {
            generation: session_generation,
            request_id,
            export,
        });
        Ok((ReplayRequestId::new(request_id), bytes))
    }

    pub fn abandon_request(&mut self, request_id: ReplayRequestId) -> bool {
        if let Some(position) = self
            .pending
            .iter()
            .position(|pending| pending.request_id == request_id.raw())
        {
            self.pending.remove(position);
            true
        } else {
            false
        }
    }

    pub fn prepare_cancel(
        &mut self,
        session_generation: u64,
        export_request_id: ReplayRequestId,
    ) -> Result<Vec<u8>, ReplayAnalysisError> {
        if session_generation == 0 || export_request_id.raw() == 0 {
            return Err(ReplayAnalysisError::GenerationRequestZero);
        }
        let found = self.pending.iter().any(|pending| {
            pending.export
                && pending.generation == session_generation
                && pending.request_id == export_request_id.raw()
        });
        if !found {
            return Err(ReplayAnalysisError::UnknownRequest);
        }
        encode_cancel_payload(session_generation, export_request_id.raw())
    }

    pub fn observe_event(&mut self, event: ReplaySupervisorEvent) -> Option<ReplayEventRecord> {
        let position = self.pending.iter().position(|pending| {
            pending.generation == event.generation && pending.request_id == event.request_id
        });
        match event.kind {
            ReplaySupervisorEventKind::Progress(progress) => {
                let Some(_) = position else {
                    self.stale_events = self.stale_events.saturating_add(1);
                    return None;
                };
                let record = ReplayProgressRecord {
                    generation: event.generation,
                    request_id: ReplayRequestId::new(event.request_id),
                    progress,
                };
                self.last_progress = Some(record.clone());
                Some(ReplayEventRecord::Progress(record))
            }
            ReplaySupervisorEventKind::Result { outcome, message } => {
                let Some(position) = position else {
                    self.stale_events = self.stale_events.saturating_add(1);
                    return None;
                };
                self.pending.remove(position);
                let record = ReplayResultRecord {
                    generation: event.generation,
                    request_id: ReplayRequestId::new(event.request_id),
                    outcome,
                    message,
                };
                self.last_result = Some(record.clone());
                Some(ReplayEventRecord::Result(record))
            }
        }
    }

    pub fn note_dropped_supervisor_events(&mut self, dropped: u64) {
        self.dropped_events = self.dropped_events.saturating_add(dropped);
    }
}

fn sensor_time_end_halves(value: u128) -> Result<(u64, u64), ReplayAnalysisError> {
    if value > SENSOR_TIME_END_EXCLUSIVE_MAX {
        return Err(ReplayAnalysisError::SensorTimeBoundary);
    }
    let high = if value > u128::from(u64::MAX) {
        RANGE_END_HIGH_MAX
    } else {
        0
    };
    let low = value as u64;
    Ok((high, low))
}

fn validate_range(start_us: u64, end_us_exclusive: u128) -> Result<(), ReplayAnalysisError> {
    if end_us_exclusive <= u128::from(start_us) || end_us_exclusive > SENSOR_TIME_END_EXCLUSIVE_MAX
    {
        return Err(ReplayAnalysisError::InvalidRange);
    }
    Ok(())
}

pub(super) fn encode_request_payload(
    generation: u64,
    request_id: u64,
    input_path: &Path,
    operation: &ReplayAnalysisOperation,
) -> Result<Vec<u8>, ReplayAnalysisError> {
    if generation == 0 || request_id == 0 {
        return Err(ReplayAnalysisError::GenerationRequestZero);
    }
    let path_text = input_path
        .to_str()
        .filter(|text| !text.is_empty())
        .ok_or(ReplayAnalysisError::InvalidSourcePath)?;
    let mut builder = FlatBufferBuilder::new();
    let input_path_offset = builder.create_string(path_text);
    let mut args = wire::ReplayAnalysisRequestArgs {
        generation,
        request_id,
        input_path: Some(input_path_offset),
        clip_mode: wire::ClipExportMode::OriginalEvents,
        rate: 1.0,
        ..Default::default()
    };
    let mut range_end_us_exclusive = 0_u128;
    match operation {
        ReplayAnalysisOperation::SetPlayback { playing } => {
            args.operation = wire::ReplayOperationKind::SetPlayback;
            args.playing = *playing;
        }
        ReplayAnalysisOperation::Seek {
            sensor_time_us,
            reset_temporal_state,
        } => {
            args.operation = wire::ReplayOperationKind::Seek;
            args.sensor_time_us = *sensor_time_us;
            args.reset_temporal_state = *reset_temporal_state;
        }
        ReplayAnalysisOperation::SetRate { rate } => {
            args.operation = wire::ReplayOperationKind::SetRate;
            args.rate = event_filters::validate_playback_rate(*rate)
                .map_err(|source| ReplayAnalysisError::InvalidPlaybackRate { source })?;
        }
        ReplayAnalysisOperation::SetInPoint { sensor_time_us } => {
            args.operation = wire::ReplayOperationKind::SetInPoint;
            args.sensor_time_us = *sensor_time_us;
        }
        ReplayAnalysisOperation::SetOutPoint { end_us_exclusive } => {
            if *end_us_exclusive == 0 || *end_us_exclusive > SENSOR_TIME_END_EXCLUSIVE_MAX {
                return Err(ReplayAnalysisError::InvalidRange);
            }
            args.operation = wire::ReplayOperationKind::SetOutPoint;
            range_end_us_exclusive = *end_us_exclusive;
        }
        ReplayAnalysisOperation::SetRange {
            start_us,
            end_us_exclusive,
        } => {
            validate_range(*start_us, *end_us_exclusive)?;
            args.operation = wire::ReplayOperationKind::SetRange;
            args.range_start_us = *start_us;
            range_end_us_exclusive = *end_us_exclusive;
        }
        ReplayAnalysisOperation::SetPlaybackLoop { enabled } => {
            args.operation = wire::ReplayOperationKind::SetPlaybackLoop;
            args.playing = *enabled;
        }
        ReplayAnalysisOperation::SetBypass {
            bypassed,
            preserve_original_events,
            reset_temporal_state,
        } => {
            args.operation = wire::ReplayOperationKind::SetBypass;
            args.bypassed = *bypassed;
            args.preserve_original_events = *preserve_original_events;
            args.reset_temporal_state = *reset_temporal_state;
        }
        ReplayAnalysisOperation::ResetFilters {
            preserve_original_events,
            reset_temporal_state,
        } => {
            args.operation = wire::ReplayOperationKind::ResetFilters;
            args.preserve_original_events = *preserve_original_events;
            args.reset_temporal_state = *reset_temporal_state;
        }
        ReplayAnalysisOperation::ExportClip {
            start_us,
            end_us_exclusive,
            output_path,
            mode,
            source_generation,
        } => {
            validate_range(*start_us, *end_us_exclusive)?;
            if output_path.is_empty() {
                return Err(ReplayAnalysisError::InvalidRange);
            }
            args.operation = wire::ReplayOperationKind::ExportClip;
            args.range_start_us = *start_us;
            range_end_us_exclusive = *end_us_exclusive;
            args.clip_mode = match mode {
                ReplayClipExportMode::OriginalEvents => wire::ClipExportMode::OriginalEvents,
                ReplayClipExportMode::FilteredDerived => wire::ClipExportMode::FilteredDerived,
            };
            args.output_path = Some(builder.create_string(output_path.as_str()));
            args.source_generation = *source_generation;
        }
        ReplayAnalysisOperation::RelocateSource { path } => {
            if path.as_path() != input_path {
                return Err(ReplayAnalysisError::RelocatedPathMismatch);
            }
            args.operation = wire::ReplayOperationKind::RelocateSource;
        }
    }
    let (high, low) = sensor_time_end_halves(range_end_us_exclusive)?;
    args.range_end_us_exclusive_hi = high;
    args.range_end_us_exclusive_lo = low;
    let request = wire::ReplayAnalysisRequest::create(&mut builder, &args);
    capture_protocol_core::encode_packet_bounded(
        &mut builder,
        wire::Payload::ReplayAnalysisRequest,
        request.as_union_value(),
    )
    .map_err(|source| ReplayAnalysisError::Encoding { source })
}

fn encode_cancel_payload(
    generation: u64,
    export_request_id: u64,
) -> Result<Vec<u8>, ReplayAnalysisError> {
    if generation == 0 || export_request_id == 0 {
        return Err(ReplayAnalysisError::GenerationRequestZero);
    }
    let mut builder = FlatBufferBuilder::new();
    let payload = wire::ReplayExportCancelRequest::create(
        &mut builder,
        &wire::ReplayExportCancelRequestArgs {
            generation,
            export_request_id,
        },
    );
    capture_protocol_core::encode_packet_bounded(
        &mut builder,
        wire::Payload::ReplayExportCancelRequest,
        payload.as_union_value(),
    )
    .map_err(|source| ReplayAnalysisError::Encoding { source })
}

pub fn decode_replay_progress(
    envelope: &wire::Envelope<'_>,
) -> Result<ReplayClipProgress, ProtocolError> {
    let value = envelope
        .payload_as_replay_analysis_progress_event()
        .ok_or(ProtocolError::UnknownUnion)?;
    let progress = value.progress().ok_or(ProtocolError::InvalidCommand)?;
    let progress = ReplayClipProgress {
        input_events: progress.input_events(),
        input_triggers: progress.input_triggers(),
        selected_events: progress.selected_events(),
        selected_triggers: progress.selected_triggers(),
        decoded_sensor_bytes: progress.decoded_sensor_bytes(),
        output_payload_bytes: progress.output_payload_bytes(),
    };
    if value.generation() == 0
        || value.request_id() == 0
        || progress.selected_events > progress.input_events
        || progress.selected_triggers > progress.input_triggers
    {
        return Err(ProtocolError::InvalidCommand);
    }
    Ok(progress)
}

pub fn decode_replay_ready_generation(envelope: &wire::Envelope<'_>) -> Result<u64, ProtocolError> {
    let value = envelope
        .payload_as_replay_analysis_ready()
        .ok_or(ProtocolError::UnknownUnion)?;
    if value.generation() == 0 {
        return Err(ProtocolError::InvalidCommand);
    }
    Ok(value.generation())
}

pub fn decode_replay_result(
    envelope: &wire::Envelope<'_>,
) -> Result<(ReplayOutcome, String), ProtocolError> {
    let value = envelope
        .payload_as_replay_analysis_result()
        .ok_or(ProtocolError::UnknownUnion)?;
    if value.generation() == 0 || value.request_id() == 0 {
        return Err(ProtocolError::InvalidCommand);
    }
    let outcome = match value.outcome().0 {
        1 => ReplayOutcome::Applied,
        2 => ReplayOutcome::Rejected,
        3 => ReplayOutcome::Exported,
        4 => ReplayOutcome::ExportFailed,
        5 => ReplayOutcome::ExportCancelled,
        raw => {
            return Err(ProtocolError::UnknownEnum(
                capture_protocol_core::UnknownWireEnum {
                    enum_name: "ReplayAnalysisOutcomeKind",
                    raw: u16::from(raw),
                },
            ));
        }
    };
    Ok((outcome, value.message().unwrap_or("").to_owned()))
}

#[cfg(test)]
mod tests {
    use super::{
        ReplayAnalysisManager, ReplayAnalysisOperation, ReplayClipExportMode, ReplayOutcome,
        ReplaySupervisorEvent, ReplaySupervisorEventKind,
    };
    use capture_protocol_core::wire;
    use std::path::PathBuf;

    fn manager_with_source() -> ReplayAnalysisManager {
        let mut manager = ReplayAnalysisManager::new();
        manager.bind_source(PathBuf::from("/recordings/source.mcap"));
        manager.observe_session_generation(9);
        manager.observe_ready(9);
        manager
    }

    fn event(
        generation: u64,
        request_id: u64,
        kind: ReplaySupervisorEventKind,
    ) -> ReplaySupervisorEvent {
        ReplaySupervisorEvent {
            generation,
            request_id,
            kind,
        }
    }

    #[test]
    fn requests_require_matching_ready_generation_and_encode_typed_packets() -> Result<(), String> {
        let mut manager = ReplayAnalysisManager::new();
        manager.bind_source(PathBuf::from("/recordings/source.mcap"));
        let missing =
            manager.prepare_request(0, ReplayAnalysisOperation::SetPlayback { playing: true });
        assert!(matches!(
            missing,
            Err(super::ReplayAnalysisError::InvalidGeneration)
        ));
        let not_ready =
            manager.prepare_request(4, ReplayAnalysisOperation::SetPlayback { playing: true });
        assert!(matches!(
            not_ready,
            Err(super::ReplayAnalysisError::NotReady { .. })
        ));
        manager.observe_session_generation(4);
        assert!(manager.observe_ready(4));
        let (request_id, bytes) = manager
            .prepare_request(
                4,
                ReplayAnalysisOperation::Seek {
                    sensor_time_us: 500,
                    reset_temporal_state: true,
                },
            )
            .map_err(|error| error.to_string())?;
        assert_eq!(request_id.raw(), 1);
        let envelope =
            capture_protocol_core::decode_envelope(&bytes).map_err(|error| error.to_string())?;
        let decoded = envelope
            .payload_as_replay_analysis_request()
            .ok_or("missing replay request payload")?;
        assert_eq!(decoded.generation(), 4);
        assert_eq!(decoded.request_id(), 1);
        assert_eq!(decoded.operation(), wire::ReplayOperationKind::Seek);
        assert_eq!(decoded.sensor_time_us(), 500);
        assert!(decoded.reset_temporal_state());
        assert_eq!(decoded.input_path(), Some("/recordings/source.mcap"));
        Ok(())
    }

    #[test]
    fn export_requests_encode_ranges_and_cancel_only_for_pending_exports() -> Result<(), String> {
        let mut manager = manager_with_source();
        let (export_id, bytes) = manager
            .prepare_request(
                9,
                ReplayAnalysisOperation::ExportClip {
                    start_us: 10,
                    end_us_exclusive: 20,
                    output_path: "/tmp/clip.mcap".to_owned(),
                    mode: ReplayClipExportMode::FilteredDerived,
                    source_generation: 9,
                },
            )
            .map_err(|error| error.to_string())?;
        let envelope =
            capture_protocol_core::decode_envelope(&bytes).map_err(|error| error.to_string())?;
        let decoded = envelope
            .payload_as_replay_analysis_request()
            .ok_or("missing export request payload")?;
        assert_eq!(decoded.operation(), wire::ReplayOperationKind::ExportClip);
        assert_eq!(decoded.range_end_us_exclusive_lo(), 20);
        assert_eq!(decoded.clip_mode(), wire::ClipExportMode::FilteredDerived);
        let cancel = manager
            .prepare_cancel(9, export_id)
            .map_err(|error| error.to_string())?;
        let envelope =
            capture_protocol_core::decode_envelope(&cancel).map_err(|error| error.to_string())?;
        let decoded = envelope
            .payload_as_replay_export_cancel_request()
            .ok_or("missing cancel payload")?;
        assert_eq!(decoded.generation(), 9);
        assert_eq!(decoded.export_request_id(), export_id.raw());
        let (playback_id, _) = manager
            .prepare_request(9, ReplayAnalysisOperation::SetPlayback { playing: false })
            .map_err(|error| error.to_string())?;
        assert!(matches!(
            manager.prepare_cancel(9, playback_id),
            Err(super::ReplayAnalysisError::UnknownRequest)
        ));
        assert!(matches!(
            manager.prepare_request(9, ReplayAnalysisOperation::SetRate { rate: 0.0 }),
            Err(super::ReplayAnalysisError::InvalidPlaybackRate { .. })
        ));
        Ok(())
    }

    #[test]
    fn progress_and_results_are_fenced_by_generation_and_request_id() -> Result<(), String> {
        let mut manager = manager_with_source();
        let (request_id, _) = manager
            .prepare_request(9, ReplayAnalysisOperation::SetPlayback { playing: true })
            .map_err(|error| error.to_string())?;
        let progress = super::ReplayClipProgress {
            input_events: 10,
            input_triggers: 2,
            selected_events: 4,
            selected_triggers: 1,
            decoded_sensor_bytes: 100,
            output_payload_bytes: 50,
        };
        assert!(
            manager
                .observe_event(event(
                    9,
                    request_id.raw(),
                    ReplaySupervisorEventKind::Progress(progress),
                ))
                .is_some()
        );
        assert!(manager.last_progress().is_some());
        assert!(
            manager
                .observe_event(event(
                    8,
                    request_id.raw(),
                    ReplaySupervisorEventKind::Result {
                        outcome: ReplayOutcome::Applied,
                        message: String::new(),
                    },
                ))
                .is_none()
        );
        assert!(
            manager
                .observe_event(event(
                    9,
                    request_id.raw() + 5,
                    ReplaySupervisorEventKind::Result {
                        outcome: ReplayOutcome::Applied,
                        message: String::new(),
                    },
                ))
                .is_none()
        );
        assert_eq!(manager.stale_events(), 2);
        assert_eq!(manager.pending_len(), 1);
        let applied = manager
            .observe_event(event(
                9,
                request_id.raw(),
                ReplaySupervisorEventKind::Result {
                    outcome: ReplayOutcome::Applied,
                    message: String::new(),
                },
            ))
            .ok_or("result event was not accepted")?;
        assert!(matches!(applied, super::ReplayEventRecord::Result(_)));
        assert_eq!(manager.pending_len(), 0);
        assert_eq!(manager.stale_events(), 2);
        assert!(
            manager
                .last_result()
                .is_some_and(|result| result.outcome == ReplayOutcome::Applied)
        );
        Ok(())
    }

    #[test]
    fn ready_generation_change_clears_pending_requests() -> Result<(), String> {
        let mut manager = manager_with_source();
        let (_, _) = manager
            .prepare_request(
                9,
                ReplayAnalysisOperation::Seek {
                    sensor_time_us: 1,
                    reset_temporal_state: false,
                },
            )
            .map_err(|error| error.to_string())?;
        assert_eq!(manager.pending_len(), 1);
        assert!(manager.observe_session_generation(10));
        assert_eq!(manager.pending_len(), 0);
        assert_eq!(manager.ready_generation(), None);
        assert!(!manager.is_ready());
        assert!(manager.observe_ready(10));
        assert!(manager.is_ready());
        Ok(())
    }
}
