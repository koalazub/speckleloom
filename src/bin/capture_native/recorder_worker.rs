use std::{
    path::Path,
    sync::{Arc, Mutex},
};

use crate::diagnostic_category::DiagnosticCategory;
use capture_protocol_core::{recording_context, wire};
use native_camera::{NativeCamera, NativeRawRecordingEpoch};
use native_preview::LatestSlot;
use native_recording::{NativeRecorder, NativeRecordingPhase};
use native_stream_types::NativeDeviceInfo;

use super::{
    camera_configuration::{CameraConfigurationState, SensorCall, recording_start_configuration},
    hot_pixel::HotPixelRecordingEvidence,
    output::OutputBus,
    preview::{PreviewInput, PreviewSettings, update_preview_slot},
    raw_recording::{
        PiezoSpoolWriter, RawAbort, RawRecordingPreparation, RawRecordingRequest, apply_raw_stop,
        complete_derived_recovery, recording_destination_available, remove_piezo_spool,
        stop_raw_recording,
    },
    recorder_queue::{RecorderInput, RecorderItem, RecorderQueue},
    runtime::RecordingRuntime,
    state::{
        DerivedMcapFailure, DerivedMcapPhase, DerivedMcapStats, RawTrialPhase, RawTrialState,
        RecordingStats, StreamStats, copy_recording_progress, publish_recording_failure,
        raw_trial_snapshot, recording_finish, recording_raw_phase, update_recording_stats,
    },
};

pub(super) fn finish_recording(
    recorder: &mut Option<NativeRecorder>,
    stats: &Arc<Mutex<StreamStats>>,
    queue: &Arc<RecorderQueue>,
    bus: &Arc<OutputBus>,
    prior_error: Option<String>,
) {
    let Some(mut active) = recorder.take() else {
        return;
    };
    let (raw_state, raw_outcome, raw_error) = raw_trial_snapshot(stats);
    let mark_incomplete = match raw_state {
        RawTrialPhase::Absent => prior_error.clone(),
        RawTrialPhase::Active | RawTrialPhase::Complete => prior_error
            .as_ref()
            .map(|error| format!("derived event MCAP incomplete: {error}")),
        RawTrialPhase::Incomplete => raw_error.clone().or_else(|| prior_error.clone()),
    };
    if let Some(reason) = mark_incomplete {
        active.mark_incomplete(reason);
    }
    if raw_state == RawTrialPhase::Absent {
        update_recording_stats(stats, bus, |recording| {
            recording.derived.phase = if prior_error.is_some() {
                DerivedMcapPhase::Failed {
                    outcome: wire::RecordingOutcome::FailedIncomplete,
                }
            } else {
                DerivedMcapPhase::Finalizing
            };
            if let Some(error) = &prior_error {
                recording.error = Some(error.clone());
            }
        });
    }
    let finalization = active.finalize();
    queue.release_recording_start();
    let final_stats = finalization.stats;
    let finalize_error = finalization.result.err().map(|error| error.to_string());
    let finish = recording_finish(
        raw_state,
        raw_outcome,
        raw_error.as_deref(),
        prior_error.as_deref(),
        finalize_error.as_deref(),
    );
    let recovering = raw_state == RawTrialPhase::Complete && finish.derived_failure();
    update_recording_stats(stats, bus, |recording| {
        recording.derived.live_progress(&final_stats);
        if !recovering {
            finish.apply(recording);
        }
    });
    if let Some(message) = finish.failure_report() {
        let (message, report) = queue.latch_failure(message.to_owned());
        if report {
            publish_recording_failure(bus, DiagnosticCategory::RecordingFinish, &message);
        }
    }
    if finish.derived_failure() {
        if raw_state == RawTrialPhase::Complete {
            complete_derived_recovery(stats, bus);
        } else {
            bus.force_diagnostics();
        }
    }
    let completed_path = {
        let stats = stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let raw_phase = stats.recording.raw.phase();
        let remove =
            stats.recording.derived.is_complete() || raw_phase == RawTrialPhase::Incomplete;
        stats.recording.path.clone().filter(|_| remove)
    };
    if let Some(path) = completed_path {
        remove_piezo_spool(Path::new(&path));
    }
}

