use std::{
    path::{Path, PathBuf},
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};

use native_replay::replay_core::{
    ReplayBatch, ReplayBatchStep, ReplayControlAction, ReplayControlEvent, ReplayCore,
    ReplayCoreInit, ReplayError, ReplayExportCompletion, ReplayExportRequest, ReplayFrame,
    ReplayIndexPoll, ReplayPacingDecision, ReplayPort, ReplayPreviewStats, ReplayRelocationProbe,
    ReplayTime, ReplayWaitPlan,
};
use native_replay::replay_protocol::{
    self as protocol, DeviceInfo, DiagnosticCategory, VisualizationSettings,
};
use native_replay::NativeReplayReader;
use native_stream_types::{NativeBatch, PiezoSample};

use super::{
    output::OutputBus,
    preview::ReplayPreview,
    transport::ControlEvent,
    waits::{WaitPlan, WaitWake, wait_for_control},
};

#[path = "worker/commands.rs"]
mod commands;

struct PreparedRelocation {
    token: u64,
    reader: NativeReplayReader,
}

pub(super) struct Worker {
    pub(super) core: ReplayCore,
    reader: NativeReplayReader,
    preview: ReplayPreview,
    read_buffer: NativeBatch,
    preview_buffer: NativeBatch,
    export: commands::ExportHandle,
    pending_relocation: Option<PreparedRelocation>,
    output: OutputBus,
    origin: Instant,
}

pub(super) struct WorkerInit {
    pub(super) reader: NativeReplayReader,
    pub(super) generation: u64,
    pub(super) source_path: PathBuf,
    pub(super) source_label: String,
    pub(super) start_us: u64,
    pub(super) end_us: u64,
    pub(super) playback_start_us: u64,
    pub(super) playback_end_us: u64,
    pub(super) selection: protocol::PlaybackSelection,
    pub(super) playback_loop: bool,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) preview: ReplayPreview,
    pub(super) visualization: VisualizationSettings,
    pub(super) preview_fps: f64,
    pub(super) accumulation_ms: u32,
    pub(super) output: OutputBus,
    pub(super) piezo_samples: Vec<PiezoSample>,
}

struct WorkerPorts<'a> {
    reader: &'a mut NativeReplayReader,
    preview: &'a mut ReplayPreview,
    read_buffer: &'a mut NativeBatch,
    preview_buffer: &'a mut NativeBatch,
    export: &'a mut commands::ExportHandle,
    pending_relocation: &'a mut Option<PreparedRelocation>,
    output: &'a OutputBus,
}

fn scratch_batch() -> NativeBatch {
    NativeBatch {
        events: Vec::new(),
        triggers: Vec::new(),
        sensor_clock_us: 0,
        received_at: Instant::now(),
        health: None,
    }
}

fn core_control_event(event: ControlEvent) -> ReplayControlEvent {
    match event {
        ControlEvent::Eof => ReplayControlEvent::Eof,
        ControlEvent::OutputFailed(message) => ReplayControlEvent::OutputFailed(message),
        ControlEvent::ExportFinished(request_id) => ReplayControlEvent::ExportFinished(request_id),
        ControlEvent::Error(error) => ReplayControlEvent::DecodeError {
            category: error.category,
            message: error.message,
            fatal: error.fatal,
        },
        ControlEvent::Message(message) => ReplayControlEvent::Message(message),
    }
}

