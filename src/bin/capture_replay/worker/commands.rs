use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use event_filters::FilterSpec;
use native_replay::NativeReplayReader;

use crate::{
    filter_state::{FilterChange, FilterState},
    protocol::{self, ReplayCommand, ReplayOperation, ReplaySnapshot},
    replay_clip,
    session::panic_message,
    timeline::{FrameDisposition, ImmediateFrame, Playback, PositionReset, SourceState},
};

use super::{DiagnosticsPriority, Worker};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EventAction {
    Continue,
    Stop,
}

struct ExportCompletion {
    request_id: u64,
    result: Result<(), String>,
}

pub(super) struct ActiveExport {
    pub(super) request_id: u64,
    pub(super) cancel: Arc<AtomicBool>,
    finished: mpsc::Receiver<ExportCompletion>,
    handle: Option<thread::JoinHandle<Result<(), String>>>,
}

fn merge_export_results(
    completion: Result<(), String>,
    thread: Result<(), String>,
) -> Result<(), String> {
    match (completion, thread) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
        (Err(completion), Err(thread)) => {
            if completion == thread {
                Err(completion)
            } else {
                Err(format!("{completion}; {thread}"))
            }
        }
    }
}

fn export_receipt(receipt: replay_clip::ClipReceipt) -> protocol::ExportReceipt {
    protocol::ExportReceipt {
        clip_type: match receipt.clip_type {
            replay_clip::ClipMode::OriginalEvents => protocol::wire::ClipExportMode::OriginalEvents,
            replay_clip::ClipMode::FilteredDerived => {
                protocol::wire::ClipExportMode::FilteredDerived
            }
        },
        input_path: receipt.input_identity.path,
        input_device: receipt.input_identity.device,
        input_inode: receipt.input_identity.inode,
        input_size_bytes: receipt.input_identity.size_bytes,
        input_modified_ns: receipt.input_identity.modified_ns,
        input_capture_id: receipt.input_identity.capture_id,
        output_path: receipt.output_path.to_string_lossy().into_owned(),
        start_sensor_time_us: receipt.start_sensor_time_us,
        end_sensor_time_us_exclusive: u128::from(receipt.end_sensor_time_us_exclusive),
        events_written: receipt.events_written,
        triggers_written: receipt.triggers_written,
        decoded_sensor_bytes: receipt.decoded_sensor_bytes,
        output_payload_bytes: receipt.output_payload_bytes,
        output_file_bytes: receipt.output_file_bytes,
        applied_filters_json: receipt.applied_filters_json,
    }
}

