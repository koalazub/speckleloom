use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use capture_protocol_core::{ReplayLvdtBatch, ReplayLvdtStatus};
use event_filters::{FilterSpec, PlaybackSelection};
use native_replay::{LvdtReplayTimeline, ReplayStepTargets};
use native_replay::replay_core::{
    DiagnosticsPriority, ImmediateFrame, OutputError, OutputLimits, OutputQueue, Playback,
    PreviewRuntime, ReplayBatch, ReplayBatchStep, ReplayClipMode, ReplayControlAction,
    ReplayControlEvent, ReplayCore, ReplayCoreInit, ReplayError, ReplayExportChildError,
    ReplayExportCompletion, ReplayExportLifecycle, ReplayExportRequest, ReplayFrame,
    ReplayIndexPoll, ReplayPacingDecision, ReplayPort, ReplayPortCause, ReplayPortError,
    ReplayPreviewStats, ReplayRelocationProbe, ReplayTime, ReplayWaitKind, ReplayWaitPlan,
    SourceState, TimelineState, frame_due, pacing_delay, replay_wait_plan,
};
use native_replay::replay_protocol::{
    self as protocol, ReplayCommand, ReplayOperation, VisualizationSettings, wire,
};
use native_stream_types::{LvdtChannel, LvdtReplaySample, NativeEvent, NativeTrigger};

struct MockPort {
    source_path: PathBuf,
    width: u32,
    height: u32,
    start_us: u64,
    end_us: u64,
    batches: Vec<(Vec<NativeEvent>, Vec<NativeTrigger>, u64)>,
    next_batch: usize,
    preview_clock_us: Option<u64>,
    frames_built: u64,
    packets: Vec<Vec<u8>>,
    relocation_mismatch: bool,
    pending_relocation: Option<u64>,
    export_started: Vec<ReplayExportRequest>,
    export_cancelled: bool,
    export_completion: Option<ReplayExportCompletion>,
    failure: Option<String>,
    read_failure: Option<String>,
    index_failure: Option<String>,
    preview_update_failure: bool,
    preview_reset_failure: bool,
}

impl MockPort {
    fn new(source_path: &str, start_us: u64, end_us: u64) -> Self {
        Self {
            source_path: PathBuf::from(source_path),
            width: 64,
            height: 48,
            start_us,
            end_us,
            batches: vec![
                (
                    vec![
                        NativeEvent {
                            t_us: 100,
                            x: 1,
                            y: 1,
                            on: true,
                        },
                        NativeEvent {
                            t_us: 500,
                            x: 2,
                            y: 2,
                            on: false,
                        },
                    ],
                    vec![NativeTrigger {
                        t_us: 250,
                        id: 0,
                        rising: true,
                    }],
                    500,
                ),
                (
                    vec![NativeEvent {
                        t_us: 1_000,
                        x: 3,
                        y: 3,
                        on: true,
                    }],
                    Vec::new(),
                    1_000,
                ),
            ],
            next_batch: 0,
            preview_clock_us: None,
            frames_built: 0,
            packets: Vec::new(),
            relocation_mismatch: false,
            pending_relocation: None,
            export_started: Vec::new(),
            export_cancelled: false,
            export_completion: None,
            failure: None,
            read_failure: None,
            index_failure: None,
            preview_update_failure: false,
            preview_reset_failure: false,
        }
    }

    fn take_packets(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.packets)
    }

    fn send_packet(
        &mut self,
        packet: Vec<u8>,
        error: fn(ReplayPortCause) -> ReplayPortError,
    ) -> Result<(), ReplayPortError> {
        if let Some(message) = self.failure.clone() {
            return Err(error(ReplayPortCause::message(message)));
        }
        self.packets.push(packet);
        Ok(())
    }
}

impl ReplayPort for MockPort {
    fn canonicalize_path(&mut self, path: &str) -> PathBuf {
        if path.is_empty() {
            self.source_path.clone()
        } else {
            PathBuf::from(path)
        }
    }

    fn read_batch(&mut self, batch: &mut ReplayBatch) -> Result<bool, ReplayPortError> {
        if let Some(error) = self.read_failure.take() {
            return Err(ReplayPortError::ReadBatch(ReplayPortCause::message(error)));
        }
        let Some((events, triggers, clock)) = self.batches.get(self.next_batch) else {
            return Ok(false);
        };
        self.next_batch = self.next_batch.saturating_add(1);
        batch.events = events.clone();
        batch.triggers = triggers.clone();
        batch.sensor_clock_us = *clock;
        Ok(true)
    }

    fn poll_index(&mut self) -> ReplayIndexPoll {
        ReplayIndexPoll {
            failure: self.index_failure.take(),
            activity_changed: false,
        }
    }

    fn index_now(&mut self) -> Result<(), ReplayPortError> {
        if let Some(error) = self.index_failure.take() {
            return Err(ReplayPortError::Index(ReplayPortCause::message(error)));
        }
        Ok(())
    }

    fn seek(&mut self, target_us: u64) -> Result<(), ReplayPortError> {
        self.next_batch = self
            .batches
            .iter()
            .position(|(_, _, clock)| *clock >= target_us)
            .unwrap_or(self.batches.len());
        Ok(())
    }

    fn step_targets(&self, cursor_us: u64) -> ReplayStepTargets {
        let clocks = self
            .batches
            .iter()
            .map(|(_, _, clock)| *clock)
            .collect::<Vec<_>>();
        ReplayStepTargets {
            previous_us: clocks
                .iter()
                .copied()
                .filter(|clock| *clock < cursor_us)
                .max(),
            next_us: clocks
                .iter()
                .copied()
                .filter(|clock| *clock > cursor_us)
                .min(),
        }
    }

    fn activity(&self) -> (&[u32], &[u32]) {
        const ON: &[u32] = &[2, 4];
        const OFF: &[u32] = &[1, 3];
        (ON, OFF)
    }

    fn probe_relocation(
        &mut self,
        requested_path: &str,
    ) -> Result<ReplayRelocationProbe, ReplayPortError> {
        if requested_path.contains("missing") {
            return Err(ReplayPortError::ProbeRelocation(ReplayPortCause::message(
                "source missing",
            )));
        }
        let token = 11;
        let mismatch = self.relocation_mismatch || requested_path.contains("mismatch");
        self.pending_relocation = Some(token);
        Ok(ReplayRelocationProbe {
            token,
            width: if mismatch {
                self.width.saturating_add(1)
            } else {
                self.width
            },
            height: self.height,
            start_us: self.start_us,
            end_us: self.end_us,
            source_path: PathBuf::from(requested_path),
            source_label: requested_path.to_owned(),
        })
    }