fn cleanup_irrecoverable_piezo_spool(stats: &Arc<Mutex<StreamStats>>) {
    let path = {
        let stats = stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let raw_phase = stats.recording.raw.phase();
        let remove =
            stats.recording.derived.is_complete() || raw_phase == RawTrialPhase::Incomplete;
        if !remove {
            return;
        }
        stats.recording.path.clone()
    };
    if let Some(path) = path {
        remove_piezo_spool(Path::new(&path));
    }
}

enum RawSpoolTransition {
    KeepOpen,
    Finish,
    Discard,
}

fn raw_spool_transition(stats: &Arc<Mutex<StreamStats>>) -> RawSpoolTransition {
    match recording_raw_phase(stats) {
        RawTrialPhase::Active => RawSpoolTransition::KeepOpen,
        RawTrialPhase::Incomplete => RawSpoolTransition::Discard,
        RawTrialPhase::Absent | RawTrialPhase::Complete => RawSpoolTransition::Finish,
    }
}

fn transition_piezo_spool(
    spool: &mut Option<PiezoSpoolWriter>,
    stats: &Arc<Mutex<StreamStats>>,
    queue: &RecorderQueue,
    bus: &OutputBus,
) -> Option<String> {
    match raw_spool_transition(stats) {
        RawSpoolTransition::KeepOpen => None,
        RawSpoolTransition::Discard => {
            if let Some(spool) = spool.take() {
                spool.discard();
            }
            None
        }
        RawSpoolTransition::Finish => finish_piezo_spool(spool, stats, queue, bus),
    }
}

fn record_piezo_spool_failure(
    message: String,
    spool: &mut Option<PiezoSpoolWriter>,
    spool_failure: &mut Option<String>,
    derived_suspended: &mut bool,
    stats: &Arc<Mutex<StreamStats>>,
    queue: &RecorderQueue,
    bus: &OutputBus,
) {
    if let Some(spool) = spool.take() {
        spool.preserve();
    }
    let raw_phase = recording_raw_phase(stats);
    *spool_failure = Some(message.clone());
    match raw_phase {
        RawTrialPhase::Active => {
            *derived_suspended = true;
            queue.request_raw_fatal_failure(message.clone());
            update_recording_stats(stats, bus, |recording| {
                recording
                    .derived
                    .live_unavailable(DerivedMcapFailure::other(message.clone()));
            });
            publish_recording_failure(bus, DiagnosticCategory::PiezoSpool, &message);
        }
        RawTrialPhase::Complete => {
            *derived_suspended = true;
            {
                let mut stats = stats
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                stats.recording.raw.fail_finalization(message.clone());
            }
            update_recording_stats(stats, bus, |recording| {
                recording
                    .derived
                    .live_unavailable(DerivedMcapFailure::other(message.clone()));
            });
            let (_, report) = queue.latch_failure(message.clone());
            if report {
                publish_recording_failure(bus, DiagnosticCategory::PiezoSpool, &message);
            }
        }
        RawTrialPhase::Absent | RawTrialPhase::Incomplete => {
            let (retained, report) = queue.latch_failure(message);
            update_recording_stats(stats, bus, |recording| {
                recording.error = Some(retained.clone());
            });
            if report {
                publish_recording_failure(bus, DiagnosticCategory::PiezoSpool, &retained);
            }
        }
    }
}

fn finish_piezo_spool(
    spool: &mut Option<PiezoSpoolWriter>,
    stats: &Arc<Mutex<StreamStats>>,
    queue: &RecorderQueue,
    bus: &OutputBus,
) -> Option<String> {
    let finished = spool.take()?;
    match finished.finish() {
        Ok(()) => None,
        Err(error) => {
            let (message, report) = queue.latch_failure(error);
            update_recording_stats(stats, bus, |recording| {
                recording
                    .derived
                    .live_unavailable(DerivedMcapFailure::other(message.clone()));
            });
            if report {
                publish_recording_failure(bus, DiagnosticCategory::PiezoSpool, &message);
            }
            Some(message)
        }
    }
}