impl Worker {
    pub(super) fn handle_replay(&mut self, command: ReplayCommand) -> Result<(), String> {
        let ReplayCommand {
            generation,
            request_id,
            source_generation,
            input_path,
            operation,
        } = command;
        if generation != self.source.generation {
            return self.send_rejected(
                generation,
                request_id,
                "replay session generation is stale",
            );
        }
        if source_generation != 0 && source_generation != self.source.generation {
            return self.send_rejected(generation, request_id, "replay source generation is stale");
        }
        let Some(input_path) = input_path.as_deref() else {
            return self.send_rejected(
                generation,
                request_id,
                "replay request source path is missing",
            );
        };
        let requested_path = Path::new(input_path);
        let canonical = requested_path
            .canonicalize()
            .unwrap_or_else(|_| requested_path.to_path_buf());
        if !matches!(operation, ReplayOperation::RelocateSource)
            && canonical != self.source.source_path
        {
            return self.send_rejected(
                generation,
                request_id,
                "replay request source path does not match the active recording",
            );
        }
        match operation {
            ReplayOperation::SetPlaybackLoop { enabled } => {
                if enabled {
                    let (start_us, end_us) = self.playback_range();
                    if self.timeline.playback.is_playing()
                        && (self.timeline.cursor_us < start_us
                            || self.timeline.cursor_us >= end_us
                            || self.timeline.source == SourceState::Exhausted)
                    {
                        self.validate_position_reset()?;
                        self.timeline.playback_loop = enabled;
                        return self.apply_seek(request_id, start_us, start_us);
                    }
                } else if self.timeline.source == SourceState::Exhausted
                    && self.timeline.cursor_us < self.timeline.playback_end_us
                {
                    self.validate_position_reset()?;
                    self.timeline.playback_loop = enabled;
                    return self.apply_seek(
                        request_id,
                        self.timeline.cursor_us,
                        self.timeline.cursor_us,
                    );
                }
                self.timeline.playback_loop = enabled;
                self.send_applied(request_id, false)
            }
            ReplayOperation::SetPlayback { playing } => {
                let (playback_start_us, playback_end_us) = self.active_playback_bounds();
                if playing
                    && (self.timeline.source == SourceState::Exhausted
                        || self.timeline.cursor_us >= playback_end_us
                        || (self.timeline.playback_loop
                            && self.timeline.cursor_us < playback_start_us))
                {
                    self.validate_position_reset()?;
                    self.timeline.playback = Playback::Playing;
                    return self.apply_seek(request_id, playback_start_us, playback_start_us);
                }
                self.timeline.playback = Playback::from_playing(playing);
                if self.timeline.playback.is_playing() {
                    self.timeline.reset_pacing();
                    self.render.immediate = ImmediateFrame::Requested;
                }
                self.send_applied(request_id, false)
            }
            ReplayOperation::SetRate { rate } => {
                if !rate.is_finite()
                    || !(protocol::MIN_PLAYBACK_RATE..=protocol::MAX_PLAYBACK_RATE).contains(&rate)
                {
                    return self.send_rejected(
                        generation,
                        request_id,
                        "playback rate is outside the supported range",
                    );
                }
                self.timeline.rate = rate;
                self.timeline.reset_pacing();
                self.send_applied(request_id, false)
            }
            ReplayOperation::Seek { sensor_time_us } => {
                self.apply_seek(request_id, sensor_time_us, sensor_time_us)
            }
            ReplayOperation::StepBackward {
                from_sensor_time_us,
                to_sensor_time_us,
            } => self.apply_step(request_id, false, from_sensor_time_us, to_sensor_time_us),
            ReplayOperation::StepForward {
                from_sensor_time_us,
                to_sensor_time_us,
            } => self.apply_step(request_id, true, from_sensor_time_us, to_sensor_time_us),
            ReplayOperation::SetInPoint { sensor_time_us } => {
                if !(self.source.start_us..=self.source.end_us).contains(&sensor_time_us) {
                    return self.send_rejected(
                        generation,
                        request_id,
                        "sensor time is outside the indexed recording bounds",
                    );
                }
                let selection = match self.timeline.selection.with_in_point(sensor_time_us) {
                    Ok(selection) => selection,
                    Err(_) => {
                        return self.send_rejected(
                            generation,
                            request_id,
                            "in point must precede the exclusive out point",
                        );
                    }
                };
                if self.timeline.playback_loop && self.timeline.playback.is_playing() {
                    let (start_us, end_us) = self.timeline.playback_range_with(
                        selection,
                        self.source.start_us,
                        self.source.end_us,
                    );
                    if self.timeline.cursor_us < start_us
                        || self.timeline.cursor_us >= end_us
                        || self.timeline.source == SourceState::Exhausted
                    {
                        self.validate_position_reset()?;
                        self.timeline.selection = selection;
                        return self.apply_seek(request_id, start_us, start_us);
                    }
                }
                self.timeline.selection = selection;
                self.send_applied(request_id, false)
            }
            ReplayOperation::SetOutPoint { end_us_exclusive } => {
                if !(u128::from(self.source.start_us) < end_us_exclusive
                    && end_us_exclusive <= u128::from(self.source.end_us) + 1)
                {
                    return self.send_rejected(
                        generation,
                        request_id,
                        "exclusive out point is outside the sensor-time range",
                    );
                }
                let selection = match self
                    .timeline
                    .selection
                    .with_out_point_exclusive(end_us_exclusive)
                {
                    Ok(selection) => selection,
                    Err(_) => {
                        return self.send_rejected(
                            generation,
                            request_id,
                            "exclusive out point must follow the in point",
                        );
                    }
                };
                if self.timeline.playback_loop && self.timeline.playback.is_playing() {
                    let (start_us, end_us) = self.timeline.playback_range_with(
                        selection,
                        self.source.start_us,
                        self.source.end_us,
                    );
                    if self.timeline.cursor_us < start_us
                        || self.timeline.cursor_us >= end_us
                        || self.timeline.source == SourceState::Exhausted
                    {
                        self.validate_position_reset()?;
                        self.timeline.selection = selection;
                        return self.apply_seek(request_id, start_us, start_us);
                    }
                }
                self.timeline.selection = selection;
                self.send_applied(request_id, false)
            }
            ReplayOperation::SetRange {
                start_us,
                end_us_exclusive,
            } => {
                if !(self.source.start_us <= start_us
                    && u128::from(start_us) < end_us_exclusive
                    && end_us_exclusive <= u128::from(self.source.end_us) + 1)
                {
                    return self.send_rejected(
                        generation,
                        request_id,
                        "half-open range must be nonempty and inside the indexed recording",
                    );
                }
                self.timeline.selection = protocol::PlaybackSelection::Committed(
                    protocol::SensorTimeRange::new(start_us, end_us_exclusive)
                        .map_err(|error| format!("invalid replay range: {error}"))?,
                );
                self.send_applied(request_id, false)
            }
            ReplayOperation::SelectRange {
                start_us,
                end_us_exclusive,
            } => {
                if !(self.source.start_us <= start_us
                    && u128::from(start_us) < end_us_exclusive
                    && end_us_exclusive <= u128::from(self.source.end_us) + 1)
                {
                    return self.send_rejected(
                        generation,
                        request_id,
                        "half-open range must be nonempty and inside the indexed recording",
                    );
                }
                let selection = protocol::PlaybackSelection::Committed(
                    protocol::SensorTimeRange::new(start_us, end_us_exclusive)
                        .map_err(|error| format!("invalid replay range: {error}"))?,
                );
                self.validate_position_reset()?;
                self.timeline.selection = selection;
                self.apply_seek(request_id, start_us, start_us)
            }
            ReplayOperation::SetFilters {
                filters,
                preserve_original_events,
            } => {
                if !preserve_original_events {
                    return self.send_rejected(
                        generation,
                        request_id,
                        "replay filters cannot replace original source events",
                    );
                }
                match self.filters.prepare(FilterChange::Set(filters)) {
                    Ok(next_filters) => self.refresh_after_filter_change(request_id, next_filters),
                    Err(error) => self.send_rejected(generation, request_id, &error),
                }
            }
            ReplayOperation::SetBypass {
                bypassed,
                preserve_original_events,
            } => {
                if !preserve_original_events {
                    return self.send_rejected(
                        generation,
                        request_id,
                        "filter bypass cannot replace original source events",
                    );
                }
                match self.filters.prepare(FilterChange::Bypass(bypassed)) {
                    Ok(next_filters) => self.refresh_after_filter_change(request_id, next_filters),
                    Err(error) => self.send_rejected(generation, request_id, &error),
                }
            }
            ReplayOperation::ResetFilters {
                preserve_original_events,
            } => {
                if !preserve_original_events {
                    return self.send_rejected(
                        generation,
                        request_id,
                        "filter reset cannot replace original source events",
                    );
                }
                match self.filters.prepare(FilterChange::Reset) {
                    Ok(next_filters) => self.refresh_after_filter_change(request_id, next_filters),
                    Err(error) => self.send_rejected(generation, request_id, &error),
                }
            }
            ReplayOperation::ExportClip {
                start_us,
                end_us_exclusive,
                clip_mode,
                output_path,
                filters,
            } => self.start_export(
                request_id,
                source_generation,
                start_us,
                end_us_exclusive,
                clip_mode,
                output_path.as_deref(),
                &filters,
            ),
            ReplayOperation::RelocateSource => self.relocate_source(request_id, requested_path),
        }
    }