    fn seek_relocation(&mut self, token: u64, _cursor_us: u64) -> Result<(), ReplayPortError> {
        match self.pending_relocation {
            Some(pending) if pending == token => Ok(()),
            _ => Err(ReplayPortError::SeekRelocation(ReplayPortCause::message(
                "relocation probe missing",
            ))),
        }
    }

    fn commit_relocation(&mut self, token: u64) -> Result<(), ReplayPortError> {
        match self.pending_relocation.take() {
            Some(pending) if pending == token => {
                self.next_batch = 0;
                Ok(())
            }
            other => {
                self.pending_relocation = other;
                Err(ReplayPortError::CommitRelocation(ReplayPortCause::message(
                    "relocation token stale",
                )))
            }
        }
    }

    fn abort_relocation(&mut self, token: u64) {
        if self.pending_relocation == Some(token) {
            self.pending_relocation = None;
        }
    }

    fn preview_update(&mut self, batch: &mut ReplayBatch) -> Result<(), ReplayPortError> {
        if self.preview_update_failure {
            return Err(ReplayPortError::PreviewUpdate(ReplayPortCause::message(
                "preview update rejected",
            )));
        }
        self.preview_clock_us = Some(batch.sensor_clock_us);
        Ok(())
    }

    fn preview_frame(&mut self) -> Result<ReplayFrame, ReplayPortError> {
        self.frames_built = self.frames_built.saturating_add(1);
        Ok(ReplayFrame {
            sequence: self.frames_built,
            width: 2,
            height: 2,
            sensor_width: self.width,
            sensor_height: self.height,
            sensor_clock_us: self.preview_clock_us.unwrap_or(self.start_us),
            pixels: vec![0, 1, 2, 0],
            build_time: Duration::from_micros(125),
        })
    }

    fn preview_stats(&self) -> ReplayPreviewStats {
        ReplayPreviewStats {
            batches_processed: 0,
            events_processed: 0,
            frames_built: self.frames_built,
            frame_pixel_bytes_built: 0,
            retained_capacity_bytes: 0,
            maximum_frame_bytes: 0,
            accumulation_ms: 50,
            sensor_clock_us: self.preview_clock_us,
        }
    }

    fn validate_preview_reset(&self) -> Result<(), ReplayPortError> {
        if self.preview_reset_failure {
            Err(ReplayPortError::ValidatePreviewReset(
                ReplayPortCause::message("preview reset rejected"),
            ))
        } else {
            Ok(())
        }
    }

    fn reset_preview(&mut self) -> Result<(), ReplayPortError> {
        if self.preview_reset_failure {
            Err(ReplayPortError::ResetPreview(ReplayPortCause::message(
                "preview reset rejected",
            )))
        } else {
            Ok(())
        }
    }

    fn set_preview_accumulation_ms(
        &mut self,
        _accumulation_ms: u32,
    ) -> Result<(), ReplayPortError> {
        Ok(())
    }

    fn preview_retained_bytes(&self) -> usize {
        0
    }

    fn start_export(&mut self, request: ReplayExportRequest) -> Result<(), ReplayPortError> {
        self.export_started.push(request);
        Ok(())
    }

    fn cancel_export(&mut self) {
        self.export_cancelled = true;
    }

    fn join_export(&mut self) -> Result<(), ReplayPortError> {
        Ok(())
    }

    fn poll_export(&mut self) -> Result<Option<ReplayExportCompletion>, ReplayPortError> {
        Ok(self.export_completion.take())
    }

    fn send_control(&mut self, packet: Vec<u8>) -> Result<(), ReplayPortError> {
        self.send_packet(packet, ReplayPortError::SendControl)
    }

    fn send_frame(&mut self, packet: Vec<u8>) -> Result<(), ReplayPortError> {
        self.send_packet(packet, ReplayPortError::SendFrame)
    }

    fn send_piezo(&mut self, packet: Vec<u8>) -> Result<(), ReplayPortError> {
        self.send_packet(packet, ReplayPortError::SendPiezo)
    }

    fn send_lvdt(&mut self, packet: Vec<u8>) -> Result<(), ReplayPortError> {
        self.send_packet(packet, ReplayPortError::SendLvdt)
    }

    fn discard_frame(&mut self) {}

    fn output_failure(&self) -> Option<String> {
        self.failure.clone()
    }

    fn output_dropped_frames(&self) -> u64 {
        0
    }
}

fn core_init(
    generation: u64,
    start_us: u64,
    end_us: u64,
    playback_loop: bool,
    now: ReplayTime,
) -> ReplayCoreInit {
    ReplayCoreInit {
        generation,
        source_path: PathBuf::from("/sim/source.mcap"),
        source_label: "/sim/source.mcap".to_owned(),
        width: 64,
        height: 48,
        start_us,
        end_us,
        playback_start_us: start_us,
        playback_end_us: end_us,
        selection: PlaybackSelection::Empty,
        playback_loop,
        visualization: VisualizationSettings {
            target_fps: 120,
            accumulation_ms: 50,
            ..VisualizationSettings::default()
        },
        preview_fps: 120.0,
        accumulation_ms: 50,
        piezo_samples: Vec::new(),
        lvdt_timeline: LvdtReplayTimeline::default(),
        now,
    }
}

fn replay_command(
    generation: u64,
    request_id: u64,
    input_path: &str,
    operation: ReplayOperation,
) -> ReplayCommand {
    ReplayCommand {
        generation,
        request_id,
        source_generation: generation,
        input_path: Some(input_path.to_owned()),
        operation,
    }
}

#[derive(Debug)]
struct DecodeFailure {
    category: protocol::DiagnosticCategory,
    message: String,
    fatal: bool,
}

impl std::fmt::Display for DecodeFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "replay protocol decode failed in {} (fatal: {}): {}",
            self.category, self.fatal, self.message
        )
    }
}

impl std::error::Error for DecodeFailure {}

fn decode_failure(error: protocol::DecodeError) -> Box<dyn std::error::Error> {
    Box::new(DecodeFailure {
        category: error.category,
        message: error.message,
        fatal: error.fatal,
    })
}

fn decode_packets(
    packets: Vec<Vec<u8>>,
) -> Result<Vec<protocol::WorkerMessage>, Box<dyn std::error::Error>> {
    packets
        .into_iter()
        .map(|packet| protocol::decode_worker_message(&packet).map_err(decode_failure))
        .collect()
}

fn decode_control(bytes: &[u8]) -> Result<protocol::ControlMessage, Box<dyn std::error::Error>> {
    protocol::decode_control(bytes).map_err(decode_failure)
}