pub(super) fn recorder_worker(
    info: NativeDeviceInfo,
    queue: Arc<RecorderQueue>,
    stats: Arc<Mutex<StreamStats>>,
    bus: Arc<OutputBus>,
) {
    let mut recorder: Option<NativeRecorder> = None;
    let mut derived_suspended = false;
    let mut piezo_spool: Option<PiezoSpoolWriter> = None;
    let mut raw_piezo_epoch: Option<NativeRawRecordingEpoch> = None;
    let mut spool_failure: Option<String> = None;
    while let Some(item) = queue.wait_pop() {
        match item {
            RecorderItem::WriterStatus => {
                let Some(active) = recorder.as_ref() else {
                    continue;
                };
                let snapshot = active.stats();
                if snapshot.phase == NativeRecordingPhase::Failed {
                    let message = snapshot
                        .error
                        .clone()
                        .unwrap_or_else(|| "native MCAP writer failed".into());
                    update_recording_stats(&stats, &bus, |recording| {
                        copy_recording_progress(recording, &snapshot);
                    });
                    let raw_active = matches!(
                        recording_raw_phase(&stats),
                        RawTrialPhase::Active | RawTrialPhase::Complete
                    );
                    if raw_active {
                        derived_suspended = true;
                        let failure = DerivedMcapFailure::from_native_snapshot(&snapshot);
                        update_recording_stats(&stats, &bus, |recording| {
                            recording.derived.live_unavailable(failure);
                        });
                    } else {
                        finish_recording(&mut recorder, &stats, &queue, &bus, Some(message));
                    }
                } else {
                    update_recording_stats(&stats, &bus, |recording| {
                        copy_recording_progress(recording, &snapshot);
                    });
                }
            }
            RecorderItem::Input(RecorderInput::Start(path, configuration)) => {
                derived_suspended = false;
                raw_piezo_epoch = None;
                spool_failure = None;
                if queue.admission_failure().is_some()
                    && stats
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .recording
                        .phase()
                        == wire::RecordingPhase::Failed
                {
                    drop(configuration);
                    drop(path);
                    queue.complete_start_operation(false);
                    continue;
                }
                let raw_active = matches!(
                    recording_raw_phase(&stats),
                    RawTrialPhase::Active | RawTrialPhase::Complete
                );
                if raw_active {
                    match PiezoSpoolWriter::open(&path) {
                        Ok(spool) => piezo_spool = Some(spool),
                        Err(error) => {
                            let failure = DerivedMcapFailure::other(error.clone());
                            update_recording_stats(&stats, &bus, |recording| {
                                recording.derived.live_unavailable(failure);
                            });
                            derived_suspended = true;
                            spool_failure = Some(error.clone());
                            queue.request_raw_fatal_failure(error);
                            remove_piezo_spool(&path);
                            drop(configuration);
                            drop(path);
                            queue.complete_start_operation(false);
                            continue;
                        }
                    }
                }
                update_recording_stats(&stats, &bus, |recording| {
                    recording.path = Some(path.to_string_lossy().into_owned());
                    recording.derived = DerivedMcapStats {
                        phase: if raw_active {
                            DerivedMcapPhase::Live
                        } else {
                            DerivedMcapPhase::Starting
                        },
                        path: Some(path.to_string_lossy().into_owned()),
                        ..DerivedMcapStats::default()
                    };
                    recording.error = None;
                });
                let status_queue = Arc::clone(&queue);
                let external_reserve = queue.external_reserve_bytes(&info);
                match NativeRecorder::start_with_notifications_classified(
                    &path,
                    &info,
                    Some(&configuration),
                    external_reserve,
                    Arc::new(move || status_queue.notify_writer_status()),
                ) {
                    Ok(active) => {
                        recorder = Some(active);
                        update_recording_stats(&stats, &bus, |recording| {
                            if recording.derived.phase == DerivedMcapPhase::Starting {
                                recording.derived.phase = DerivedMcapPhase::Live;
                            }
                        });
                    }
                    Err(error) => {
                        let start_message = format!("could not start native recording: {error}");
                        let failure =
                            DerivedMcapFailure::from_native_error(&error, start_message.clone());
                        let (message, report) = if raw_active {
                            (start_message, false)
                        } else {
                            queue.latch_failure(start_message)
                        };
                        update_recording_stats(&stats, &bus, |recording| {
                            if raw_active {
                                recording.derived.live_unavailable(failure);
                            } else {
                                recording.derived.phase = DerivedMcapPhase::Failed {
                                    outcome: wire::RecordingOutcome::AbortedIncomplete,
                                };
                                recording.error = Some(message.clone());
                            }
                        });
                        if raw_active {
                            derived_suspended = true;
                        } else {
                            if let Some(spool) = piezo_spool.take() {
                                spool.discard();
                            }
                            if report {
                                publish_recording_failure(
                                    &bus,
                                    DiagnosticCategory::RecordingStart,
                                    &message,
                                );
                            }
                        }
                    }
                }
                drop(configuration);
                drop(path);
                queue.complete_start_operation(recorder.is_some());
            }
            RecorderItem::Input(RecorderInput::Batch(batch)) => {
                let bytes = batch
                    .retained_bytes()
                    .saturating_add(super::recorder_queue::RECORDING_BATCH_HANDOFF_OVERHEAD);
                if derived_suspended {
                    drop(batch);
                } else if let Some(active) = recorder.as_mut() {
                    match active.submit_classified(batch) {
                        Ok(()) => {}
                        Err(error) => {
                            let raw_active = matches!(
                                recording_raw_phase(&stats),
                                RawTrialPhase::Active | RawTrialPhase::Complete
                            );
                            if raw_active {
                                derived_suspended = true;
                                let failure = DerivedMcapFailure::from_native_error(
                                    &error,
                                    error.to_string(),
                                );
                                update_recording_stats(&stats, &bus, |recording| {
                                    recording.derived.live_unavailable(failure);
                                });
                            } else {
                                let (message, report) = queue.latch_failure(error.to_string());
                                update_recording_stats(&stats, &bus, |recording| {
                                    recording.error = Some(message.clone());
                                });
                                if report {
                                    publish_recording_failure(
                                        &bus,
                                        DiagnosticCategory::RecordingSubmit,
                                        &message,
                                    );
                                }
                                finish_recording(
                                    &mut recorder,
                                    &stats,
                                    &queue,
                                    &bus,
                                    Some(message.clone()),
                                );
                            }
                        }
                    }
                } else {
                    drop(batch);
                }
                queue.complete_batch_operation(bytes);
            }
            RecorderItem::Input(RecorderInput::Piezo(batch)) => {
                let bytes = batch
                    .retained_bytes()
                    .saturating_add(super::recorder_queue::RECORDING_BATCH_HANDOFF_OVERHEAD);
                if let Some(spool) = piezo_spool.as_mut()
                    && let Err(error) = spool.append(&batch)
                {
                    record_piezo_spool_failure(
                        format!("piezo spool write failed: {error}"),
                        &mut piezo_spool,
                        &mut spool_failure,
                        &mut derived_suspended,
                        &stats,
                        &queue,
                        &bus,
                    );
                }
                if derived_suspended {
                    drop(batch);
                } else if let Some(active) = recorder.as_mut() {
                    if let Err(error) = active.submit_piezo_classified(batch) {
                        let raw_active = matches!(
                            recording_raw_phase(&stats),
                            RawTrialPhase::Active | RawTrialPhase::Complete
                        );
                        if raw_active {
                            derived_suspended = true;
                            let failure =
                                DerivedMcapFailure::from_native_error(&error, error.to_string());
                            update_recording_stats(&stats, &bus, |recording| {
                                recording.derived.live_unavailable(failure);
                            });
                        } else {
                            let (message, report) = queue.latch_failure(error.to_string());
                            update_recording_stats(&stats, &bus, |recording| {
                                recording.error = Some(message.clone());
                            });
                            if report {
                                publish_recording_failure(
                                    &bus,
                                    DiagnosticCategory::RecordingSubmit,
                                    &message,
                                );
                            }
                            finish_recording(
                                &mut recorder,
                                &stats,
                                &queue,
                                &bus,
                                Some(message.clone()),
                            );
                        }
                    }
                } else {
                    drop(batch);
                }
                queue.complete_batch_operation(bytes);
            }
            RecorderItem::Input(RecorderInput::RawPiezo { epoch, batch }) => {
                let bytes = batch
                    .retained_bytes()
                    .saturating_add(super::recorder_queue::RECORDING_BATCH_HANDOFF_OVERHEAD);
                if let Some(current) = raw_piezo_epoch
                    && current != epoch
                {
                    record_piezo_spool_failure(
                        format!(
                            "raw piezo batch epoch {} does not match recording epoch {}",
                            epoch.sequence(),
                            current.sequence()
                        ),
                        &mut piezo_spool,
                        &mut spool_failure,
                        &mut derived_suspended,
                        &stats,
                        &queue,
                        &bus,
                    );
                    drop(batch);
                    queue.complete_raw_piezo_operation(bytes);
                    continue;
                }
                raw_piezo_epoch = Some(epoch);
                let spool_result = match piezo_spool.as_mut() {
                    Some(spool) => spool.append(&batch),
                    None => {
                        if matches!(
                            recording_raw_phase(&stats),
                            RawTrialPhase::Active | RawTrialPhase::Complete
                        ) {
                            Err("piezo spool is unavailable for a raw piezo batch".into())
                        } else {
                            Ok(())
                        }
                    }
                };
                if let Err(error) = spool_result {
                    record_piezo_spool_failure(
                        format!("piezo spool write failed: {error}"),
                        &mut piezo_spool,
                        &mut spool_failure,
                        &mut derived_suspended,
                        &stats,
                        &queue,
                        &bus,
                    );
                    drop(batch);
                    queue.complete_raw_piezo_operation(bytes);
                    continue;
                }
                if derived_suspended {
                    drop(batch);
                } else if let Some(active) = recorder.as_mut() {
                    if let Err(error) = active.submit_piezo_classified(batch) {
                        let raw_active = matches!(
                            recording_raw_phase(&stats),
                            RawTrialPhase::Active | RawTrialPhase::Complete
                        );
                        if raw_active {
                            derived_suspended = true;
                            let failure =
                                DerivedMcapFailure::from_native_error(&error, error.to_string());
                            update_recording_stats(&stats, &bus, |recording| {
                                recording.derived.live_unavailable(failure);
                            });
                        } else {
                            let (message, report) = queue.latch_failure(error.to_string());
                            update_recording_stats(&stats, &bus, |recording| {
                                recording.error = Some(message.clone());
                            });
                            if report {
                                publish_recording_failure(
                                    &bus,
                                    DiagnosticCategory::RecordingSubmit,
                                    &message,
                                );
                            }
                            finish_recording(
                                &mut recorder,
                                &stats,
                                &queue,
                                &bus,
                                Some(message.clone()),
                            );
                        }
                    }
                } else {
                    drop(batch);
                }
                queue.complete_raw_piezo_operation(bytes);
            }
            RecorderItem::Input(RecorderInput::Stop) => {
                if let Some(error) = transition_piezo_spool(&mut piezo_spool, &stats, &queue, &bus)
                {
                    spool_failure = Some(error);
                }
                if recorder.is_none() {
                    let raw_state = recording_raw_phase(&stats);
                    let derived_unavailable = stats
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .recording
                        .derived
                        .is_unavailable();
                    if raw_state == RawTrialPhase::Complete && derived_unavailable {
                        complete_derived_recovery(&stats, &bus);
                        queue.complete_control_operation();
                        continue;
                    }
                    if queue.admission_failure().is_some() || raw_state != RawTrialPhase::Absent {
                        cleanup_irrecoverable_piezo_spool(&stats);
                        queue.complete_control_operation();
                        continue;
                    }
                    super::output::publish_error(
                        &bus,
                        DiagnosticCategory::RecordingStop,
                        "recording stop rejected because no recording is active",
                    );
                    bus.force_diagnostics();
                    queue.complete_control_operation();
                    continue;
                }
                let prior_error = queue.admission_failure().or_else(|| spool_failure.clone());
                finish_recording(&mut recorder, &stats, &queue, &bus, prior_error);
                queue.complete_control_operation();
            }
            RecorderItem::Input(RecorderInput::Abort(error)) => {
                if let Some(spool_error) =
                    transition_piezo_spool(&mut piezo_spool, &stats, &queue, &bus)
                {
                    spool_failure = Some(spool_error);
                }
                if recorder.is_none() {
                    if recording_raw_phase(&stats) == RawTrialPhase::Incomplete {
                        let (message, _) = queue.latch_failure(error);
                        publish_recording_failure(
                            &bus,
                            DiagnosticCategory::RecordingAbort,
                            &message,
                        );
                    }
                    cleanup_irrecoverable_piezo_spool(&stats);
                } else {
                    let prior_error = Some(match spool_failure.take() {
                        Some(spool_error) => format!("{error}; {spool_error}"),
                        None => error,
                    });
                    finish_recording(&mut recorder, &stats, &queue, &bus, prior_error);
                }
                queue.complete_control_operation();
            }
            RecorderItem::Input(RecorderInput::Shutdown) => {
                if let Some(spool_error) =
                    transition_piezo_spool(&mut piezo_spool, &stats, &queue, &bus)
                {
                    spool_failure = Some(spool_error);
                }
                if recorder.is_none() {
                    let raw_state = recording_raw_phase(&stats);
                    let derived_unavailable = stats
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .recording
                        .derived
                        .is_unavailable();
                    if raw_state == RawTrialPhase::Complete && derived_unavailable {
                        complete_derived_recovery(&stats, &bus);
                    } else {
                        cleanup_irrecoverable_piezo_spool(&stats);
                    }
                } else {
                    let prior_error = queue.admission_failure().or_else(|| spool_failure.clone());
                    finish_recording(&mut recorder, &stats, &queue, &bus, prior_error);
                }
                queue.complete_control_operation();
                break;
            }
        }
    }
    if let Some(spool_error) = transition_piezo_spool(&mut piezo_spool, &stats, &queue, &bus) {
        spool_failure = Some(spool_error);
    }
    if recorder.is_some() {
        let prior_error = Some(match spool_failure.take() {
            Some(spool_error) => {
                format!("recording worker stopped before an explicit stop; {spool_error}")
            }
            None => "recording worker stopped before an explicit stop".into(),
        });
        finish_recording(&mut recorder, &stats, &queue, &bus, prior_error);
    }
}