    fn apply_step(
        &mut self,
        request_id: u64,
        forward: bool,
        from_sensor_time_us: u64,
        to_sensor_time_us: u64,
    ) -> Result<(), String> {
        let targets = self.source.reader.step_targets(self.timeline.cursor_us);
        let target = if forward {
            targets.next_us
        } else {
            targets.previous_us
        };
        if from_sensor_time_us != self.timeline.cursor_us || target != Some(to_sensor_time_us) {
            return self.send_rejected(
                self.source.generation,
                request_id,
                "step source or target does not match the acknowledged timeline",
            );
        }
        let Some(target) = target else {
            return self.send_rejected(
                self.source.generation,
                request_id,
                "step source or target does not match the acknowledged timeline",
            );
        };
        self.apply_seek(request_id, target, target)
    }

    fn relocate_source(&mut self, request_id: u64, requested_path: &Path) -> Result<(), String> {
        if self.export.active.is_some() {
            return self.send_rejected(
                self.source.generation,
                request_id,
                "cannot relocate the replay source while a clip export is active",
            );
        }
        let mut reader = match NativeReplayReader::open(requested_path) {
            Ok(reader) => reader,
            Err(error) => {
                return self.send_rejected(
                    self.source.generation,
                    request_id,
                    &format!("replay source relocation failed: {error}"),
                );
            }
        };
        let info = reader.info();
        if info.geometry.width() != self.source.width
            || info.geometry.height() != self.source.height
            || info.sensor_start_us != self.source.start_us
            || info.sensor_end_us != self.source.end_us
        {
            return self.send_rejected(
                self.source.generation,
                request_id,
                "relocated recording does not match the active replay source",
            );
        }
        let source_path = std::fs::canonicalize(&info.path).unwrap_or_else(|_| info.path.clone());
        let source_label = source_path.to_string_lossy().into_owned();
        let cursor_us = self
            .timeline
            .cursor_us
            .clamp(self.source.start_us, self.source.end_us);
        if let Err(error) = reader.seek(cursor_us) {
            return self.send_rejected(
                self.source.generation,
                request_id,
                &format!("replay seek failed: {error}"),
            );
        }
        self.validate_position_reset()?;
        self.reset_to_position(PositionReset {
            cursor_us,
            delivered_endpoint_us: cursor_us,
            immediate: ImmediateFrame::Requested,
            output_frame: FrameDisposition::Keep,
        })?;
        self.source.reader = reader;
        self.source.source_path = source_path;
        self.source.source_label = source_label;
        self.send_applied(request_id, false)
    }