#[test]
fn initial_packets_use_production_codec_and_snapshot_state()
-> Result<(), Box<dyn std::error::Error>> {
    let mut port = MockPort::new("/sim/source.mcap", 0, 1_000);
    let mut core = ReplayCore::new(core_init(7, 0, 1_000, false, ReplayTime::ZERO))?;
    core.send_initial_messages(&mut port, ReplayTime::ZERO, None)?;
    let messages = decode_packets(port.take_packets())?;
    let first = messages.first().ok_or("missing ready message")?;
    let protocol::WorkerMessage::Ready {
        source,
        device,
        sensor_clock_us,
    } = first
    else {
        return Err("expected ready message".into());
    };
    assert_eq!(source, &wire::Source::Replay);
    assert!(device.is_none());
    assert_eq!(*sensor_clock_us, 0);
    let Some(protocol::WorkerMessage::ReplayReady {
        generation,
        snapshot,
    }) = messages.get(1)
    else {
        return Err(format!("expected replay ready message: {messages:?}").into());
    };
    assert_eq!(*generation, 7);
    assert_eq!(snapshot.start_us, 0);
    assert_eq!(snapshot.end_us_inclusive, 1_000);
    assert_eq!(snapshot.width, 64);
    assert_eq!(snapshot.height, 48);
    assert_eq!(snapshot.playback, PlaybackSelection::Empty);
    assert_eq!(snapshot.activity_bins, 2);
    assert!(
        messages
            .iter()
            .any(|message| matches!(message, protocol::WorkerMessage::Configuration { .. }))
    );
    assert!(
        messages
            .iter()
            .any(|message| matches!(message, protocol::WorkerMessage::Diagnostics(_)))
    );
    Ok(())
}

#[test]
fn replay_commands_validate_generation_sources_filters_and_selection()
-> Result<(), Box<dyn std::error::Error>> {
    let mut port = MockPort::new("/sim/source.mcap", 0, 1_000);
    let mut core = ReplayCore::new(core_init(7, 0, 1_000, false, ReplayTime::ZERO))?;
    let now = ReplayTime::ZERO;

    let stale = replay_command(
        8,
        1,
        "/sim/source.mcap",
        ReplayOperation::Seek {
            sensor_time_us: 100,
        },
    );
    core.handle_replay_command(&mut port, now, stale)?;
    let result = decode_packets(port.take_packets())?
        .pop()
        .ok_or("missing replay result packet")?;
    let protocol::WorkerMessage::ReplayResult {
        outcome, message, ..
    } = result
    else {
        return Err(format!("expected replay result: {result:?}").into());
    };
    assert_eq!(outcome, wire::ReplayAnalysisOutcomeKind::Rejected);
    assert_eq!(
        message.as_deref(),
        Some("replay session generation is stale")
    );

    let wrong_source = replay_command(
        7,
        2,
        "/sim/other.mcap",
        ReplayOperation::SetPlayback { playing: false },
    );
    core.handle_replay_command(&mut port, now, wrong_source)?;
    let result = decode_packets(port.take_packets())?
        .pop()
        .ok_or("missing replay result packet")?;
    let protocol::WorkerMessage::ReplayResult {
        outcome, message, ..
    } = result
    else {
        return Err("expected replay result".into());
    };
    assert_eq!(outcome, wire::ReplayAnalysisOutcomeKind::Rejected);
    assert_eq!(
        message.as_deref(),
        Some("replay request source path does not match the active recording")
    );

    let destructive_filter = replay_command(
        7,
        3,
        "/sim/source.mcap",
        ReplayOperation::SetFilters {
            filters: vec![FilterSpec::Polarity {
                include_on: true,
                include_off: false,
            }],
            preserve_original_events: false,
        },
    );
    core.handle_replay_command(&mut port, now, destructive_filter)?;
    assert!(core.filters.filters().is_empty());
    let result = decode_packets(port.take_packets())?
        .pop()
        .ok_or("missing replay result packet")?;
    let protocol::WorkerMessage::ReplayResult { message, .. } = result else {
        return Err("expected replay result".into());
    };
    assert_eq!(
        message.as_deref(),
        Some("replay filters cannot replace original source events")
    );

    let polarity = replay_command(
        7,
        4,
        "/sim/source.mcap",
        ReplayOperation::SetFilters {
            filters: vec![FilterSpec::Polarity {
                include_on: true,
                include_off: false,
            }],
            preserve_original_events: true,
        },
    );
    core.handle_replay_command(&mut port, now, polarity)?;
    assert_eq!(core.filters.filters().len(), 1);
    assert!(!core.filters.filters_bypassed());
    let messages = decode_packets(port.take_packets())?;
    let applied = messages.iter().find_map(|message| match message {
        protocol::WorkerMessage::ReplayResult {
            request_id,
            outcome,
            snapshot,
            temporal_state_reset,
            ..
        } if *request_id == 4 => Some((*outcome, snapshot.is_some(), *temporal_state_reset)),
        _ => None,
    });
    assert_eq!(
        applied,
        Some((wire::ReplayAnalysisOutcomeKind::Applied, true, true))
    );
    assert_eq!(
        core.filters
            .filter_counts()
            .map(|counts| counts.input_count),
        Some(2)
    );

    let bypass = replay_command(
        7,
        5,
        "/sim/source.mcap",
        ReplayOperation::SetBypass {
            bypassed: true,
            preserve_original_events: true,
        },
    );
    core.handle_replay_command(&mut port, now, bypass)?;
    assert!(core.filters.filters_bypassed());
    assert!(core.filters.filter_counts().is_none());
    port.take_packets();

    let out_of_bounds = replay_command(
        7,
        6,
        "/sim/source.mcap",
        ReplayOperation::Seek {
            sensor_time_us: 5_000,
        },
    );
    core.handle_replay_command(&mut port, now, out_of_bounds)?;
    let result = decode_packets(port.take_packets())?
        .pop()
        .ok_or("missing replay result packet")?;
    let protocol::WorkerMessage::ReplayResult { message, .. } = result else {
        return Err("expected replay result".into());
    };
    assert_eq!(
        message.as_deref(),
        Some("sensor time is outside the indexed recording bounds")
    );

    let set_range = replay_command(
        7,
        7,
        "/sim/source.mcap",
        ReplayOperation::SetRange {
            start_us: 100,
            end_us_exclusive: 700,
        },
    );
    core.handle_replay_command(&mut port, now, set_range)?;
    assert_eq!(
        core.timeline.selection,
        PlaybackSelection::Committed(event_filters::SensorTimeRange::new(100, 700)?)
    );
    port.take_packets();

    let set_rate = replay_command(
        7,
        8,
        "/sim/source.mcap",
        ReplayOperation::SetRate { rate: 3.0 },
    );
    core.handle_replay_command(&mut port, now, set_rate)?;
    let result = decode_packets(port.take_packets())?
        .pop()
        .ok_or("missing replay result packet")?;
    let protocol::WorkerMessage::ReplayResult { message, .. } = result else {
        return Err("expected replay result".into());
    };
    assert_eq!(
        message.as_deref(),
        Some("playback rate is outside the supported range")
    );
    Ok(())
}

