use super::*;
use std::sync::MutexGuard;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayRequestKind {
    Analysis,
    Export,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReplayRequestPhase {
    #[default]
    Idle,
    Awaiting {
        generation: u64,
        request_id: u64,
        kind: ReplayRequestKind,
    },
}

#[derive(Default)]
pub struct ReplayRequestState {
    generation: u64,
    last_request_id: u64,
    pending: ReplayRequestPhase,
}

#[derive(Default)]
pub struct ReplaySubsystem {
    events: Mutex<VecDeque<ReplayAnalysisEvent>>,
    request: Mutex<ReplayRequestState>,
}

impl ReplaySubsystem {
    fn lock_events(&self) -> MutexGuard<'_, VecDeque<ReplayAnalysisEvent>> {
        match self.events.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                eprintln!("replay analysis event queue lock was poisoned: {poisoned}");
                poisoned.into_inner()
            }
        }
    }

    fn lock_request(&self) -> MutexGuard<'_, ReplayRequestState> {
        match self.request.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                eprintln!("replay analysis request state lock was poisoned: {poisoned}");
                poisoned.into_inner()
            }
        }
    }

    pub fn reset(&self) {
        self.lock_events().clear();
        *self.lock_request() = ReplayRequestState::default();
    }

    pub fn queue_event(&self, event: ReplayAnalysisEvent) {
        let mut queue = self.lock_events();
        match &event {
            ReplayAnalysisEvent::Progress(progress) => {
                if let Some(index) = queue.iter().position(|existing| {
                    matches!(existing, ReplayAnalysisEvent::Progress(previous)
                        if previous.generation == progress.generation
                            && previous.request_id == progress.request_id)
                }) {
                    queue.remove(index);
                }
            }
            ReplayAnalysisEvent::Result(result) => {
                if let Some(index) = queue.iter().position(|existing| {
                    matches!(existing, ReplayAnalysisEvent::Result(previous)
                        if previous.generation == result.generation
                            && previous.request_id == result.request_id)
                }) {
                    queue.remove(index);
                }
            }
        }
        if queue.len() >= 64 {
            if let Some(index) = queue
                .iter()
                .position(|existing| matches!(existing, ReplayAnalysisEvent::Progress(_)))
            {
                queue.remove(index);
            } else {
                queue.pop_front();
            }
        }
        queue.push_back(event);
    }

    pub fn take_events(&self) -> Vec<ReplayAnalysisEvent> {
        let events = {
            let mut queue = self.lock_events();
            queue.drain(..).collect::<Vec<_>>()
        };
        {
            let mut state = self.lock_request();
            for event in &events {
                if let ReplayAnalysisEvent::Result(result) = event
                    && let ReplayRequestPhase::Awaiting {
                        generation,
                        request_id,
                        ..
                    } = state.pending
                    && generation == result.generation.0
                    && request_id == result.request_id.0
                {
                    state.pending = ReplayRequestPhase::Idle;
                }
            }
        }
        events
    }
}

impl Supervisor {
    pub fn submit_replay_analysis_request(
        &self,
        request: ReplayAnalysisRequest,
    ) -> Result<(), String> {
        let snapshot = self.snapshot();
        if snapshot.source != Some(capture_protocol::Source::Replay)
            || snapshot.phase != Phase::Running
        {
            return Err("replay analysis requires an active replay source".into());
        }
        let ready = snapshot
            .replay_analysis_ready
            .as_ref()
            .ok_or_else(|| "replay analysis has no validated backend snapshot".to_owned())?;
        let is_relocation = matches!(&request.operation, ReplayOperation::RelocateSource { .. });
        if ready.generation != request.generation
            || (!is_relocation && ready.snapshot.timeline.source_path != request.input_path)
        {
            return Err("replay analysis request source or generation is stale".into());
        }
        let kind = match &request.operation {
            ReplayOperation::ExportClip { .. } => ReplayRequestKind::Export,
            _ => ReplayRequestKind::Analysis,
        };
        let bytes = crate::replay_analysis_wire::encode_request(&request)?;
        let mut request_state = match self.replay.request.lock() {
            Ok(guard) => guard,
            Err(error) => {
                return Err(format!("replay request state is unavailable: {error}"));
            }
        };
        if request_state.generation != request.generation.0 {
            *request_state = ReplayRequestState {
                generation: request.generation.0,
                ..ReplayRequestState::default()
            };
        }
        if request_state.pending != ReplayRequestPhase::Idle {
            return Err("a replay-analysis request is already awaiting acknowledgement".into());
        }
        if request.request_id.0 == 0 || request.request_id.0 <= request_state.last_request_id {
            return Err("replay-analysis request ID is stale or non-monotonic".into());
        }
        let sender = match self.control.lock() {
            Ok(guard) => guard
                .clone()
                .ok_or_else(|| "capture is not active".to_owned())?,
            Err(error) => {
                return Err(format!("capture control is unavailable: {error}"));
            }
        };
        sender
            .try_send(Control::ReplayAnalysis(
                bytes,
                request.generation.0,
                request.request_id.0,
            ))
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => "replay-analysis control queue is full".to_owned(),
                mpsc::TrySendError::Disconnected(_) => "capture control is disconnected".to_owned(),
            })?;
        request_state.last_request_id = request.request_id.0;
        request_state.pending = ReplayRequestPhase::Awaiting {
            generation: request.generation.0,
            request_id: request.request_id.0,
            kind,
        };
        self.signal_worker(WakeReason::Control);
        Ok(())
    }

    pub fn cancel_replay_export(&self, request: ReplayExportCancelRequest) -> Result<(), String> {
        let snapshot = self.snapshot();
        if snapshot.source != Some(capture_protocol::Source::Replay)
            || snapshot.phase != Phase::Running
        {
            return Err("clip export cancellation requires an active replay source".into());
        }
        let request_state = match self.replay.request.lock() {
            Ok(guard) => guard,
            Err(error) => {
                return Err(format!("replay request state is unavailable: {error}"));
            }
        };
        let awaiting_export = ReplayRequestPhase::Awaiting {
            generation: request.generation.0,
            request_id: request.export_request_id.0,
            kind: ReplayRequestKind::Export,
        };
        if request_state.pending != awaiting_export {
            return Err("clip export cancellation request is stale".into());
        }
        let bytes = crate::replay_analysis_wire::encode_cancel(&request)?;
        let sender = match self.control.lock() {
            Ok(guard) => guard
                .clone()
                .ok_or_else(|| "capture is not active".to_owned())?,
            Err(error) => {
                return Err(format!("capture control is unavailable: {error}"));
            }
        };
        sender
            .try_send(Control::ReplayExportCancel(
                bytes,
                request.generation.0,
                request.export_request_id.0,
            ))
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => {
                    "replay export cancellation queue is full".to_owned()
                }
                mpsc::TrySendError::Disconnected(_) => "capture control is disconnected".to_owned(),
            })?;
        self.signal_worker(WakeReason::Control);
        Ok(())
    }

    pub fn take_replay_analysis_events(&self) -> Vec<ReplayAnalysisEvent> {
        self.replay.take_events()
    }
}