    pub(super) fn loop_to(&mut self, start_us: u64) -> Result<(), String> {
        self.validate_position_reset()?;
        if let Err(error) = self.source.reader.seek(start_us) {
            return Err(format!("replay loop seek failed: {error}"));
        }
        self.reset_to_position(PositionReset {
            cursor_us: start_us,
            delivered_endpoint_us: start_us,
            immediate: ImmediateFrame::NotRequested,
            output_frame: FrameDisposition::Discard,
        })?;
        self.request_diagnostics(Instant::now(), DiagnosticsPriority::Forced)
    }

    fn apply_seek(
        &mut self,
        request_id: u64,
        target_us: u64,
        acknowledged_us: u64,
    ) -> Result<(), String> {
        if !(self.source.start_us..=self.source.end_us).contains(&target_us) {
            return self.send_rejected(
                self.source.generation,
                request_id,
                "sensor time is outside the indexed recording bounds",
            );
        }
        self.validate_position_reset()?;
        if let Err(error) = self.source.reader.seek(target_us) {
            return self.send_rejected(
                self.source.generation,
                request_id,
                &format!("replay seek failed: {error}"),
            );
        }
        self.reset_to_position(PositionReset {
            cursor_us: acknowledged_us,
            delivered_endpoint_us: acknowledged_us,
            immediate: ImmediateFrame::Requested,
            output_frame: FrameDisposition::Discard,
        })?;
        self.send_applied(request_id, true)
    }