pub(super) fn reject_recording_start(
    stats: &Mutex<StreamStats>,
    queue: &RecorderQueue,
    bus: &OutputBus,
    path: &Path,
    recording_requested: bool,
    message: &str,
) -> Result<(), String> {
    let pending_control = queue.has_pending_control_operations();
    {
        let mut stats = stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !recording_requested
            && !pending_control
            && matches!(
                stats.recording.phase(),
                wire::RecordingPhase::Idle | wire::RecordingPhase::Completed
            )
        {
            stats.recording = RecordingStats {
                path: Some(path.to_string_lossy().into_owned()),
                error: Some(message.chars().take(512).collect()),
                ..RecordingStats::default()
            };
        }
    }
    bus.force_diagnostics();
    let packet = super::output::error_packet(
        DiagnosticCategory::RecordingStart,
        &message.chars().take(512).collect::<String>(),
    )?;
    bus.publish_critical(packet)
}

#[derive(Clone, Copy)]
pub(super) enum RecordingCamera<'a> {
    Connected(&'a NativeCamera),
    #[cfg(test)]
    Unavailable,
}

pub(super) struct RecordingStart<'a> {
    pub(super) queue: &'a RecorderQueue,
    pub(super) camera: RecordingCamera<'a>,
    pub(super) info: &'a NativeDeviceInfo,
    pub(super) pending_sensor: &'a SensorCall,
    pub(super) pending_display: bool,
    pub(super) configuration: &'a mut CameraConfigurationState,
    pub(super) capabilities_packet: Option<&'a [u8]>,
    pub(super) requires_reopen: bool,
    pub(super) recording: &'a mut RecordingRuntime,
    pub(super) preview_settings: &'a mut PreviewSettings,
    pub(super) preview_slot: &'a LatestSlot<PreviewInput>,
    pub(super) stats: &'a Arc<Mutex<StreamStats>>,
    pub(super) bus: &'a Arc<OutputBus>,
    pub(super) hot_pixel: HotPixelRecordingEvidence<'a>,
}

