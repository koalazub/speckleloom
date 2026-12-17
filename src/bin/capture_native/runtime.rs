use std::{
    sync::{Arc, Mutex},
    thread,
};

use native_camera::{NativeCamera, NativeRawMembership, NativeRawRecordingEpoch};

use super::{
    output::OutputBus,
    raw_recording::{
        RawAbort, RawRecordingSession, RawRecordingStop, apply_raw_stop,
        fail_raw_finalization_panic, spawn_raw_finalization, stop_raw_recording,
    },
    recorder_queue::RecorderQueue,
    recording_error::RawFinalizeFailure,
    state::StreamStats,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum RecordingRequest {
    #[default]
    Inactive,
    Active,
}

impl RecordingRequest {
    pub(super) fn is_requested(self) -> bool {
        matches!(self, Self::Active)
    }
}

#[derive(Default)]
pub(super) enum RawRecordingSlot {
    #[default]
    Idle,
    Active {
        session: RawRecordingSession,
        epoch: NativeRawRecordingEpoch,
    },
    Stopping {
        stop: RawRecordingStop,
        epoch: NativeRawRecordingEpoch,
    },
    Finalizing(thread::JoinHandle<()>),
}

#[derive(Default)]
pub(super) struct RecordingRuntime {
    request: RecordingRequest,
    raw: RawRecordingSlot,
}

impl RecordingRuntime {
    pub(super) fn is_requested(&self) -> bool {
        self.request.is_requested()
    }

    pub(super) fn activate_request(&mut self) {
        self.request = RecordingRequest::Active;
    }

    pub(super) fn deactivate_request(&mut self) {
        self.request = RecordingRequest::Inactive;
    }

    pub(super) fn raw_is_active(&self) -> bool {
        matches!(self.raw, RawRecordingSlot::Active { .. })
    }

    pub(super) fn raw_is_finalizing(&self) -> bool {
        matches!(
            self.raw,
            RawRecordingSlot::Stopping { .. } | RawRecordingSlot::Finalizing(_)
        )
    }

    pub(super) fn active_raw_epoch(&self) -> Option<NativeRawRecordingEpoch> {
        match &self.raw {
            RawRecordingSlot::Active { epoch, .. } => Some(*epoch),
            RawRecordingSlot::Idle
            | RawRecordingSlot::Stopping { .. }
            | RawRecordingSlot::Finalizing(_) => None,
        }
    }

    fn recording_raw_epoch(&self) -> Option<NativeRawRecordingEpoch> {
        match &self.raw {
            RawRecordingSlot::Active { epoch, .. } | RawRecordingSlot::Stopping { epoch, .. } => {
                Some(*epoch)
            }
            RawRecordingSlot::Idle | RawRecordingSlot::Finalizing(_) => None,
        }
    }

    pub(super) fn accepts_membership(&self, membership: Option<NativeRawMembership>) -> bool {
        match membership {
            None => self.is_requested(),
            Some(NativeRawMembership::Unrecorded) => false,
            Some(NativeRawMembership::RawRecording { epoch }) => {
                self.is_requested() && self.recording_raw_epoch() == Some(epoch)
            }
        }
    }

    pub(super) fn begin_raw(
        &mut self,
        session: RawRecordingSession,
        epoch: NativeRawRecordingEpoch,
    ) {
        self.raw = RawRecordingSlot::Active { session, epoch };
    }

    pub(super) fn detach_active_raw(
        &mut self,
        camera: &NativeCamera,
        abort: Option<RawAbort>,
    ) -> Option<NativeRawRecordingEpoch> {
        let slot = std::mem::replace(&mut self.raw, RawRecordingSlot::Idle);
        match slot {
            RawRecordingSlot::Active { session, epoch } => {
                let stop = stop_raw_recording(camera, session, abort);
                self.raw = RawRecordingSlot::Stopping { stop, epoch };
                Some(epoch)
            }
            other => {
                self.raw = other;
                None
            }
        }
    }

    pub(super) fn finalize_detached_raw(
        &mut self,
        stats: &Arc<Mutex<StreamStats>>,
        queue: &Arc<RecorderQueue>,
        bus: &Arc<OutputBus>,
    ) -> bool {
        let slot = std::mem::replace(&mut self.raw, RawRecordingSlot::Idle);
        match slot {
            RawRecordingSlot::Stopping { stop, .. } => {
                self.raw = RawRecordingSlot::Finalizing(spawn_raw_finalization(
                    stop,
                    Arc::clone(stats),
                    Arc::clone(queue),
                    Arc::clone(bus),
                ));
                true
            }
            other => {
                self.raw = other;
                false
            }
        }
    }

    pub(super) fn poll_raw_finalization(
        &mut self,
        stats: &Arc<Mutex<StreamStats>>,
        queue: &RecorderQueue,
        bus: &OutputBus,
    ) {
        let slot = std::mem::replace(&mut self.raw, RawRecordingSlot::Idle);
        match slot {
            RawRecordingSlot::Finalizing(handle) if handle.is_finished() => {
                if handle.join().is_err() {
                    fail_raw_finalization_panic(stats, queue, bus);
                }
            }
            other => {
                self.raw = other;
            }
        }
    }

    pub(super) fn join_finalization_for_shutdown(
        &mut self,
        stats: &Arc<Mutex<StreamStats>>,
        queue: &RecorderQueue,
        bus: &OutputBus,
    ) -> Option<RawFinalizeFailure> {
        let slot = std::mem::replace(&mut self.raw, RawRecordingSlot::Idle);
        match slot {
            RawRecordingSlot::Finalizing(handle) => {
                if handle.join().is_err() {
                    fail_raw_finalization_panic(stats, queue, bus)
                } else {
                    None
                }
            }
            other => {
                self.raw = other;
                None
            }
        }
    }

    pub(super) fn abort_active_raw_for_shutdown(
        &mut self,
        camera: Option<&NativeCamera>,
        abort: RawAbort,
        stats: &Arc<Mutex<StreamStats>>,
        bus: &OutputBus,
    ) -> Option<RawFinalizeFailure> {
        let slot = std::mem::replace(&mut self.raw, RawRecordingSlot::Idle);
        match slot {
            RawRecordingSlot::Active { session, .. } => {
                let stop = match camera {
                    Some(camera) => stop_raw_recording(camera, session, Some(abort)),
                    None => session.stop(
                        || false,
                        || (native_camera::NativeRawSinkTelemetry::default(), None),
                        Some(abort),
                    ),
                };
                apply_raw_stop(&stop.finish(), stats, bus)
            }
            RawRecordingSlot::Stopping { stop, .. } => apply_raw_stop(&stop.finish(), stats, bus),
            other => {
                self.raw = other;
                None
            }
        }
    }
}