    fn refresh_after_filter_change(
        &mut self,
        request_id: u64,
        next_filters: FilterState,
    ) -> Result<(), String> {
        let cursor_us = self.timeline.cursor_us;
        self.validate_position_reset()?;
        if let Err(error) = self.source.reader.seek(cursor_us) {
            return self.send_rejected(
                self.source.generation,
                request_id,
                &format!("replay seek failed: {error}"),
            );
        }
        self.reset_to_position(PositionReset {
            cursor_us,
            delivered_endpoint_us: cursor_us,
            immediate: ImmediateFrame::Requested,
            output_frame: FrameDisposition::Discard,
        })?;
        self.filters = next_filters;
        match self.source.reader.read_batch_into(&mut self.metrics.batch) {
            Ok(true) => {
                self.accept_batch()?;
            }
            Ok(false) => {}
            Err(error) => {
                return self.send_rejected(
                    self.source.generation,
                    request_id,
                    &format!("replay read failed: {error}"),
                );
            }
        }
        self.send_applied(request_id, true)
    }

    fn send_applied(&mut self, request_id: u64, temporal_state_reset: bool) -> Result<(), String> {
        let snapshot = self.snapshot();
        let packet = protocol::replay_result(
            self.source.generation,
            request_id,
            true,
            temporal_state_reset,
            None,
            Some(&snapshot),
        )?;
        self.output.send_control(packet)?;
        self.request_diagnostics(Instant::now(), DiagnosticsPriority::Forced)
    }