impl RecordingStart<'_> {
    #[cfg(test)]
    pub(super) fn submit(self, path: &Path, requested_accumulation: u32) -> Result<(), String> {
        self.submit_with_context(
            path,
            requested_accumulation,
            &recording_context::RecordingContext::default(),
        )
    }

    pub(super) fn submit_with_context(
        self,
        path: &Path,
        requested_accumulation: u32,
        context: &recording_context::RecordingContext,
    ) -> Result<(), String> {
        let admission = (|| {
            let phase = self
                .stats
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .recording
                .phase();
            if let Some(reason) = super::camera_configuration::camera_reopen_block_reason(
                self.pending_sensor.is_pending(),
                self.recording.is_requested(),
                self.queue.has_pending_control_operations(),
                phase,
            ) {
                return Err(reason.to_owned());
            }
            if self.recording.raw_is_finalizing() {
                return Err(
                    "raw EVT3 evidence from the previous recording is still finalizing".into(),
                );
            }
            if self.recording.raw_is_active() {
                return Err("a raw EVT3 trial recording is already active".into());
            }
            if let Some(error) = self.queue.admission_failure() {
                return Err(format!(
                    "recording is locked after a failed derived event MCAP: {error}"
                ));
            }
            if requested_accumulation > native_preview::MAX_ACCUMULATION_MS {
                return Err("requested preview accumulation exceeds 10000 ms".into());
            }
            if self.pending_display
                && requested_accumulation > 0
                && requested_accumulation != self.preview_settings.accumulation_ms
            {
                return Err("wait for the outstanding display settings before changing the recording preview window".into());
            }
            let mut configuration = self.configuration.clone();
            if requested_accumulation > 0
                && let CameraConfigurationState::Available(state) = &mut configuration
            {
                state.visualization.accumulation_ms = requested_accumulation;
            }
            let snapshot = recording_start_configuration(
                path,
                self.pending_sensor,
                configuration.state(),
                self.capabilities_packet,
                self.requires_reopen,
                context,
                self.hot_pixel,
            )?;
            #[allow(clippy::infallible_destructuring_match)]
            let camera = match self.camera {
                RecordingCamera::Connected(camera) => camera,
                #[cfg(test)]
                RecordingCamera::Unavailable => {
                    return Err("raw EVT3 evidence requires an open camera connection".to_owned());
                }
            };
            recording_destination_available(path)?;
            let prepared = RawRecordingPreparation::prepare(RawRecordingRequest {
                recording_path: path,
                info: self.info,
                model: camera.model(),
                configuration: &snapshot,
            })
            .map_err(|error| format!("could not prepare raw EVT3 evidence: {error}"))?;
            let reservation = camera
                .reserve_raw_recording()
                .map_err(|error| format!("could not reserve the raw EVT3 block sink: {error}"))?;
            let evt3_state = reservation.evt3_state();
            let session = match prepared.start(evt3_state) {
                Ok(session) => session,
                Err(error) => {
                    drop(reservation);
                    remove_piezo_spool(path);
                    return Err(format!("could not create raw EVT3 evidence: {error}"));
                }
            };
            let raw_path = session.path().to_path_buf();
            let epoch = match reservation.install(session.sink()) {
                Ok(epoch) => epoch,
                Err(error) => {
                    let stop = session.stop(
                        || false,
                        || (native_camera::NativeRawSinkTelemetry::default(), None),
                        Some(RawAbort::Failure(format!(
                            "raw EVT3 block sink installation failed: {error}"
                        ))),
                    );
                    let report = stop.finish();
                    apply_raw_stop(&report, self.stats, self.bus);
                    remove_piezo_spool(path);
                    return Err(format!(
                        "could not install the raw EVT3 block sink: {error}"
                    ));
                }
            };
            if let Err(error) = session.wait_ready() {
                let stop = stop_raw_recording(
                    camera,
                    session,
                    Some(RawAbort::Failure(format!(
                        "raw EVT3 container preamble failed: {error}"
                    ))),
                );
                let report = stop.finish();
                apply_raw_stop(&report, self.stats, self.bus);
                remove_piezo_spool(path);
                return Err(format!("could not create raw EVT3 evidence: {error}"));
            }
            update_recording_stats(self.stats, self.bus, |recording| {
                recording.raw = RawTrialState::active(raw_path.to_string_lossy().into_owned());
                recording.path = Some(path.to_string_lossy().into_owned());
                recording.error = None;
                recording.derived = DerivedMcapStats {
                    phase: DerivedMcapPhase::Live,
                    path: Some(path.to_string_lossy().into_owned()),
                    ..DerivedMcapStats::default()
                };
            });
            if let Err(error) = self
                .queue
                .push_control(RecorderInput::Start(path.to_path_buf(), snapshot))
            {
                let stop = stop_raw_recording(
                    camera,
                    session,
                    Some(RawAbort::Failure(
                        "the derived event MCAP start was refused".into(),
                    )),
                );
                let report = stop.finish();
                apply_raw_stop(&report, self.stats, self.bus);
                remove_piezo_spool(path);
                return Err(format!(
                    "could not start the derived event MCAP after raw evidence activation: {error}"
                ));
            }
            Ok((configuration, session, epoch))
        })();
        match admission {
            Ok((configuration, session, epoch)) => {
                *self.configuration = configuration;
                self.recording.begin_raw(session, epoch);
                if requested_accumulation > 0 {
                    self.preview_settings.accumulation_ms = requested_accumulation;
                    self.preview_settings.generation =
                        self.preview_settings.generation.saturating_add(1);
                    update_preview_slot(
                        self.preview_slot,
                        self.stats,
                        self.bus,
                        self.preview_settings,
                        None,
                    );
                }
                self.recording.activate_request();
                Ok(())
            }
            Err(error) => reject_recording_start(
                self.stats,
                self.queue,
                self.bus,
                path,
                self.recording.is_requested(),
                &error,
            ),
        }
    }
}

