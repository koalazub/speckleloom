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
struct ReplaySubsystemState {
    events: VecDeque<ReplayAnalysisEvent>,
    request: ReplayRequestState,
}

#[derive(Default)]
pub struct ReplaySubsystem {
    state: Mutex<ReplaySubsystemState>,
}

impl ReplaySubsystem {
    fn lock_state(&self) -> MutexGuard<'_, ReplaySubsystemState> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                eprintln!("replay analysis state lock was poisoned: {poisoned}");
                poisoned.into_inner()
            }
        }
    }

    pub fn reset(&self) {
        let mut state = self.lock_state();
        state.events.clear();
        state.request = ReplayRequestState::default();
    }

    fn push_event(state: &mut ReplaySubsystemState, event: ReplayAnalysisEvent) {
        match &event {
            ReplayAnalysisEvent::Progress(progress) => {
                if let Some(index) = state.events.iter().position(|existing| {
                    matches!(existing, ReplayAnalysisEvent::Progress(previous)
                        if previous.generation == progress.generation
                            && previous.request_id == progress.request_id)
                }) {
                    state.events.remove(index);
                }
            }
            ReplayAnalysisEvent::Result(result) => {
                if let Some(index) = state.events.iter().position(|existing| {
                    matches!(existing, ReplayAnalysisEvent::Result(previous)
                        if previous.generation == result.generation
                            && previous.request_id == result.request_id)
                }) {
                    state.events.remove(index);
                }
            }
        }
        if state.events.len() >= 64 {
            if let Some(index) = state
                .events
                .iter()
                .position(|existing| matches!(existing, ReplayAnalysisEvent::Progress(_)))
            {
                state.events.remove(index);
            } else {
                state.events.pop_front();
            }
        }
        state.events.push_back(event);
    }

    pub fn queue_event(&self, event: ReplayAnalysisEvent) {
        let mut state = self.lock_state();
        Self::push_event(&mut state, event);
    }

    pub fn fail_pending_request(&self, reason: &str) -> bool {
        let mut state = self.lock_state();
        let ReplayRequestPhase::Awaiting {
            generation,
            request_id,
            ..
        } = state.request.pending
        else {
            return false;
        };
        state.request.pending = ReplayRequestPhase::Idle;
        let result_queued = state.events.iter().any(|event| {
            matches!(
                event,
                ReplayAnalysisEvent::Result(result)
                    if result.generation.0 == generation
                        && result.request_id.0 == request_id
            )
        });
        if result_queued {
            return false;
        }
        let result = ReplayAnalysisResult {
            generation: crate::replay_analysis::ReplaySessionGeneration(generation),
            request_id: crate::replay_analysis::ReplayRequestId(request_id),
            outcome: crate::replay_analysis::ReplayAnalysisOutcome::Rejected(reason.to_owned()),
        };
        Self::push_event(&mut state, ReplayAnalysisEvent::Result(Box::new(result)));
        true
    }

    pub fn take_events(&self) -> Vec<ReplayAnalysisEvent> {
        let mut state = self.lock_state();
        let events = state.events.drain(..).collect::<Vec<_>>();
        for event in &events {
            if let ReplayAnalysisEvent::Result(result) = event
                && let ReplayRequestPhase::Awaiting {
                    generation,
                    request_id,
                    ..
                } = state.request.pending
                && generation == result.generation.0
                && request_id == result.request_id.0
            {
                state.request.pending = ReplayRequestPhase::Idle;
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
        let mut state = match self.replay.state.lock() {
            Ok(guard) => guard,
            Err(error) => {
                return Err(format!("replay request state is unavailable: {error}"));
            }
        };
        if state.request.generation != request.generation.0 {
            state.request = ReplayRequestState {
                generation: request.generation.0,
                ..ReplayRequestState::default()
            };
        }
        if state.request.pending != ReplayRequestPhase::Idle {
            return Err("a replay-analysis request is already awaiting acknowledgement".into());
        }
        if request.request_id.0 == 0 || request.request_id.0 <= state.request.last_request_id {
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
        state.request.last_request_id = request.request_id.0;
        state.request.pending = ReplayRequestPhase::Awaiting {
            generation: request.generation.0,
            request_id: request.request_id.0,
            kind,
        };
        drop(state);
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
        let state = match self.replay.state.lock() {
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
        if state.request.pending != awaiting_export {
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
        drop(state);
        self.signal_worker(WakeReason::Control);
        Ok(())
    }

    pub fn take_replay_analysis_events(&self) -> Vec<ReplayAnalysisEvent> {
        self.replay.take_events()
    }
}
