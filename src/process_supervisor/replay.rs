use super::*;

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
    pub fn reset(&self) {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        *self
            .request
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = ReplayRequestState::default();
    }

    pub fn queue_event(&self, event: ReplayAnalysisEvent) {
        let mut queue = self
            .events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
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
            let mut queue = self
                .events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            queue.drain(..).collect::<Vec<_>>()
        };
        {
            let mut state = self
                .request
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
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
        let mut request_state = self
            .replay
            .request
            .lock()
            .map_err(|_| "replay request state is busy".to_owned())?;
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
        let sender = self
            .control
            .lock()
            .map_err(|_| "capture control is busy".to_owned())?
            .clone()
            .ok_or_else(|| "capture is not active".to_owned())?;
        sender
            .try_send(Control::ReplayAnalysis(
                bytes,
                request.generation.0,
                request.request_id.0,
            ))
            .map_err(|_| "replay-analysis control queue is full".to_owned())?;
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
        let request_state = self
            .replay
            .request
            .lock()
            .map_err(|_| "replay request state is busy".to_owned())?;
        let awaiting_export = ReplayRequestPhase::Awaiting {
            generation: request.generation.0,
            request_id: request.export_request_id.0,
            kind: ReplayRequestKind::Export,
        };
        if request_state.pending != awaiting_export {
            return Err("clip export cancellation request is stale".into());
        }
        let bytes = crate::replay_analysis_wire::encode_cancel(&request)?;
        let sender = self
            .control
            .lock()
            .map_err(|_| "capture control is busy".to_owned())?
            .clone()
            .ok_or_else(|| "capture is not active".to_owned())?;
        sender
            .try_send(Control::ReplayExportCancel(
                bytes,
                request.generation.0,
                request.export_request_id.0,
            ))
            .map_err(|_| "replay export cancellation queue is full".to_owned())?;
        self.signal_worker(WakeReason::Control);
        Ok(())
    }

    pub fn take_replay_analysis_events(&self) -> Vec<ReplayAnalysisEvent> {
        self.replay.take_events()
    }
}