impl ReplayPort for WorkerPorts<'_> {
    fn canonicalize_path(&mut self, path: &str) -> PathBuf {
        let requested = Path::new(path);
        std::fs::canonicalize(requested).unwrap_or_else(|_| requested.to_path_buf())
    }

    fn read_batch(&mut self, batch: &mut ReplayBatch) -> Result<bool, String> {
        let has_batch = self
            .reader
            .read_batch_into(self.read_buffer)
            .map_err(|error| error.to_string())?;
        batch.events.clear();
        batch.triggers.clear();
        if has_batch {
            std::mem::swap(&mut batch.events, &mut self.read_buffer.events);
            std::mem::swap(&mut batch.triggers, &mut self.read_buffer.triggers);
            batch.sensor_clock_us = self.read_buffer.sensor_clock_us;
        } else {
            batch.sensor_clock_us = 0;
        }
        Ok(has_batch)
    }

    fn poll_index(&mut self) -> ReplayIndexPoll {
        let activity_changed = self.reader.poll_index();
        let failure = self
            .reader
            .index_state()
            .failure()
            .map(str::to_owned);
        ReplayIndexPoll {
            failure,
            activity_changed,
        }
    }

    fn index_now(&mut self) -> Result<(), String> {
        self.reader
            .index_now()
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn seek(&mut self, target_us: u64) -> Result<(), String> {
        self.reader
            .seek(target_us)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn step_targets(&self, cursor_us: u64) -> native_replay::ReplayStepTargets {
        self.reader.step_targets(cursor_us)
    }

    fn activity(&self) -> (&[u32], &[u32]) {
        let info = self.reader.info();
        (&info.activity_on, &info.activity_off)
    }

    fn probe_relocation(&mut self, requested_path: &str) -> Result<ReplayRelocationProbe, String> {
        let reader = NativeReplayReader::open(Path::new(requested_path))
            .map_err(|error| error.to_string())?;
        let info = reader.info();
        let source_path =
            std::fs::canonicalize(&info.path).unwrap_or_else(|_| info.path.clone());
        let source_label = source_path.to_string_lossy().into_owned();
        let probe = ReplayRelocationProbe {
            token: 1,
            width: info.geometry.width(),
            height: info.geometry.height(),
            start_us: info.sensor_start_us,
            end_us: info.sensor_end_us,
            source_path,
            source_label,
        };
        *self.pending_relocation = Some(PreparedRelocation {
            token: probe.token,
            reader,
        });
        Ok(probe)
    }

    fn seek_relocation(&mut self, token: u64, cursor_us: u64) -> Result<(), String> {
        let Some(pending) = self.pending_relocation.as_mut() else {
            return Err("relocation probe is missing".to_owned());
        };
        if pending.token != token {
            return Err("relocation probe token is stale".to_owned());
        }
        pending
            .reader
            .seek(cursor_us)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn commit_relocation(&mut self, token: u64) -> Result<(), String> {
        let Some(pending) = self.pending_relocation.take() else {
            return Err("relocation probe is missing".to_owned());
        };
        if pending.token != token {
            *self.pending_relocation = Some(pending);
            return Err("relocation probe token is stale".to_owned());
        }
        *self.reader = pending.reader;
        Ok(())
    }

    fn abort_relocation(&mut self, token: u64) {
        if self
            .pending_relocation
            .as_ref()
            .is_some_and(|pending| pending.token == token)
        {
            *self.pending_relocation = None;
        }
    }

    fn preview_update(&mut self, batch: &mut ReplayBatch) -> Result<(), String> {
        std::mem::swap(&mut self.preview_buffer.events, &mut batch.events);
        std::mem::swap(&mut self.preview_buffer.triggers, &mut batch.triggers);
        self.preview_buffer.sensor_clock_us = batch.sensor_clock_us;
        self.preview_buffer.received_at = Instant::now();
        let result = self.preview.update(&*self.preview_buffer);
        std::mem::swap(&mut self.preview_buffer.events, &mut batch.events);
        std::mem::swap(&mut self.preview_buffer.triggers, &mut batch.triggers);
        result.map_err(|error| error.to_string())
    }

    fn preview_frame(&mut self) -> Result<ReplayFrame, String> {
        let started = Instant::now();
        let frame = self.preview.frame().map_err(|error| error.to_string())?;
        let build_time = started.elapsed();
        Ok(ReplayFrame {
            sequence: frame.sequence,
            width: frame.width,
            height: frame.height,
            sensor_width: frame.sensor_width,
            sensor_height: frame.sensor_height,
            sensor_clock_us: frame.sensor_clock_us,
            pixels: frame.pixels,
            build_time,
        })
    }

    fn preview_stats(&self) -> ReplayPreviewStats {
        let stats = self.preview.stats();
        ReplayPreviewStats {
            batches_processed: stats.batches_processed,
            events_processed: stats.events_processed,
            frames_built: stats.frames_built,
            frame_pixel_bytes_built: stats.frame_pixel_bytes_built,
            retained_capacity_bytes: stats.retained_capacity_bytes,
            maximum_frame_bytes: stats.maximum_frame_bytes,
            accumulation_ms: stats.accumulation_ms,
            sensor_clock_us: stats.sensor_clock_us,
        }
    }

    fn validate_preview_reset(&self) -> Result<(), String> {
        self.preview
            .validate_reset()
            .map_err(|error| error.to_string())
    }

    fn reset_preview(&mut self) -> Result<(), String> {
        self.preview.reset().map_err(|error| error.to_string())
    }

    fn set_preview_accumulation_ms(&mut self, accumulation_ms: u32) -> Result<(), String> {
        self.preview
            .set_accumulation_ms(accumulation_ms)
            .map_err(|error| error.to_string())
    }

    fn preview_retained_bytes(&self) -> usize {
        self.preview.retained_bytes()
    }

    fn start_export(&mut self, request: ReplayExportRequest) -> Result<(), String> {
        self.export.start_export(request, self.output)
    }

    fn cancel_export(&mut self) {
        self.export.cancel_export();
    }

    fn join_export(&mut self) -> Result<(), String> {
        self.export.close_export()
    }

    fn poll_export(&mut self) -> Result<Option<ReplayExportCompletion>, String> {
        self.export.poll_export()
    }

    fn send_control(&mut self, packet: Vec<u8>) -> Result<(), String> {
        self.output.send_control(packet)
    }

    fn send_frame(&mut self, packet: Vec<u8>) -> Result<(), String> {
        self.output.send_frame(packet)
    }

    fn send_piezo(&mut self, packet: Vec<u8>) -> Result<(), String> {
        self.output.send_piezo(packet)
    }

    fn discard_frame(&mut self) {
        self.output.discard_frame();
    }

    fn output_failure(&self) -> Option<String> {
        self.output.failed()
    }

    fn output_dropped_frames(&self) -> u64 {
        self.output.dropped_frames()
    }
}

impl Worker {
    pub(super) fn new(init: WorkerInit) -> Result<Self, String> {
        let WorkerInit {
            reader,
            generation,
            source_path,
            source_label,
            start_us,
            end_us,
            playback_start_us,
            playback_end_us,
            selection,
            playback_loop,
            width,
            height,
            preview,
            visualization,
            preview_fps,
            accumulation_ms,
            output,
            piezo_samples,
        } = init;
        let origin = Instant::now();
        let core = ReplayCore::new(ReplayCoreInit {
            generation,
            source_path,
            source_label,
            width,
            height,
            start_us,
            end_us,
            playback_start_us,
            playback_end_us,
            selection,
            playback_loop,
            visualization,
            preview_fps,
            accumulation_ms,
            piezo_samples,
            now: ReplayTime::ZERO,
        })
        .map_err(|error| error.to_string())?;
        Ok(Self {
            core,
            reader,
            preview,
            read_buffer: scratch_batch(),
            preview_buffer: scratch_batch(),
            export: commands::ExportHandle::new(),
            pending_relocation: None,
            output,
            origin,
        })
    }

    fn now(&self) -> ReplayTime {
        ReplayTime::from_duration_saturating(Instant::now().saturating_duration_since(self.origin))
    }

    fn instant_at(&self, time: ReplayTime) -> Instant {
        self.origin + Duration::from_nanos(time.nanoseconds())
    }

    fn port_call<T>(
        &mut self,
        action: impl FnOnce(&mut ReplayCore, &mut WorkerPorts<'_>) -> Result<T, ReplayError>,
    ) -> Result<T, String> {
        let mut ports = WorkerPorts {
            reader: &mut self.reader,
            preview: &mut self.preview,
            read_buffer: &mut self.read_buffer,
            preview_buffer: &mut self.preview_buffer,
            export: &mut self.export,
            pending_relocation: &mut self.pending_relocation,
            output: &self.output,
        };
        action(&mut self.core, &mut ports).map_err(|error| error.to_string())
    }

    pub(super) fn seek_initial(&mut self, target_us: u64) -> Result<(), String> {
        self.port_call(|core, ports| core.seek_initial(ports, target_us))
    }

    pub(super) fn send_initial_messages(
        &mut self,
        device: Option<&DeviceInfo>,
        _generation: u64,
    ) -> Result<(), String> {
        let now = self.now();
        self.port_call(|core, ports| core.send_initial_messages(ports, now, device))
    }

    pub(super) fn run(&mut self, controls: &Receiver<ControlEvent>) -> Result<(), String> {
        loop {
            let now = self.now();
            self.port_call(|core, ports| core.publish_due_diagnostics(ports, now))?;
            self.port_call(|core, ports| core.handle_loop_restart(ports, now))?;
            self.port_call(|core, ports| core.poll_export(ports))?;
            if let Some(failure) =
                self.port_call(|core, ports| core.poll_index_failure(ports))?
            {
                let message = format!("replay index failed: {failure}");
                self.port_call(|core, ports| {
                    core.fail(ports, DiagnosticCategory::Acquisition, &message)
                })?;
                break;
            }
            if let Some(error) = self.output.failed() {
                self.core.last_error = Some(error);
                break;
            }
            let mut stop = false;
            loop {
                match controls.try_recv() {
                    Ok(event) => {
                        let event_now = self.now();
                        let event = core_control_event(event);
                        let action = self.port_call(|core, ports| {
                            core.handle_control_event(ports, event_now, event)
                        })?;
                        if action == ReplayControlAction::Stop {
                            stop = true;
                            break;
                        }
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        stop = true;
                        break;
                    }
                }
            }
            if stop {
                break;
            }
            let now = self.now();
            if self.core.should_emit_frame(now) {
                self.port_call(|core, ports| core.emit_frame(ports, now))?;
            }
            if self.core.should_read_batch() {
                let now = self.now();
                let step = self.port_call(|core, ports| core.begin_batch(ports, now))?;
                match step {
                    ReplayBatchStep::Skipped => continue,
                    ReplayBatchStep::Failed => break,
                    ReplayBatchStep::Exhausted => {}
                    ReplayBatchStep::Staged => {
                        loop {
                            let now = self.now();
                            let decision = self.port_call(|core, ports| {
                                core.pacing_step(ports, now)
                            })?;
                            match decision {
                                ReplayPacingDecision::Ready => {
                                    self.port_call(|core, ports| {
                                        core.finish_pacing(ports, now)
                                    })?;
                                    break;
                                }
                                ReplayPacingDecision::FrameDue => {
                                    self.port_call(|core, ports| core.emit_frame(ports, now))?;
                                }
                                ReplayPacingDecision::Interrupted => {
                                    self.core.clear_staged_batch();
                                    break;
                                }
                                ReplayPacingDecision::Wait { deadline, .. } => {
                                    let now_instant = Instant::now();
                                    let plan = WaitPlan::from_deadline(
                                        self.instant_at(deadline),
                                        now_instant,
                                    );
                                    let wake = wait_for_control(
                                        controls,
                                        plan,
                                        &mut self.core.wake_counters,
                                    );
                                    match wake {
                                        WaitWake::Control(event) => {
                                            let event_now = self.now();
                                            let event = core_control_event(*event);
                                            let action = self.port_call(|core, ports| {
                                                core.handle_control_event(ports, event_now, event)
                                            })?;
                                            if action == ReplayControlAction::Stop {
                                                self.core.clear_staged_batch();
                                                stop = true;
                                                break;
                                            }
                                            if self.core.staged_batch_navigation_changed() {
                                                self.core.clear_staged_batch();
                                                break;
                                            }
                                        }
                                        WaitWake::Deadline => {}
                                        WaitWake::Disconnected => {
                                            self.core.clear_staged_batch();
                                            stop = true;
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        if stop {
                            break;
                        }
                    }
                }
            }
            self.core.normalize_after_batch();
            let now = self.now();
            let plan = self.core.wait_plan(now);
            match plan {
                ReplayWaitPlan::Immediate => {
                    self.core.wake_counters.note_immediate_round();
                    continue;
                }
                ReplayWaitPlan::Until { .. } | ReplayWaitPlan::Idle => {
                    let plan = WaitPlan::from_core(plan, self.origin);
                    let wake = wait_for_control(controls, plan, &mut self.core.wake_counters);
                    match wake {
                        WaitWake::Control(event) => {
                            let event_now = self.now();
                            let event = core_control_event(*event);
                            let action = self.port_call(|core, ports| {
                                core.handle_control_event(ports, event_now, event)
                            })?;
                            if action == ReplayControlAction::Stop {
                                break;
                            }
                        }
                        WaitWake::Deadline => {}
                        WaitWake::Disconnected => break,
                    }
                }
            }
        }
        let now = self.now();
        self.port_call(|core, ports| core.finish_loop(ports, now))?;
        Ok(())
    }

    #[cfg(test)]
    fn handle_replay(&mut self, command: native_replay::replay_protocol::ReplayCommand) -> Result<(), String> {
        let now = self.now();
        self.port_call(|core, ports| {
            core.handle_replay_command(ports, now, command)
        })
    }

    #[cfg(test)]
    fn handle_configuration(
        &mut self,
        request: native_replay::replay_protocol::DisplayConfigurationRequest,
    ) -> Result<(), String> {
        let now = self.now();
        self.port_call(|core, ports| {
            core.handle_configuration(ports, now, request)
        })
    }

    #[cfg(test)]
    fn loop_to(&mut self, start_us: u64) -> Result<(), String> {
        let now = self.now();
        self.port_call(|core, ports| core.loop_to(ports, now, start_us))
    }

    #[cfg(test)]
    fn accept_batch(&mut self) -> Result<(), String> {
        self.port_call(|core, ports| core.accept_batch(ports))
    }

    #[cfg(test)]
    fn emit_frame(&mut self) -> Result<(), String> {
        let now = self.now();
        self.port_call(|core, ports| core.emit_frame(ports, now))
    }

    #[cfg(test)]
    fn flush_diagnostics(&mut self) -> Result<(), String> {
        let now = self.now();
        self.port_call(|core, ports| core.flush_diagnostics(ports, now))
    }

    pub(super) fn close_export(&mut self) -> Result<(), String> {
        self.port_call(|core, ports| core.close_export(ports))
    }

    pub(super) fn peak_retained_bytes(&self) -> usize {
        self.reader.peak_retained_bytes()
    }

    pub(super) fn preview_retained_bytes(&self) -> usize {
        self.preview.retained_bytes()
    }

    pub(super) fn dropped_frames(&self) -> u64 {
        self.output.dropped_frames()
    }

    pub(super) fn wake_summary(&self) -> String {
        self.core.wake_counters.render()
    }

    pub(super) fn diagnostics_summary(&self) -> String {
        self.core.diagnostics.counters().render()
    }

    pub(super) fn total_events(&self) -> u64 {
        self.core.total_events
    }

    pub(super) fn last_error(&self) -> Option<String> {
        self.core.last_error.clone()
    }

    pub(super) fn send_final(&self, packet: Vec<u8>) -> Result<(), String> {
        self.output.send_control(packet)
    }

    pub(super) fn close_output(&self) {
        self.output.close();
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io,
        path::PathBuf,
        sync::mpsc::{Receiver, sync_channel},
        thread::JoinHandle,
        time::Duration,
    };

    use native_replay::fixture::{FixtureConfig, write_fixture};
    use native_replay::replay_core::{
        DIAGNOSTICS_MIN_INTERVAL, DiagnosticsPriority, DiagnosticsScheduler, ReplayTime,
    };

    use super::*;
    use crate::{
        preview::{PreviewFault, new_preview},
        protocol::{
            self, DisplayConfigurationRequest, PlaybackSelection, ReplayCommand, ReplayOperation,
            VisualizationSettings,
        },
        transport::ControlEvent,
    };

    fn write_fixture_file(directory: &tempfile::TempDir, name: &str) -> PathBuf {
        let path = directory.path().join(name);
        write_fixture(
            &path,
            &FixtureConfig {
                events: 2_000,
                events_per_message: 500,
                trigger_interval_us: 5_000,
                start_us: 0,
                width: 64,
                height: 48,
                chunk_size_bytes: 16 * 1024,
                indexed: true,
                message_indexes: true,
                device_attachment: None,
            },
        )
        .expect("fixture");
        std::fs::canonicalize(&path).expect("canonical fixture")
    }

    struct TestWorker {
        directory: tempfile::TempDir,
        source_path: PathBuf,
        worker: Worker,
        output_thread: Option<JoinHandle<()>>,
        _wake: Receiver<ControlEvent>,
    }

    impl TestWorker {
        fn new(fault: PreviewFault) -> Self {
            let directory = tempfile::tempdir().expect("tempdir");
            let source_path = write_fixture_file(&directory, "source.mcap");
            let reader = NativeReplayReader::open(&source_path).expect("open fixture");
            let info = reader.info().clone();
            let preview = new_preview(&info, 50).expect("preview").with_fault(fault);
            let (wake, wake_receiver) = sync_channel(16);
            let (output, output_thread) =
                OutputBus::start_with(wake, io::sink()).expect("output bus");
            let source_label = source_path.to_string_lossy().into_owned();
            let worker = Worker::new(WorkerInit {
                reader,
                generation: 1,
                source_path: source_path.clone(),
                source_label,
                start_us: info.sensor_start_us,
                end_us: info.sensor_end_us,
                playback_start_us: info.sensor_start_us,
                playback_end_us: info.sensor_end_us,
                selection: PlaybackSelection::Empty,
                playback_loop: false,
                width: info.geometry.width(),
                height: info.geometry.height(),
                preview,
                visualization: VisualizationSettings::default(),
                preview_fps: 120.0,
                accumulation_ms: 50,
                output,
                piezo_samples: Vec::new(),
            })
            .expect("worker");
            Self {
                directory,
                source_path,
                worker,
                output_thread: Some(output_thread),
                _wake: wake_receiver,
            }
        }

        fn command(&self, request_id: u64, operation: ReplayOperation) -> ReplayCommand {
            ReplayCommand {
                generation: 1,
                request_id,
                source_generation: 1,
                input_path: Some(self.source_path.to_string_lossy().into_owned()),
                operation,
            }
        }

        fn first_event_us(&mut self) -> u64 {
            let mut batch = NativeBatch {
                events: Vec::new(),
                triggers: Vec::new(),
                sensor_clock_us: 0,
                received_at: std::time::Instant::now(),
                health: None,
            };
            assert!(
                self.worker
                    .reader
                    .read_batch_into(&mut batch)
                    .expect("read fixture")
            );
            batch.events.first().expect("fixture event").t_us
        }
    }

    impl Drop for TestWorker {
        fn drop(&mut self) {
            self.worker.close_output();
            if let Some(handle) = self.output_thread.take() {
                let _ = handle.join();
            }
        }
    }

    fn assert_preview_reset_failure(error: &str) {
        assert!(
            error.starts_with("replay preview reset failed:"),
            "unexpected failure: {error}"
        );
    }

    #[test]
    fn preview_reset_failure_leaves_seek_reader_timeline_and_filters_unchanged() {
        let mut test = TestWorker::new(PreviewFault::Reset);
        let cursor_before = test.worker.core.timeline.cursor_us;
        let delivered_before = test.worker.core.timeline.delivered_endpoint_us;
        let navigation_before = test.worker.core.timeline.navigation_generation;
        let command = test.command(
            1,
            ReplayOperation::Seek {
                sensor_time_us: 500,
            },
        );
        let error = test
            .worker
            .handle_replay(command)
            .expect_err("preview reset failure must terminate");
        assert_preview_reset_failure(&error);
        assert_eq!(test.worker.core.timeline.cursor_us, cursor_before);
        assert_eq!(test.worker.core.timeline.delivered_endpoint_us, delivered_before);
        assert_eq!(
            test.worker.core.timeline.navigation_generation,
            navigation_before
        );
        assert!(test.worker.core.filters.filters().is_empty());
        assert_eq!(test.first_event_us(), 0);
    }

    #[test]
    fn preview_reset_failure_leaves_filter_relocation_and_loop_state_unchanged() {
        let mut filter_test = TestWorker::new(PreviewFault::Reset);
        let filter_command = filter_test.command(
            1,
            ReplayOperation::SetFilters {
                filters: vec![event_filters::FilterSpec::Polarity {
                    include_on: true,
                    include_off: false,
                }],
                preserve_original_events: true,
            },
        );
        let error = filter_test
            .worker
            .handle_replay(filter_command)
            .expect_err("filter reset failure must terminate");
        assert_preview_reset_failure(&error);
        assert!(filter_test.worker.core.filters.filters().is_empty());
        assert!(!filter_test.worker.core.filters.filters_bypassed());
        assert_eq!(filter_test.first_event_us(), 0);

        let mut relocate_test = TestWorker::new(PreviewFault::Reset);
        let relocated_path = write_fixture_file(&relocate_test.directory, "relocated.mcap");
        let source_path_before = relocate_test.worker.core.source_path.clone();
        let source_label_before = relocate_test.worker.core.source_label.clone();
        let relocate_command = ReplayCommand {
            generation: 1,
            request_id: 2,
            source_generation: 1,
            input_path: Some(relocated_path.to_string_lossy().into_owned()),
            operation: ReplayOperation::RelocateSource,
        };
        let error = relocate_test
            .worker
            .handle_replay(relocate_command)
            .expect_err("relocation reset failure must terminate");
        assert_preview_reset_failure(&error);
        assert_eq!(relocate_test.worker.core.source_path, source_path_before);
        assert_eq!(relocate_test.worker.core.source_label, source_label_before);
        assert!(relocate_test.worker.pending_relocation.is_none());
        assert_eq!(relocate_test.first_event_us(), 0);

        let mut loop_test = TestWorker::new(PreviewFault::Reset);
        let cursor_before = loop_test.worker.core.timeline.cursor_us;
        let error = loop_test
            .worker
            .loop_to(500)
            .expect_err("loop reset failure must terminate");
        assert_preview_reset_failure(&error);
        assert_eq!(loop_test.worker.core.timeline.cursor_us, cursor_before);
        assert_eq!(loop_test.first_event_us(), 0);
    }

    #[test]
    fn preview_settings_failure_leaves_visualization_and_preview_settings_unchanged() {
        let mut test = TestWorker::new(PreviewFault::Settings);
        let visualization_before = test.worker.core.visualization;
        let accumulation_before = test.worker.core.accumulation_ms;
        let target_fps_before = test.worker.core.target_fps;
        let frame_interval_before = test.worker.core.frame_interval;
        let configuration_request_before = test.worker.core.last_configuration_request_id;
        let request = DisplayConfigurationRequest {
            session_generation: 1,
            request_id: 2,
            acknowledged_request_id: 0,
            visualization: VisualizationSettings {
                target_fps: 60,
                accumulation_ms: 80,
                ..VisualizationSettings::default()
            },
            runtime_state_unchanged: true,
        };
        let error = test
            .worker
            .handle_configuration(request)
            .expect_err("preview settings failure must terminate");
        assert!(
            error.starts_with("replay preview settings failed:"),
            "unexpected failure: {error}"
        );
        assert_eq!(test.worker.core.visualization, visualization_before);
        assert_eq!(test.worker.core.accumulation_ms, accumulation_before);
        assert_eq!(test.worker.core.target_fps, target_fps_before);
        assert_eq!(test.worker.core.frame_interval, frame_interval_before);
        assert_eq!(
            test.worker.core.last_configuration_request_id,
            configuration_request_before
        );
        assert_eq!(test.worker.preview.stats().accumulation_ms, 50);
    }

    #[test]
    fn diagnostics_scheduler_coalesces_high_rate_frame_requests() {
        let start = ReplayTime::from_nanoseconds(1_000_000);
        let mut scheduler = DiagnosticsScheduler::default();
        let mut published = 0_u64;
        for frame in 0..600_u64 {
            let clock = ReplayTime::from_nanoseconds(start.nanoseconds() + frame * 4_166);
            scheduler.request(clock, DiagnosticsPriority::Coalesced);
            while let Some(ticket) = scheduler.take(clock) {
                scheduler.complete(clock, ticket);
                published += 1;
            }
        }
        let counters = scheduler.counters();
        assert_eq!(counters.requested, 600);
        assert_eq!(counters.published, published);
        assert_eq!(counters.forced, 0);
        let uncoalesced = published + u64::from(scheduler.pending_deadline().is_some());
        assert_eq!(counters.coalesced, 600 - uncoalesced);
        assert!((15..=20).contains(&published), "{published}");
        assert!(counters.coalesced > 570);
    }

    #[test]
    fn diagnostics_scheduler_defers_coalesced_requests_and_publishes_forced_changes() {
        let start = ReplayTime::from_nanoseconds(2_000_000);
        let mut scheduler = DiagnosticsScheduler::default();
        scheduler.request(start, DiagnosticsPriority::Forced);
        let initial = scheduler.take(start).expect("initial diagnostics");
        assert!(initial.forced);
        scheduler.complete(start, initial);
        let early = start.saturating_add(Duration::from_millis(10));
        scheduler.request(early, DiagnosticsPriority::Coalesced);
        assert!(scheduler.take(early).is_none());
        assert_eq!(
            scheduler.pending_deadline(),
            Some(start.saturating_add(DIAGNOSTICS_MIN_INTERVAL))
        );
        let forced_at = start.saturating_add(Duration::from_millis(20));
        scheduler.request(forced_at, DiagnosticsPriority::Forced);
        assert_eq!(scheduler.pending_deadline(), Some(forced_at));
        let forced = scheduler.take(forced_at).expect("forced diagnostics");
        assert!(forced.forced);
        scheduler.complete(forced_at, forced);
        assert!(scheduler.take(forced_at).is_none());
        let coalesced_at = start.saturating_add(Duration::from_millis(30));
        scheduler.request(coalesced_at, DiagnosticsPriority::Coalesced);
        let flush_at = start.saturating_add(Duration::from_millis(40));
        scheduler.flush(flush_at);
        let flushed = scheduler.take(flush_at).expect("flushed diagnostics");
        assert!(!flushed.forced);
        scheduler.complete(flush_at, flushed);
        let counters = scheduler.counters();
        assert_eq!(counters.requested, 4);
        assert_eq!(counters.published, 3);
        assert_eq!(counters.forced, 2);
        assert_eq!(counters.coalesced, 1);
    }

    #[test]
    fn frame_emission_coalesces_diagnostics_and_flush_publishes_final_state() {
        let mut test = TestWorker::new(PreviewFault::Reset);
        test.worker
            .send_initial_messages(None, 1)
            .expect("initial messages");
        let initial = test.worker.core.diagnostics.counters();
        assert_eq!(initial.requested, 1);
        assert_eq!(initial.published, 1);
        assert_eq!(initial.forced, 1);
        let mut batch = NativeBatch {
            events: Vec::new(),
            triggers: Vec::new(),
            sensor_clock_us: 0,
            received_at: std::time::Instant::now(),
            health: None,
        };
        assert!(
            test.worker
                .reader
                .read_batch_into(&mut batch)
                .expect("read fixture")
        );
        test.worker.core.batch.events = batch.events;
        test.worker.core.batch.triggers = batch.triggers;
        test.worker.core.batch.sensor_clock_us = batch.sensor_clock_us;
        test.worker.accept_batch().expect("accept batch");
        for _ in 0..200 {
            test.worker.emit_frame().expect("emit frame");
        }
        let during = test.worker.core.diagnostics.counters();
        assert_eq!(during.requested, 201);
        assert!(during.coalesced >= 190, "{during:?}");
        assert!(during.published <= 3, "{during:?}");
        test.worker
            .flush_diagnostics()
            .expect("flush diagnostics");
        let after = test.worker.core.diagnostics.counters();
        assert!(after.published > initial.published);
        assert!(after.published <= during.published + 1);
    }

    struct CollectingWriter(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl io::Write for CollectingWriter {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .extend_from_slice(buffer);
            Ok(buffer.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn worker_delegates_core_transitions_and_emits_protocol_packets() {
        let directory = tempfile::tempdir().expect("tempdir");
        let source_path = write_fixture_file(&directory, "parity.mcap");
        let reader = NativeReplayReader::open(&source_path).expect("open fixture");
        let info = reader.info().clone();
        let preview = new_preview(&info, 50).expect("preview");
        let source_label = source_path.to_string_lossy().into_owned();
        let (wake, wake_receiver) = sync_channel(16);
        let collected = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (output, output_thread) = OutputBus::start_with(
            wake,
            CollectingWriter(std::sync::Arc::clone(&collected)),
        )
        .expect("output bus");
        let mut worker = Worker::new(WorkerInit {
            reader,
            generation: 7,
            source_path: source_path.clone(),
            source_label: source_label.clone(),
            start_us: info.sensor_start_us,
            end_us: info.sensor_end_us,
            playback_start_us: info.sensor_start_us,
            playback_end_us: info.sensor_end_us,
            selection: PlaybackSelection::Empty,
            playback_loop: false,
            width: info.geometry.width(),
            height: info.geometry.height(),
            preview,
            visualization: VisualizationSettings::default(),
            preview_fps: 120.0,
            accumulation_ms: 50,
            output,
            piezo_samples: Vec::new(),
        })
        .expect("worker");
        worker
            .send_initial_messages(None, 7)
            .expect("initial messages");
        let seek = ReplayCommand {
            generation: 7,
            request_id: 10,
            source_generation: 7,
            input_path: Some(source_label.clone()),
            operation: ReplayOperation::Seek {
                sensor_time_us: 500,
            },
        };
        worker.handle_replay(seek).expect("seek applied");
        assert_eq!(worker.core.timeline.cursor_us, 500);
        assert_eq!(worker.core.timeline.navigation_generation, 1);
        worker.close_output();
        output_thread.join().expect("output writer");
        drop(wake_receiver);
        let bytes = collected
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let mut cursor = std::io::Cursor::new(bytes);
        let mut messages = Vec::new();
        loop {
            let Some(packet) = protocol::read_packet(&mut cursor).expect("packet") else {
                break;
            };
            messages.push(protocol::decode_worker_message(&packet).expect("worker message"));
        }
        let first = messages.first().expect("first message");
        assert!(matches!(
            first,
            protocol::WorkerMessage::Ready {
                source: protocol::wire::Source::Replay,
                ..
            }
        ));
        assert!(messages.iter().any(|message| matches!(
            message,
            protocol::WorkerMessage::ReplayReady { generation: 7, .. }
        )));
        assert!(messages.iter().any(|message| matches!(
            message,
            protocol::WorkerMessage::ReplayResult {
                request_id: 10,
                outcome,
                ..
            } if *outcome == protocol::wire::ReplayAnalysisOutcomeKind::Applied
        )));
        assert!(messages.iter().any(|message| matches!(
            message,
            protocol::WorkerMessage::Configuration { request_id: 1, .. }
        )));
        drop(worker);
    }
}