#[cfg(test)]
pub(super) fn queue_recording_start(
    queue: &RecorderQueue,
    path: &Path,
    pending: &Option<super::camera_configuration::PendingSensorConfiguration>,
    state: Option<&capture_protocol_core::configuration::ConfigurationState>,
    capabilities_packet: Option<&[u8]>,
    recording_requires_reopen: bool,
) -> Result<(), String> {
    let pending = match pending {
        Some(pending) => {
            SensorCall::Pending(super::camera_configuration::PendingSensorConfiguration {
                ticket: pending.ticket,
                requested: pending.requested.clone(),
                previous: pending.previous.clone(),
            })
        }
        None => SensorCall::Idle,
    };
    queue_recording_start_with_context(
        queue,
        path,
        &pending,
        state,
        capabilities_packet,
        recording_requires_reopen,
        &recording_context::RecordingContext::default(),
    )
}

#[cfg(test)]
pub(super) fn queue_recording_start_typed(
    queue: &RecorderQueue,
    path: &Path,
    pending: &SensorCall,
    state: Option<&capture_protocol_core::configuration::ConfigurationState>,
    capabilities_packet: Option<&[u8]>,
    recording_requires_reopen: bool,
) -> Result<(), String> {
    queue_recording_start_with_context(
        queue,
        path,
        pending,
        state,
        capabilities_packet,
        recording_requires_reopen,
        &recording_context::RecordingContext::default(),
    )
}