#[test]
fn pacing_batches_frames_exhaustion_and_finalization_are_lossless()
-> Result<(), Box<dyn std::error::Error>> {
    let mut port = MockPort::new("/sim/source.mcap", 0, 1_000);
    let mut core = ReplayCore::new(core_init(7, 0, 1_000, false, ReplayTime::ZERO))?;
    assert_eq!(
        core.begin_batch(&mut port, ReplayTime::ZERO)?,
        ReplayBatchStep::Staged
    );
    assert_eq!(
        core.pacing_step(&mut port, ReplayTime::ZERO)?,
        ReplayPacingDecision::Wait {
            deadline: ReplayTime::from_nanoseconds(500_000),
            kind: ReplayWaitKind::Pacing,
        }
    );
    let now = ReplayTime::from_nanoseconds(500_000);
    assert_eq!(
        core.pacing_step(&mut port, now)?,
        ReplayPacingDecision::Ready
    );
    core.finish_pacing(&mut port, now)?;
    assert_eq!(core.total_events, 2);
    assert_eq!(core.total_triggers, 1);
    assert_eq!(core.timeline.cursor_us, 500);
    assert_eq!(core.timeline.delivered_endpoint_us, Some(500));
    assert!(core.should_emit_frame(now));
    core.emit_frame(&mut port, now)?;
    assert_eq!(core.wake_counters.frames_emitted, 1);
    let frame_packets = decode_packets(port.take_packets())?;
    let frame = frame_packets.iter().find_map(|message| match message {
        protocol::WorkerMessage::Frame {
            sensor_clock_us,
            width,
            height,
            pixels,
            ..
        } => Some((*sensor_clock_us, *width, *height, pixels.clone())),
        _ => None,
    });
    assert_eq!(frame, Some((500, 2, 2, vec![0, 1, 2, 0])));

    assert_eq!(
        core.begin_batch(&mut port, ReplayTime::from_nanoseconds(1_000_000))?,
        ReplayBatchStep::Staged
    );
    let second_now = ReplayTime::from_nanoseconds(1_000_000);
    assert_eq!(
        core.pacing_step(&mut port, second_now)?,
        ReplayPacingDecision::Ready
    );
    let deadline = core.timeline.pacing_deadline(1_000).nanoseconds();
    let ready_now = ReplayTime::from_nanoseconds(deadline);
    assert_eq!(
        core.pacing_step(&mut port, ready_now)?,
        ReplayPacingDecision::Ready
    );
    core.finish_pacing(&mut port, ready_now)?;
    assert_eq!(core.total_events, 3);
    assert_eq!(core.total_triggers, 1);
    assert_eq!(
        core.begin_batch(&mut port, ready_now)?,
        ReplayBatchStep::Exhausted
    );
    assert_eq!(core.timeline.source, SourceState::Exhausted);
    core.finish_loop(&mut port, ready_now)?;
    let messages = decode_packets(port.take_packets())?;
    let diagnostics = messages.iter().find_map(|message| match message {
        protocol::WorkerMessage::Diagnostics(diagnostics) => {
            Some((diagnostics.total_events, diagnostics.sensor_clock_us))
        }
        _ => None,
    });
    assert!(diagnostics.is_some());
    assert_eq!(core.wake_counters.frames_emitted, 1);
    Ok(())
}

#[test]
fn export_lifecycle_fences_stale_completions_and_cancellation()
-> Result<(), Box<dyn std::error::Error>> {
    let mut port = MockPort::new("/sim/source.mcap", 0, 1_000);
    let mut core = ReplayCore::new(core_init(7, 0, 1_000, false, ReplayTime::ZERO))?;
    let now = ReplayTime::ZERO;

    let missing_filters = replay_command(
        7,
        10,
        "/sim/source.mcap",
        ReplayOperation::ExportClip {
            start_us: 0,
            end_us_exclusive: 1_000,
            clip_mode: wire::ClipExportMode::FilteredDerived,
            output_path: Some("/sim/clip.mcap".to_owned()),
            filters: Vec::new(),
        },
    );
    core.handle_replay_command(&mut port, now, missing_filters)?;
    let result = decode_packets(port.take_packets())?
        .pop()
        .ok_or("missing replay result packet")?;
    let protocol::WorkerMessage::ReplayResult { message, .. } = result else {
        return Err("expected replay result".into());
    };
    assert_eq!(
        message.as_deref(),
        Some("filtered exports require at least one explicit filter")
    );
    assert!(!core.export.is_active());

    let start_export = |request_id: u64| {
        replay_command(
            7,
            request_id,
            "/sim/source.mcap",
            ReplayOperation::ExportClip {
                start_us: 0,
                end_us_exclusive: 1_000,
                clip_mode: wire::ClipExportMode::OriginalEvents,
                output_path: Some(format!("/sim/clip-{request_id}.mcap")),
                filters: Vec::new(),
            },
        )
    };
    core.handle_replay_command(&mut port, now, start_export(11))?;
    assert_eq!(
        core.export,
        ReplayExportLifecycle::Active {
            request_id: 11,
            generation: 7,
            cancelled: false,
        }
    );
    assert_eq!(port.export_started.len(), 1);
    let started = port
        .export_started
        .first()
        .ok_or("missing export start request")?;
    assert_eq!(started.clip_mode, ReplayClipMode::OriginalEvents);
    port.take_packets();

    let cancel = protocol::encode_export_cancel(7, 11)?;
    let cancel_message = decode_control(&cancel)?;
    core.handle_control_event(&mut port, now, ReplayControlEvent::Message(cancel_message))?;
    assert!(port.export_cancelled);
    assert_eq!(
        core.export,
        ReplayExportLifecycle::Active {
            request_id: 11,
            generation: 7,
            cancelled: true,
        }
    );
    core.handle_export_completion(ReplayExportCompletion {
        request_id: 11,
        result: Ok(()),
    })?;
    assert_eq!(core.export, ReplayExportLifecycle::Idle);

    core.handle_replay_command(&mut port, now, start_export(12))?;
    assert_eq!(core.export.request_id(), Some(12));
    core.handle_export_completion(ReplayExportCompletion {
        request_id: 11,
        result: Ok(()),
    })?;
    assert_eq!(core.export.request_id(), Some(12));
    let Err(failure) = core.handle_export_completion(ReplayExportCompletion {
        request_id: 12,
        result: Err(ReplayExportChildError::new("disk full")),
    }) else {
        return Err("expected export failure".into());
    };
    let ReplayError::ExportChild(child) = &failure else {
        return Err(format!("unexpected export error: {failure}").into());
    };
    assert_eq!(child.message(), "disk full");
    assert_eq!(failure.to_string(), "clip export failed: disk full");
    assert_eq!(core.export, ReplayExportLifecycle::Idle);

    core.handle_replay_command(&mut port, now, start_export(13))?;
    let relocate = replay_command(
        7,
        14,
        "/sim/relocated.mcap",
        ReplayOperation::RelocateSource,
    );
    core.handle_replay_command(&mut port, now, relocate)?;
    let result = decode_packets(port.take_packets())?
        .pop()
        .ok_or("missing replay result packet")?;
    let protocol::WorkerMessage::ReplayResult { message, .. } = result else {
        return Err("expected replay result".into());
    };
    assert_eq!(
        message.as_deref(),
        Some("cannot relocate the replay source while a clip export is active")
    );
    core.close_export(&mut port)?;
    assert_eq!(core.export, ReplayExportLifecycle::Idle);
    Ok(())
}

