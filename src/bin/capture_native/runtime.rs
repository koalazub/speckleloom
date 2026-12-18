use std::{
    sync::{Arc, Mutex},
    thread,
};

use native_acquisition::{RawSlotState, RecordEpoch, RecordingMembership, RecordingRuntimeCore};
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

enum RawPayload {
    Active {
        session: RawRecordingSession,
        native_epoch: NativeRawRecordingEpoch,
    },
    Stopping {
        stop: RawRecordingStop,
    },
    Finalizing(thread::JoinHandle<()>),
}

#[derive(Default)]
pub(super) struct RecordingRuntime {
    core: RecordingRuntimeCore,
    payload: Option<RawPayload>,
}

pub(super) fn recording_membership(membership: Option<NativeRawMembership>) -> RecordingMembership {
    match membership {
        None => RecordingMembership::Live,
        Some(NativeRawMembership::Unrecorded) => RecordingMembership::Unrecorded,
        Some(NativeRawMembership::RawRecording { epoch }) => {
            RecordingMembership::RawEpoch(RecordEpoch::from_sequence(epoch.sequence()))
        }
    }
}

impl RecordingRuntime {
    pub(super) fn core_mut(&mut self) -> &mut RecordingRuntimeCore {
        &mut self.core
    }

    pub(super) fn is_requested(&self) -> bool {
        self.core.is_requested()
    }

    pub(super) fn activate_request(&mut self) {
        self.core.activate_request();
    }

    pub(super) fn deactivate_request(&mut self) {
        self.core.deactivate_request();
    }

    pub(super) fn raw_is_active(&self) -> bool {
        self.core.raw_is_active()
    }

    pub(super) fn raw_is_finalizing(&self) -> bool {
        self.core.raw_is_finalizing()
    }

    #[cfg(test)]
    pub(super) fn active_raw_epoch(&self) -> Option<NativeRawRecordingEpoch> {
        self.core
            .active_raw_epoch()
            .map(|epoch| NativeRawRecordingEpoch::from_sequence(epoch.sequence()))
    }

    #[cfg(test)]
    pub(super) fn accepts_membership(&self, membership: Option<NativeRawMembership>) -> bool {
        recording_membership(membership).accepted_by(&self.core)
    }

    pub(super) fn begin_raw(
        &mut self,
        session: RawRecordingSession,
        epoch: NativeRawRecordingEpoch,
    ) {
        self.core
            .raw_mut()
            .begin_at(RecordEpoch::from_sequence(epoch.sequence()));
        self.payload = Some(RawPayload::Active {
            session,
            native_epoch: epoch,
        });
    }

    pub(super) fn detach_active_raw(
        &mut self,
        camera: &NativeCamera,
        abort: Option<RawAbort>,
    ) -> Option<NativeRawRecordingEpoch> {
        self.core.raw_mut().detach()?;
        match self.payload.take() {
            Some(RawPayload::Active {
                session,
                native_epoch,
            }) => {
                let stop = stop_raw_recording(camera, session, abort);
                self.payload = Some(RawPayload::Stopping { stop });
                Some(native_epoch)
            }
            other => {
                self.payload = other;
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
        if !self.core.raw_mut().begin_finalization() {
            return false;
        }
        match self.payload.take() {
            Some(RawPayload::Stopping { stop, .. }) => {
                self.payload = Some(RawPayload::Finalizing(spawn_raw_finalization(
                    stop,
                    Arc::clone(stats),
                    Arc::clone(queue),
                    Arc::clone(bus),
                )));
                true
            }
            other => {
                self.payload = other;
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
        if !matches!(self.core.raw().state(), RawSlotState::Finalizing { .. }) {
            return;
        }
        match self.payload.take() {
            Some(RawPayload::Finalizing(handle)) if handle.is_finished() => {
                if handle.join().is_err() {
                    fail_raw_finalization_panic(stats, queue, bus);
                }
                self.core.raw_mut().complete_finalization();
            }
            other => {
                self.payload = other;
            }
        }
    }

    pub(super) fn join_finalization_for_shutdown(
        &mut self,
        stats: &Arc<Mutex<StreamStats>>,
        queue: &RecorderQueue,
        bus: &OutputBus,
    ) -> Option<RawFinalizeFailure> {
        match self.payload.take() {
            Some(RawPayload::Finalizing(handle)) => {
                let result = if handle.join().is_err() {
                    fail_raw_finalization_panic(stats, queue, bus)
                } else {
                    None
                };
                self.core.raw_mut().complete_finalization();
                result
            }
            other => {
                self.payload = other;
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
        let active = self.core.raw_is_active();
        let result = match self.payload.take() {
            Some(RawPayload::Active { session, .. }) if active => {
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
            Some(RawPayload::Stopping { stop, .. }) => apply_raw_stop(&stop.finish(), stats, bus),
            other => {
                self.payload = other;
                return None;
            }
        };
        let detached = self.core.raw_mut().detach().is_some();
        if detached || matches!(self.core.raw().state(), RawSlotState::Stopping { .. }) {
            self.core.raw_mut().begin_finalization();
        }
        self.core.raw_mut().complete_finalization();
        result
    }
}