    #[allow(clippy::too_many_arguments)]
    fn start_export(
        &mut self,
        request_id: u64,
        source_generation: u64,
        start: u64,
        end: u128,
        clip_mode: protocol::wire::ClipExportMode,
        output: Option<&str>,
        requested_filters: &[FilterSpec],
    ) -> Result<(), String> {
        self.poll_export()?;
        if self.export.active.is_some() {
            return self.send_rejected(
                self.source.generation,
                request_id,
                "another clip export is already in progress",
            );
        }
        let Some(output) = output.filter(|path| !path.is_empty()) else {
            return self.send_rejected(
                self.source.generation,
                request_id,
                "clip export requires an output path",
            );
        };
        if source_generation != 0 && source_generation != self.source.generation {
            return self.send_rejected(
                self.source.generation,
                request_id,
                "clip export source generation is stale",
            );
        }
        let mode = match clip_mode {
            protocol::wire::ClipExportMode::OriginalEvents => replay_clip::ClipMode::OriginalEvents,
            protocol::wire::ClipExportMode::FilteredDerived => {
                replay_clip::ClipMode::FilteredDerived
            }
            _ => {
                return self.send_rejected(
                    self.source.generation,
                    request_id,
                    "clip export mode is unknown",
                );
            }
        };
        if start < self.source.start_us
            || end <= u128::from(start)
            || end > u128::from(self.source.end_us) + 1
        {
            return self.send_rejected(
                self.source.generation,
                request_id,
                "clip range must be nonempty and inside the indexed recording",
            );
        }
        let Ok(end) = u64::try_from(end) else {
            return self.send_rejected(
                self.source.generation,
                request_id,
                "clip range end exceeds the supported export sensor range",
            );
        };
        if mode == replay_clip::ClipMode::FilteredDerived && requested_filters.is_empty() {
            return self.send_rejected(
                self.source.generation,
                request_id,
                "filtered exports require at least one explicit filter",
            );
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let (finished_sender, finished) = mpsc::channel();
        let output_bus = self.output.clone();
        let wake = self.output.wake();
        let input = self.source.source_path.clone();
        let output_path = PathBuf::from(output);
        let filters = requested_filters.to_vec();
        let generation = self.source.generation;
        let cancel_thread = Arc::clone(&cancel);
        let handle = thread::Builder::new()
            .name("replay-clip-export".into())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || -> Result<(), String> {
                        let mut progress_error: Option<String> = None;
                        let mut last_progress = Instant::now() - Duration::from_secs(1);
                        let result = replay_clip::export_clip(
                            &input,
                            &output_path,
                            start,
                            end,
                            mode,
                            &filters,
                            generation,
                            &cancel_thread,
                            |progress| {
                                if last_progress.elapsed() < Duration::from_millis(100) {
                                    return;
                                }
                                last_progress = Instant::now();
                                let progress = protocol::ExportProgress {
                                    input_events: progress.input_events,
                                    input_triggers: progress.input_triggers,
                                    selected_events: progress.selected_events,
                                    selected_triggers: progress.selected_triggers,
                                    decoded_sensor_bytes: progress.decoded_sensor_bytes,
                                    output_payload_bytes: progress.output_payload_bytes,
                                };
                                match protocol::export_progress_packet(
                                    generation, request_id, &progress,
                                ) {
                                    Ok(packet) => {
                                        if let Err(error) = output_bus.send_control(packet)
                                            && progress_error.is_none()
                                        {
                                            progress_error = Some(format!(
                                                "cannot publish clip export progress: {error}"
                                            ));
                                        }
                                    }
                                    Err(error) => {
                                        if progress_error.is_none() {
                                            progress_error = Some(format!(
                                                "cannot encode clip export progress: {error}"
                                            ));
                                        }
                                    }
                                }
                            },
                        );
                        let packet = match result {
                            Ok(receipt) => {
                                let receipt = export_receipt(receipt);
                                protocol::replay_export_result(
                                    generation,
                                    request_id,
                                    protocol::wire::ReplayAnalysisOutcomeKind::Exported,
                                    None,
                                    Some(&receipt),
                                )
                            }
                            Err(replay_clip::ClipError::Cancelled) => {
                                protocol::replay_export_result(
                                    generation,
                                    request_id,
                                    protocol::wire::ReplayAnalysisOutcomeKind::ExportCancelled,
                                    Some("clip export was cancelled"),
                                    None,
                                )
                            }
                            Err(replay_clip::ClipError::Rejected(message)) => {
                                protocol::replay_export_result(
                                    generation,
                                    request_id,
                                    protocol::wire::ReplayAnalysisOutcomeKind::ExportFailed,
                                    Some(&message),
                                    None,
                                )
                            }
                        };
                        let mut publish_error = progress_error.take();
                        match packet {
                            Ok(packet) => {
                                if let Err(error) = output_bus.send_control(packet)
                                    && publish_error.is_none()
                                {
                                    publish_error =
                                        Some(format!("cannot publish clip export result: {error}"));
                                }
                            }
                            Err(error) => {
                                if publish_error.is_none() {
                                    publish_error =
                                        Some(format!("cannot encode clip export result: {error}"));
                                }
                            }
                        }
                        if let Err(error) =
                            wake.send(crate::transport::ControlEvent::ExportFinished(request_id))
                            && publish_error.is_none()
                        {
                            publish_error =
                                Some(format!("cannot wake replay worker for export: {error}"));
                        }
                        match publish_error {
                            Some(error) => Err(error),
                            None => Ok(()),
                        }
                    },
                ))
                .unwrap_or_else(|_| Err("clip export worker panicked".to_owned()));
                let sent = finished_sender.send(ExportCompletion {
                    request_id,
                    result: outcome.clone(),
                });
                match (sent, outcome) {
                    (Ok(()), outcome) => outcome,
                    (Err(_), Err(error)) => Err(error),
                    (Err(_), Ok(())) => {
                        Err("clip export completion receiver was dropped".to_owned())
                    }
                }
            })
            .map_err(|error| format!("cannot start clip export: {error}"))?;
        self.export.active = Some(ActiveExport {
            request_id,
            cancel,
            finished,
            handle: Some(handle),
        });
        Ok(())
    }

    pub(super) fn poll_export(&mut self) -> Result<(), String> {
        let completion = {
            let Some(active) = self.export.active.as_mut() else {
                return Ok(());
            };
            loop {
                match active.finished.try_recv() {
                    Ok(result) if result.request_id == active.request_id => {
                        break Some(result.result);
                    }
                    Ok(_) => {}
                    Err(mpsc::TryRecvError::Empty) => {
                        if active
                            .handle
                            .as_ref()
                            .is_none_or(|handle| !handle.is_finished())
                        {
                            return Ok(());
                        }
                        break None;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => break None,
                }
            }
        };
        let Some(mut active) = self.export.active.take() else {
            return Ok(());
        };
        let thread_result = match active.handle.take() {
            Some(handle) => handle.join().map_err(|panic| {
                format!(
                    "clip export worker panicked: {}",
                    panic_message(panic.as_ref())
                )
            })?,
            None => Ok(()),
        };
        match completion {
            Some(result) => merge_export_results(result, thread_result),
            None if thread_result.is_ok() => {
                Err("clip export worker exited without completion".to_owned())
            }
            None => thread_result,
        }
    }

    pub(crate) fn close_export(&mut self) -> Result<(), String> {
        let Some(mut active) = self.export.active.take() else {
            return Ok(());
        };
        active.cancel.store(true, Ordering::Release);
        match active.handle.take() {
            Some(handle) => handle.join().map_err(|panic| {
                format!(
                    "clip export worker panicked: {}",
                    panic_message(panic.as_ref())
                )
            })?,
            None => Ok(()),
        }
    }

    fn send_rejected(
        &mut self,
        generation: u64,
        request_id: u64,
        message: &str,
    ) -> Result<(), String> {
        self.output.send_control(protocol::replay_result(
            generation,
            request_id,
            false,
            false,
            Some(message),
            None,
        )?)
    }

    pub(super) fn snapshot(&self) -> ReplaySnapshot<'_> {
        let targets = self.source.reader.step_targets(self.timeline.cursor_us);
        ReplaySnapshot {
            source_path: &self.source.source_label,
            start_us: self.source.start_us,
            end_us_inclusive: self.source.end_us,
            cursor_us: self.timeline.cursor_us,
            playing: self.timeline.playback.is_playing(),
            playback_loop: self.timeline.playback_loop,
            previous_step_target_us: targets.previous_us,
            next_step_target_us: targets.next_us,
            width: self.source.width,
            height: self.source.height,
            rate: self.timeline.rate,
            playback: self.timeline.selection,
            filters: self.filters.filters(),
            filters_bypassed: self.filters.filters_bypassed(),
            filter_counts: self.filters.filter_counts(),
            activity_on: &self.source.reader.info().activity_on,
            activity_off: &self.source.reader.info().activity_off,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::merge_export_results;

    #[test]
    fn export_result_merge_preserves_distinct_failures_and_deduplicates_matching_ones() {
        assert_eq!(
            merge_export_results(Err("publish failed".into()), Err("publish failed".into())),
            Err("publish failed".into())
        );
        assert_eq!(
            merge_export_results(Err("publish failed".into()), Err("thread panicked".into())),
            Err("publish failed; thread panicked".into())
        );
        assert_eq!(merge_export_results(Ok(()), Ok(())), Ok(()));
    }
}