#[test]
fn relocation_failure_is_transactional_and_success_updates_snapshot()
-> Result<(), Box<dyn std::error::Error>> {
    let mut port = MockPort::new("/sim/source.mcap", 0, 1_000);
    let mut core = ReplayCore::new(core_init(7, 0, 1_000, false, ReplayTime::ZERO))?;
    let now = ReplayTime::ZERO;
    port.relocation_mismatch = true;
    let mismatch = replay_command(7, 20, "/sim/mismatch.mcap", ReplayOperation::RelocateSource);
    core.handle_replay_command(&mut port, now, mismatch)?;
    let result = decode_packets(port.take_packets())?
        .pop()
        .ok_or("missing replay result packet")?;
    let protocol::WorkerMessage::ReplayResult { message, .. } = result else {
        return Err("expected replay result".into());
    };
    assert_eq!(
        message.as_deref(),
        Some("relocated recording does not match the active replay source")
    );
    assert_eq!(core.source_path, Path::new("/sim/source.mcap"));
    assert_eq!(core.source_label, "/sim/source.mcap");

    port.preview_reset_failure = true;
    port.relocation_mismatch = false;
    let reset_failure = replay_command(
        7,
        21,
        "/sim/relocated.mcap",
        ReplayOperation::RelocateSource,
    );
    let Err(error) = core.handle_replay_command(&mut port, now, reset_failure) else {
        return Err("expected preview reset failure".into());
    };
    let ReplayError::PreviewReset(ReplayPortError::ValidatePreviewReset(cause)) = &error else {
        return Err(format!("unexpected relocation error: {error}").into());
    };
    assert_eq!(cause.to_string(), "preview reset rejected");
    assert_eq!(
        error.to_string(),
        "replay preview reset failed: preview reset validation failed: preview reset rejected"
    );
    assert_eq!(core.source_path, Path::new("/sim/source.mcap"));

    port.preview_reset_failure = false;
    port.relocation_mismatch = false;
    let relocated = replay_command(
        7,
        22,
        "/sim/relocated.mcap",
        ReplayOperation::RelocateSource,
    );
    core.handle_replay_command(&mut port, now, relocated)?;
    assert_eq!(core.source_path, Path::new("/sim/relocated.mcap"));
    assert_eq!(core.source_label, "/sim/relocated.mcap");
    let messages = decode_packets(port.take_packets())?;
    let result = messages
        .into_iter()
        .find_map(|message| match message {
            protocol::WorkerMessage::ReplayResult {
                outcome,
                snapshot,
                request_id: 22,
                ..
            } => Some((outcome, snapshot)),
            _ => None,
        })
        .ok_or("missing replay result")?;
    let (outcome, snapshot) = result;
    assert_eq!(outcome, wire::ReplayAnalysisOutcomeKind::Applied);
    let snapshot = snapshot.ok_or("missing replay snapshot")?;
    assert_eq!(snapshot.source_path, "/sim/relocated.mcap");
    Ok(())
}

#[test]
fn configuration_and_control_events_match_replay_contract() -> Result<(), Box<dyn std::error::Error>>
{
    let mut port = MockPort::new("/sim/source.mcap", 0, 1_000);
    let mut core = ReplayCore::new(core_init(7, 0, 1_000, false, ReplayTime::ZERO))?;
    let now = ReplayTime::ZERO;

    let request = protocol::DisplayConfigurationRequest {
        session_generation: 7,
        request_id: 2,
        acknowledged_request_id: 0,
        visualization: VisualizationSettings {
            target_fps: 60,
            accumulation_ms: 80,
            ..VisualizationSettings::default()
        },
        runtime_state_unchanged: true,
    };
    core.handle_configuration(&mut port, now, request)?;
    let messages = decode_packets(port.take_packets())?;
    let applied = messages.iter().any(|message| {
        matches!(
            message,
            protocol::WorkerMessage::Configuration { request_id: 2, .. }
        )
    });
    assert!(applied);
    assert_eq!(core.target_fps, 60.0);
    assert_eq!(core.accumulation_ms, 80);
    assert_eq!(core.frame_interval, Duration::from_secs_f64(1.0 / 60.0));

    let pause = protocol::encode_command(wire::CommandKind::PausePreview)?;
    let message = decode_control(&pause)?;
    assert_eq!(
        core.handle_control_event(&mut port, now, ReplayControlEvent::Message(message))?,
        ReplayControlAction::Continue
    );
    assert!(core.preview_runtime.is_paused());
    assert_eq!(core.immediate, ImmediateFrame::NotRequested);

    let resume = protocol::encode_command(wire::CommandKind::ResumePreview)?;
    let message = decode_control(&resume)?;
    assert_eq!(
        core.handle_control_event(&mut port, now, ReplayControlEvent::Message(message))?,
        ReplayControlAction::Continue
    );
    assert!(!core.preview_runtime.is_paused());
    assert_eq!(core.immediate, ImmediateFrame::Requested);

    let shutdown = protocol::encode_command(wire::CommandKind::Shutdown)?;
    let message = decode_control(&shutdown)?;
    assert_eq!(
        core.handle_control_event(&mut port, now, ReplayControlEvent::Message(message))?,
        ReplayControlAction::Stop
    );
    let recording = protocol::encode_command(wire::CommandKind::StartRecording)?;
    let message = decode_control(&recording)?;
    assert_eq!(
        core.handle_control_event(&mut port, now, ReplayControlEvent::Message(message))?,
        ReplayControlAction::Continue
    );
    let packets = port.take_packets();
    let messages = decode_packets(packets)?;
    let error = messages.into_iter().find_map(|message| match message {
        protocol::WorkerMessage::Error { category, message } => Some((category, message)),
        _ => None,
    });
    assert_eq!(
        error,
        Some((
            native_replay::replay_protocol::DiagnosticCategory::Recording,
            "recording is unavailable during replay".to_owned()
        ))
    );
    Ok(())
}