#[cfg(test)]
pub(super) fn queue_recording_start_with_context(
    queue: &RecorderQueue,
    path: &Path,
    pending: &SensorCall,
    state: Option<&capture_protocol_core::configuration::ConfigurationState>,
    capabilities_packet: Option<&[u8]>,
    recording_requires_reopen: bool,
    context: &recording_context::RecordingContext,
) -> Result<(), String> {
    queue_recording_start_with_context_and_evidence(
        queue,
        path,
        pending,
        state,
        capabilities_packet,
        recording_requires_reopen,
        context,
        HotPixelRecordingEvidence::Unavailable("no_completed_baseline"),
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn queue_recording_start_with_context_and_evidence(
    queue: &RecorderQueue,
    path: &Path,
    pending: &SensorCall,
    state: Option<&capture_protocol_core::configuration::ConfigurationState>,
    capabilities_packet: Option<&[u8]>,
    recording_requires_reopen: bool,
    context: &recording_context::RecordingContext,
    hot_pixel: HotPixelRecordingEvidence<'_>,
) -> Result<(), String> {
    let snapshot = recording_start_configuration(
        path,
        pending,
        state,
        capabilities_packet,
        recording_requires_reopen,
        context,
        hot_pixel,
    )?;
    queue.push_control(RecorderInput::Start(path.to_path_buf(), snapshot))
}
