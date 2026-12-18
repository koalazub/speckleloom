use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use native_replay::replay_core::{ReplayClipMode, ReplayExportCompletion, ReplayExportRequest};

use crate::{
    output::OutputBus,
    protocol::{self, wire},
    replay_clip,
    session::panic_message,
    transport::ControlEvent,
};

struct ExportCompletion {
    request_id: u64,
    result: Result<(), String>,
}

struct ActiveExport {
    request_id: u64,
    cancel: Arc<AtomicBool>,
    finished: mpsc::Receiver<ExportCompletion>,
    handle: Option<thread::JoinHandle<Result<(), String>>>,
}

pub(super) struct ExportHandle {
    active: Option<ActiveExport>,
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
            replay_clip::ClipMode::OriginalEvents => wire::ClipExportMode::OriginalEvents,
            replay_clip::ClipMode::FilteredDerived => wire::ClipExportMode::FilteredDerived,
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

fn clip_mode_to_replay(mode: ReplayClipMode) -> replay_clip::ClipMode {
    match mode {
        ReplayClipMode::OriginalEvents => replay_clip::ClipMode::OriginalEvents,
        ReplayClipMode::FilteredDerived => replay_clip::ClipMode::FilteredDerived,
    }
}

impl ExportHandle {
    pub(super) fn new() -> Self {
        Self { active: None }
    }

    pub(super) fn start_export(
        &mut self,
        request: ReplayExportRequest,
        output_bus: &OutputBus,
    ) -> Result<(), String> {
        let ReplayExportRequest {
            request_id,
            generation,
            input_path,
            output_path,
            start_us,
            end_us_exclusive,
            clip_mode,
            filters,
        } = request;
        let cancel = Arc::new(AtomicBool::new(false));
        let (finished_sender, finished) = mpsc::channel();
        let output_bus = output_bus.clone();
        let wake = output_bus.wake();
        let input: PathBuf = input_path;
        let output_path: PathBuf = output_path;
        let mode = clip_mode_to_replay(clip_mode);
        let cancel_thread = Arc::clone(&cancel);
        let spawned = thread::Builder::new()
            .name("replay-clip-export".into())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || -> Result<(), String> {
                        let mut progress_error: Option<String> = None;
                        let mut last_progress = Instant::now() - Duration::from_secs(1);
                        let result = replay_clip::export_clip(
                            &input,
                            &output_path,
                            start_us,
                            end_us_exclusive,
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
                                    wire::ReplayAnalysisOutcomeKind::Exported,
                                    None,
                                    Some(&receipt),
                                )
                            }
                            Err(replay_clip::ClipError::Cancelled) => {
                                protocol::replay_export_result(
                                    generation,
                                    request_id,
                                    wire::ReplayAnalysisOutcomeKind::ExportCancelled,
                                    Some("clip export was cancelled"),
                                    None,
                                )
                            }
                            Err(replay_clip::ClipError::Rejected(message)) => {
                                protocol::replay_export_result(
                                    generation,
                                    request_id,
                                    wire::ReplayAnalysisOutcomeKind::ExportFailed,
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
                        if let Err(error) = wake.send(ControlEvent::ExportFinished(request_id))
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
                .unwrap_or_else(|panic| {
                    Err(format!(
                        "clip export worker panicked: {}",
                        panic_message(panic.as_ref())
                    ))
                });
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
            });
        let handle = match spawned {
            Ok(handle) => handle,
            Err(error) => return Err(error.to_string()),
        };
        self.active = Some(ActiveExport {
            request_id,
            cancel,
            finished,
            handle: Some(handle),
        });
        Ok(())
    }

    pub(super) fn cancel_export(&mut self) {
        if let Some(active) = self.active.as_ref() {
            active.cancel.store(true, Ordering::Release);
        }
    }

    pub(super) fn poll_export(&mut self) -> Result<Option<ReplayExportCompletion>, String> {
        let completion = {
            let Some(active) = self.active.as_mut() else {
                return Ok(None);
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
                            return Ok(None);
                        }
                        break None;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => break None,
                }
            }
        };
        let Some(mut active) = self.active.take() else {
            return Ok(None);
        };
        let thread_result = match active.handle.take() {
            Some(handle) => match handle.join() {
                Ok(result) => result,
                Err(panic) => {
                    return Err(format!(
                        "clip export worker panicked: {}",
                        panic_message(panic.as_ref())
                    ));
                }
            },
            None => Ok(()),
        };
        let merged = match completion {
            Some(result) => merge_export_results(result, thread_result),
            None if thread_result.is_ok() => {
                Err("clip export worker exited without completion".to_owned())
            }
            None => thread_result,
        };
        match merged {
            Ok(()) => Ok(Some(ReplayExportCompletion {
                request_id: active.request_id,
                result: Ok(()),
            })),
            Err(error) => Err(error),
        }
    }

    pub(super) fn close_export(&mut self) -> Result<(), String> {
        let Some(mut active) = self.active.take() else {
            return Ok(());
        };
        active.cancel.store(true, Ordering::Release);
        match active.handle.take() {
            Some(handle) => match handle.join() {
                Ok(result) => result,
                Err(panic) => Err(format!(
                    "clip export worker panicked: {}",
                    panic_message(panic.as_ref())
                )),
            },
            None => Ok(()),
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