#[test]
fn output_queue_enforces_byte_count_replace_latest_and_deadlines()
-> Result<(), Box<dyn std::error::Error>> {
    let limits = OutputLimits {
        control_count_limit: 2,
        control_byte_limit: 8,
        stall_timeout: Duration::from_secs(3),
        drain_timeout: Duration::from_secs(1),
    };
    let mut queue = OutputQueue::new(limits);
    queue.enqueue_control(vec![1, 2, 3])?;
    queue.enqueue_control(vec![4, 5, 6, 7])?;
    assert_eq!(queue.queued_control_count(), 2);
    assert_eq!(queue.queued_control_bytes(), 7);
    assert_eq!(queue.peak_control_count(), 2);
    assert_eq!(queue.peak_control_bytes(), 7);
    assert_eq!(
        queue.enqueue_control(vec![8]),
        Err(OutputError::ControlQueueFull)
    );
    let mut byte_queue = OutputQueue::new(limits);
    byte_queue.enqueue_control(vec![1, 2, 3, 4])?;
    assert_eq!(
        byte_queue.enqueue_control(vec![5, 6, 7, 8, 9]),
        Err(OutputError::ControlByteLimitExceeded)
    );

    queue.offer_frame(vec![9, 9])?;
    assert!(queue.has_frame());
    queue.offer_frame(vec![8, 8])?;
    assert_eq!(queue.dropped_frames(), 1);
    queue.discard_frame();
    assert_eq!(queue.dropped_frames(), 2);
    assert!(!queue.has_frame());
    queue.offer_piezo(vec![7])?;
    queue.offer_lvdt(vec![6])?;
    assert!(queue.has_lvdt());
    queue.offer_lvdt(vec![5])?;
    queue.close(ReplayTime::from_nanoseconds(1_000));
    let deadline = queue
        .write_deadline(ReplayTime::from_nanoseconds(4_000_000_000))
        .nanoseconds();
    assert_eq!(deadline, 1_000_001_000);
    assert_eq!(
        queue.drain_deadline(),
        Some(ReplayTime::from_nanoseconds(1_000_001_000))
    );
    let first = queue.next_packet().ok_or("missing first control packet")?;
    assert_eq!(first.bytes, vec![1, 2, 3]);
    assert_eq!(queue.queued_control_bytes(), 4);
    let second = queue.next_packet().ok_or("missing second control packet")?;
    assert_eq!(second.bytes, vec![4, 5, 6, 7]);
    let third = queue.next_packet().ok_or("missing piezo packet")?;
    assert_eq!(third.bytes, vec![7]);
    let fourth = queue.next_packet().ok_or("missing lvdt packet")?;
    assert_eq!(fourth.bytes, vec![5]);
    assert_eq!(fourth.kind, native_replay::replay_core::OutputPacketKind::Lvdt);
    assert_eq!(queue.next_packet(), None);
    assert!(queue.is_empty());
    assert!(queue.is_closed());

    let mut failed = OutputQueue::new(limits);
    failed.enqueue_control(vec![1, 2])?;
    failed.offer_frame(vec![3])?;
    failed.offer_lvdt(vec![4])?;
    let recorded = failed.record_failure("protocol output failed: stalled".to_owned());
    assert_eq!(recorded, "protocol output failed: stalled");
    assert_eq!(failed.failed(), Some("protocol output failed: stalled"));
    assert!(failed.is_empty());
    assert!(!failed.has_lvdt());
    assert!(failed.is_closed());
    assert_eq!(
        failed.enqueue_control(vec![1]),
        Err(OutputError::Failed(
            "protocol output failed: stalled".to_owned()
        ))
    );
    failed.append_failure_note(recorded, "worker wake receiver is disconnected");
    assert_eq!(
        failed.failed(),
        Some(
            "protocol output failed: stalled; worker notification failed: worker wake receiver is disconnected"
        )
    );
    Ok(())
}

#[test]
fn timeline_pacing_diagnostics_and_wait_plan_are_deterministic()
-> Result<(), Box<dyn std::error::Error>> {
    let delay = pacing_delay(0, 1_000_000, 1.0);
    assert_eq!(delay, Duration::from_secs(1));
    let fast = pacing_delay(0, 1_000_000, 2.0);
    assert_eq!(fast, Duration::from_millis(500));
    let timeline = TimelineState {
        playback_start_us: 100,
        playback_end_us: 1_000,
        playback_loop: false,
        cursor_us: 100,
        delivered_endpoint_us: None,
        playback: Playback::Playing,
        rate: 1.0,
        pacing_anchor_us: 100,
        pacing_anchor_at: ReplayTime::ZERO,
        source: SourceState::Active,
        navigation_generation: 0,
        selection: PlaybackSelection::OutPointExclusive {
            out_point_us_exclusive: 501,
        },
    };
    assert_eq!(timeline.playback_range(0, 2_000), (100, 500));
    assert_eq!(timeline.pacing_deadline(600).nanoseconds(), 500_000);
    let runtime = PreviewRuntime::RunningDirty;
    assert!(!frame_due(
        &runtime,
        native_replay::replay_core::ImmediateFrame::NotRequested,
        ReplayTime::from_nanoseconds(100),
        ReplayTime::from_nanoseconds(50)
    ));
    assert!(frame_due(
        &runtime,
        native_replay::replay_core::ImmediateFrame::NotRequested,
        ReplayTime::from_nanoseconds(100),
        ReplayTime::from_nanoseconds(150)
    ));
    assert_eq!(
        replay_wait_plan(
            native_replay::replay_core::ImmediateFrame::NotRequested,
            Playback::Playing,
            false,
            SourceState::Active,
            &runtime,
            ReplayTime::from_nanoseconds(100),
            ReplayTime::from_nanoseconds(50)
        ),
        ReplayWaitPlan::Immediate
    );
    assert_eq!(
        replay_wait_plan(
            native_replay::replay_core::ImmediateFrame::NotRequested,
            Playback::Paused,
            false,
            SourceState::Exhausted,
            &PreviewRuntime::RunningClean,
            ReplayTime::from_nanoseconds(100),
            ReplayTime::from_nanoseconds(50)
        ),
        ReplayWaitPlan::Idle
    );
    let mut core = ReplayCore::new(core_init(
        7,
        0,
        1_000,
        false,
        ReplayTime::from_nanoseconds(10),
    ))?;
    let now = ReplayTime::from_nanoseconds(10);
    core.diagnostics.request(now, DiagnosticsPriority::Forced);
    let ticket = core
        .diagnostics
        .take(now)
        .ok_or("missing initial diagnostics ticket")?;
    core.diagnostics.complete(now, ticket);
    core.diagnostics
        .request(now, DiagnosticsPriority::Coalesced);
    assert_eq!(
        core.diagnostics.pending_deadline(),
        Some(ReplayTime::from_nanoseconds(150_000_010))
    );
    Ok(())
}

fn lvdt_timeline(
    samples: Vec<LvdtReplaySample>,
    source_sample_count: u64,
) -> LvdtReplayTimeline {
    LvdtReplayTimeline {
        channel: (source_sample_count > 0).then_some(LvdtChannel::Three),
        samples,
        source_sample_count,
        ..LvdtReplayTimeline::default()
    }
}

fn lvdt_samples(times: &[u64]) -> Vec<LvdtReplaySample> {
    times
        .iter()
        .map(|&sensor_time_us| LvdtReplaySample {
            sensor_time_us,
            voltage_v: 0.5,
        })
        .collect()
}

fn emit_lvdt_frame_at(
    core: &mut ReplayCore,
    port: &mut MockPort,
    cursor_us: u64,
) -> Result<(), Box<dyn std::error::Error>> {
    core.timeline.cursor_us = cursor_us;
    port.preview_clock_us = Some(cursor_us);
    core.preview_runtime.set_data(true);
    core.preview_runtime.mark_dirty();
    core.emit_frame(port, ReplayTime::ZERO)?;
    Ok(())
}

fn take_lvdt_batches(
    port: &mut MockPort,
) -> Result<Vec<ReplayLvdtBatch>, Box<dyn std::error::Error>> {
    Ok(decode_packets(port.take_packets())?
        .into_iter()
        .filter_map(|message| match message {
            protocol::WorkerMessage::ReplayLvdt(batch) => Some(batch),
            _ => None,
        })
        .collect())
}

fn lvdt_times(batch: &ReplayLvdtBatch) -> Vec<u64> {
    batch
        .samples
        .iter()
        .map(|sample| sample.sensor_time_us)
        .collect()
}

#[test]
fn lvdt_reset_batches_report_absent_and_unanchored_status()
-> Result<(), Box<dyn std::error::Error>> {
    let mut port = MockPort::new("/sim/source.mcap", 0, 1_000);
    let mut core = ReplayCore::new(core_init(7, 0, 1_000, false, ReplayTime::ZERO))?;
    emit_lvdt_frame_at(&mut core, &mut port, 100)?;
    let batches = take_lvdt_batches(&mut port)?;
    let first = batches.first().ok_or("missing absent LVDT reset")?;
    assert_eq!(first.generation, 7);
    assert_eq!(first.sequence, 0);
    assert!(first.reset);
    assert_eq!(first.status, ReplayLvdtStatus::Absent);
    assert_eq!(first.channel, None);
    assert!(first.samples.is_empty());

    let mut init = core_init(7, 0, 1_000, false, ReplayTime::ZERO);
    init.lvdt_timeline = lvdt_timeline(Vec::new(), 3);
    let mut core = ReplayCore::new(init)?;
    emit_lvdt_frame_at(&mut core, &mut port, 100)?;
    let batches = take_lvdt_batches(&mut port)?;
    let first = batches.first().ok_or("missing unanchored LVDT reset")?;
    assert_eq!(first.generation, 7);
    assert_eq!(first.sequence, 0);
    assert!(first.reset);
    assert_eq!(first.status, ReplayLvdtStatus::Unanchored);
    assert_eq!(first.channel, Some(LvdtChannel::Three));
    assert!(first.samples.is_empty());
    Ok(())
}

#[test]
fn lvdt_aligned_playback_bounds_lookback_and_catches_up_backlog_without_duplicates()
-> Result<(), Box<dyn std::error::Error>> {
    let samples = (0_u64..9_000)
        .map(|sensor_time_us| LvdtReplaySample {
            sensor_time_us,
            voltage_v: 0.5,
        })
        .collect::<Vec<_>>();
    let mut init = core_init(7, 0, 10_000, false, ReplayTime::ZERO);
    init.lvdt_timeline = lvdt_timeline(samples.clone(), 9_000);
    let mut port = MockPort::new("/sim/source.mcap", 0, 10_000);
    let mut core = ReplayCore::new(init)?;
    emit_lvdt_frame_at(&mut core, &mut port, 8_999)?;
    let batches = take_lvdt_batches(&mut port)?;
    let reset = batches.first().ok_or("missing aligned reset batch")?;
    assert_eq!(reset.generation, 7);
    assert_eq!(reset.sequence, 0);
    assert!(reset.reset);
    assert_eq!(reset.status, ReplayLvdtStatus::Aligned);
    assert_eq!(reset.channel, Some(LvdtChannel::Three));
    assert_eq!(reset.samples.len(), 9_000);
    assert_eq!(
        reset.samples.first().map(|sample| sample.sensor_time_us),
        Some(0)
    );
    assert_eq!(
        reset.samples.last().map(|sample| sample.sensor_time_us),
        Some(8_999)
    );
    emit_lvdt_frame_at(&mut core, &mut port, 8_999)?;
    assert!(take_lvdt_batches(&mut port)?.is_empty());

    let mut init = core_init(7, 0, 10_000, false, ReplayTime::ZERO);
    init.lvdt_timeline = lvdt_timeline(samples, 9_000);
    let mut core = ReplayCore::new(init)?;
    emit_lvdt_frame_at(&mut core, &mut port, 0)?;
    let reset_batches = take_lvdt_batches(&mut port)?;
    let reset = reset_batches
        .first()
        .ok_or("missing forward reset batch")?;
    assert!(reset.reset);
    assert_eq!(reset.sequence, 0);
    assert_eq!(lvdt_times(reset), vec![0]);
    emit_lvdt_frame_at(&mut core, &mut port, 8_999)?;
    let first_backlog_batches = take_lvdt_batches(&mut port)?;
    let first_backlog = first_backlog_batches
        .first()
        .ok_or("missing first backlog batch")?;
    assert!(!first_backlog.reset);
    assert_eq!(first_backlog.sequence, 1);
    assert_eq!(first_backlog.channel, Some(LvdtChannel::Three));
    assert_eq!(first_backlog.samples.len(), 8_192);
    assert_eq!(
        first_backlog
            .samples
            .first()
            .map(|sample| sample.sensor_time_us),
        Some(1)
    );
    assert_eq!(
        first_backlog
            .samples
            .last()
            .map(|sample| sample.sensor_time_us),
        Some(8_192)
    );
    emit_lvdt_frame_at(&mut core, &mut port, 8_999)?;
    let remaining_batches = take_lvdt_batches(&mut port)?;
    let remaining = remaining_batches
        .first()
        .ok_or("missing remaining backlog batch")?;
    assert!(!remaining.reset);
    assert_eq!(remaining.sequence, 2);
    assert_eq!(remaining.channel, Some(LvdtChannel::Three));
    assert_eq!(remaining.samples.len(), 807);
    assert_eq!(
        remaining
            .samples
            .first()
            .map(|sample| sample.sensor_time_us),
        Some(8_193)
    );
    assert_eq!(
        remaining
            .samples
            .last()
            .map(|sample| sample.sensor_time_us),
        Some(8_999)
    );
    emit_lvdt_frame_at(&mut core, &mut port, 8_999)?;
    assert!(take_lvdt_batches(&mut port)?.is_empty());
    let mut emitted = lvdt_times(reset);
    emitted.extend(lvdt_times(first_backlog));
    emitted.extend(lvdt_times(remaining));
    let expected = (0_u64..9_000).collect::<Vec<_>>();
    assert_eq!(emitted, expected);
    Ok(())
}

#[test]
fn lvdt_aligned_reset_lookback_uses_wide_window_and_caps_newest_samples()
-> Result<(), Box<dyn std::error::Error>> {
    let mut port = MockPort::new("/sim/source.mcap", 0, 10_000_000);

    let times = (0_u64..30_000)
        .map(|index| index * 100)
        .collect::<Vec<_>>();
    let mut init = core_init(7, 0, 10_000_000, false, ReplayTime::ZERO);
    init.lvdt_timeline = lvdt_timeline(lvdt_samples(&times), 30_000);
    let mut core = ReplayCore::new(init)?;
    emit_lvdt_frame_at(&mut core, &mut port, 2_999_900)?;
    let batches = take_lvdt_batches(&mut port)?;
    let reset = batches.first().ok_or("missing wide-window reset batch")?;
    assert!(reset.reset);
    assert_eq!(reset.samples.len(), 30_000);
    assert_eq!(
        reset.samples.first().map(|sample| sample.sensor_time_us),
        Some(0)
    );
    assert_eq!(
        reset.samples.last().map(|sample| sample.sensor_time_us),
        Some(2_999_900)
    );

    let times = (0_u64..40_000)
        .map(|index| index * 100)
        .collect::<Vec<_>>();
    let mut init = core_init(7, 0, 10_000_000, false, ReplayTime::ZERO);
    init.lvdt_timeline = lvdt_timeline(lvdt_samples(&times), 40_000);
    let mut core = ReplayCore::new(init)?;
    emit_lvdt_frame_at(&mut core, &mut port, 3_999_900)?;
    let batches = take_lvdt_batches(&mut port)?;
    let reset = batches.first().ok_or("missing capped reset batch")?;
    assert!(reset.reset);
    assert_eq!(reset.samples.len(), 32_768);
    assert_eq!(
        reset.samples.first().map(|sample| sample.sensor_time_us),
        Some(723_200)
    );
    assert_eq!(
        reset.samples.last().map(|sample| sample.sensor_time_us),
        Some(3_999_900)
    );
    Ok(())
}

#[test]
fn lvdt_aligned_resets_on_navigation_backward_cursor_seek_and_loop()
-> Result<(), Box<dyn std::error::Error>> {
    let samples = lvdt_samples(&[0, 100, 150, 200, 250, 300]);
    let mut init = core_init(7, 0, 1_000, false, ReplayTime::ZERO);
    init.lvdt_timeline = lvdt_timeline(samples, 6);
    let mut port = MockPort::new("/sim/source.mcap", 0, 1_000);
    let mut core = ReplayCore::new(init)?;
    emit_lvdt_frame_at(&mut core, &mut port, 180)?;
    let batches = take_lvdt_batches(&mut port)?;
    let first = batches.first().ok_or("missing initial LVDT reset")?;
    assert!(first.reset);
    assert_eq!(first.generation, 7);
    assert_eq!(first.sequence, 0);
    assert_eq!(first.status, ReplayLvdtStatus::Aligned);
    assert_eq!(lvdt_times(first), vec![0, 100, 150]);
    emit_lvdt_frame_at(&mut core, &mut port, 260)?;
    let batches = take_lvdt_batches(&mut port)?;
    let second = batches.first().ok_or("missing forward LVDT batch")?;
    assert!(!second.reset);
    assert_eq!(second.sequence, 1);
    assert_eq!(lvdt_times(second), vec![200, 250]);
    emit_lvdt_frame_at(&mut core, &mut port, 260)?;
    assert!(take_lvdt_batches(&mut port)?.is_empty());
    emit_lvdt_frame_at(&mut core, &mut port, 400)?;
    let batches = take_lvdt_batches(&mut port)?;
    let third = batches.first().ok_or("missing final forward LVDT batch")?;
    assert!(!third.reset);
    assert_eq!(third.sequence, 2);
    assert_eq!(lvdt_times(third), vec![300]);

    emit_lvdt_frame_at(&mut core, &mut port, 120)?;
    let batches = take_lvdt_batches(&mut port)?;
    let backward = batches
        .first()
        .ok_or("missing backward cursor LVDT reset")?;
    assert!(backward.reset);
    assert_eq!(backward.sequence, 3);
    assert_eq!(lvdt_times(backward), vec![0, 100]);
    emit_lvdt_frame_at(&mut core, &mut port, 400)?;
    let batches = take_lvdt_batches(&mut port)?;
    let caught_up = batches
        .first()
        .ok_or("missing LVDT batch after backward reset")?;
    assert!(!caught_up.reset);
    assert_eq!(caught_up.sequence, 4);
    assert_eq!(lvdt_times(caught_up), vec![150, 200, 250, 300]);

    let seek = replay_command(
        7,
        1,
        "/sim/source.mcap",
        ReplayOperation::Seek {
            sensor_time_us: 150,
        },
    );
    core.handle_replay_command(&mut port, ReplayTime::ZERO, seek)?;
    port.take_packets();
    emit_lvdt_frame_at(&mut core, &mut port, 150)?;
    let batches = take_lvdt_batches(&mut port)?;
    let sought = batches.first().ok_or("missing seek LVDT reset")?;
    assert!(sought.reset);
    assert_eq!(sought.sequence, 5);
    assert_eq!(sought.generation, 7);
    assert_eq!(lvdt_times(sought), vec![0, 100, 150]);

    core.loop_to(&mut port, ReplayTime::ZERO, 0)?;
    port.take_packets();
    emit_lvdt_frame_at(&mut core, &mut port, 0)?;
    let batches = take_lvdt_batches(&mut port)?;
    let looped = batches.first().ok_or("missing loop LVDT reset")?;
    assert!(looped.reset);
    assert_eq!(looped.sequence, 6);
    assert_eq!(looped.generation, 7);
    assert_eq!(lvdt_times(looped), vec![0]);
    Ok(())
}
