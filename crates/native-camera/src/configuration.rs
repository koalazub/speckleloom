use std::{
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};

use capture_protocol_core::wire;
use native_acquisition::{
    CameraConfigurationCallStatus, CameraConfigurationDecision, CameraConfigurationRuntime,
    CameraConfigurationSubmission, ConfigurationState, PendingSensorConfiguration, SensorCall,
    pending_state,
};

use crate::{
    NativeConfigurationCall, NativeConfigurationCallStatus, NativeConfigurationError,
    NativeConfigurationQueueSender, NativeConfigurationSubmission, NativeConfigurationTicket,
    NativeConfigurationValidationError, NativeSensorConfiguration,
};

fn initial_state_from_configuration(
    sensor: &NativeSensorConfiguration,
    generation: u64,
    request_id: u64,
) -> Result<ConfigurationState, NativeConfigurationValidationError> {
    sensor.validate()?;
    let application = sensor.to_application_configuration();
    let mut state =
        native_acquisition::initial_state_from_sensor(&application, generation.max(1), 50, 120)
            .map_err(NativeConfigurationValidationError::InitialState)?;
    state.request_id = request_id.max(1);
    Ok(state)
}

fn accepted_application(
    state: &ConfigurationState,
) -> &native_acquisition::DeviceSensorConfiguration {
    if state.apply_status == wire::ApplyStatus::DriverCallReturned {
        &state.requested
    } else {
        state.current.as_ref().unwrap_or(&state.requested)
    }
}

pub(crate) struct ConfigurationSession {
    sender: NativeConfigurationQueueSender,
    submissions: Receiver<NativeConfigurationTicket>,
    timeout: Duration,
    runtime: CameraConfigurationRuntime,
    generation: Option<u64>,
    last_request_id: u64,
    deadline: Option<Instant>,
}

impl ConfigurationSession {
    pub(crate) fn new(
        sender: NativeConfigurationQueueSender,
        submissions: Receiver<NativeConfigurationTicket>,
        timeout: Duration,
        initial_configuration: Option<NativeSensorConfiguration>,
    ) -> Result<Self, NativeConfigurationValidationError> {
        let mut runtime = CameraConfigurationRuntime::new();
        if let Some(configuration) = initial_configuration {
            runtime.replace(initial_state_from_configuration(&configuration, 1, 1)?);
        }
        Ok(Self {
            sender,
            submissions,
            timeout,
            runtime,
            generation: None,
            last_request_id: 1,
            deadline: None,
        })
    }

    pub(crate) fn initial_configuration(
        &self,
    ) -> Result<Option<NativeSensorConfiguration>, NativeConfigurationValidationError> {
        let source = match self.runtime.pending_sensor.pending() {
            Some(pending) => &pending.previous,
            None => match self.runtime.state() {
                Some(state) => state,
                None => return Ok(None),
            },
        };
        NativeSensorConfiguration::from_application_configuration(accepted_application(source))
            .map(Some)
    }

    pub(crate) fn recording_requires_reopen(&self) -> bool {
        self.runtime.recording_requires_reopen()
    }

    pub(crate) fn call(&self) -> NativeConfigurationCall {
        if let Some(pending) = self.runtime.pending_sensor.pending() {
            return match self.deadline {
                Some(deadline) => NativeConfigurationCall::Awaiting {
                    ticket: pending.ticket,
                    deadline,
                },
                None => NativeConfigurationCall::Failed {
                    ticket: pending.ticket,
                },
            };
        }
        let Some(state) = self.runtime.state() else {
            return NativeConfigurationCall::Idle;
        };
        let ticket = NativeConfigurationTicket {
            session_generation: state.session_generation,
            request_id: state.request_id,
        };
        if self.runtime.is_quarantined() {
            return NativeConfigurationCall::Failed { ticket };
        }
        match state.apply_status {
            wire::ApplyStatus::DriverCallReturned => NativeConfigurationCall::Returned { ticket },
            wire::ApplyStatus::Failed => NativeConfigurationCall::Failed { ticket },
            wire::ApplyStatus::NotRequested
            | wire::ApplyStatus::Pending
            | wire::ApplyStatus::Rejected
            | wire::ApplyStatus::Submitted
            | wire::ApplyStatus::AppliedUnverified
            | wire::ApplyStatus::VerifiedReadback => NativeConfigurationCall::Idle,
        }
    }

    pub(crate) fn call_deadline(&self) -> Option<Instant> {
        if self.runtime.pending_sensor.is_pending() {
            self.deadline
        } else {
            None
        }
    }

    pub(crate) fn is_quarantined(&self) -> bool {
        self.runtime.is_quarantined()
    }

    pub(crate) fn reopen_with_configuration(
        &mut self,
        initial_configuration: Option<NativeSensorConfiguration>,
    ) -> Result<(), NativeConfigurationError> {
        let mut runtime = CameraConfigurationRuntime::new();
        if let Some(configuration) = initial_configuration {
            let state = initial_state_from_configuration(
                &configuration,
                self.generation.unwrap_or(1),
                self.last_request_id,
            )
            .map_err(NativeConfigurationError::InvalidConfiguration)?;
            runtime.replace(state);
        }
        self.runtime = runtime;
        self.deadline = None;
        Ok(())
    }

    pub(crate) fn submit_at(
        &mut self,
        ticket: NativeConfigurationTicket,
        configuration: &NativeSensorConfiguration,
        live_update_supported: bool,
        acquisition_closed: bool,
        now: Instant,
    ) -> Result<(), NativeConfigurationError> {
        if !live_update_supported {
            return Err(NativeConfigurationError::UnsupportedModel);
        }
        if !ticket.is_valid() {
            return Err(NativeConfigurationError::ZeroTicketIdentifier);
        }
        if acquisition_closed {
            return Err(NativeConfigurationError::AcquisitionClosed);
        }
        if let Some(generation) = self.generation
            && generation != ticket.session_generation
        {
            return Err(NativeConfigurationError::StaleSessionGeneration);
        }
        if ticket.request_id <= self.last_request_id {
            return Err(NativeConfigurationError::StaleRequestId);
        }
        let state_failed = self
            .runtime
            .state()
            .is_some_and(|state| state.apply_status == wire::ApplyStatus::Failed);
        if self.runtime.pending_sensor.is_pending() || self.runtime.is_quarantined() || state_failed
        {
            return Err(NativeConfigurationError::CallOutstanding);
        }
        let previous_native = self
            .initial_configuration()
            .map_err(NativeConfigurationError::InitialConfigurationInvalid)?
            .ok_or(NativeConfigurationError::InitialConfigurationUnavailable)?;
        previous_native
            .validate_live_update_from(configuration)
            .map_err(NativeConfigurationError::InvalidConfiguration)?;
        let previous_state = self
            .runtime
            .state()
            .cloned()
            .ok_or(NativeConfigurationError::InitialConfigurationUnavailable)?;
        let mut previous_for_pending = previous_state;
        if self.generation.is_none() {
            previous_for_pending.session_generation = ticket.session_generation;
        }
        let mut request_state = previous_for_pending.clone();
        request_state.request_id = ticket.request_id;
        request_state.requested = configuration.to_application_configuration();
        let pending = pending_state(request_state, &previous_for_pending);
        self.sender.submit(ticket, configuration)?;
        self.runtime.current.replace(pending.clone());
        self.runtime.pending_sensor = SensorCall::Pending(PendingSensorConfiguration {
            ticket,
            requested: pending,
            previous: previous_for_pending,
        });
        self.generation = Some(ticket.session_generation);
        self.last_request_id = ticket.request_id;
        self.deadline = Some(now + self.timeout);
        Ok(())
    }

    pub(crate) fn expire(&mut self, now: Instant) -> Option<NativeConfigurationSubmission> {
        let deadline = self.deadline?;
        if now < deadline {
            return None;
        }
        let pending = self.runtime.pending_sensor.pending()?;
        let ticket = pending.ticket;
        self.deadline = None;
        let outcome = self
            .runtime
            .reconcile_submission(Ok(Some(CameraConfigurationSubmission {
                ticket,
                status: CameraConfigurationCallStatus::NotificationLost,
            })));
        match outcome {
            Ok(Some(_)) => {
                let _reconciled = self.runtime.take_reconciled_response();
                Some(NativeConfigurationSubmission {
                    ticket,
                    status: NativeConfigurationCallStatus::NotificationLost,
                })
            }
            _ => None,
        }
    }

    pub(crate) fn try_next_submission(
        &mut self,
    ) -> Result<Option<NativeConfigurationSubmission>, NativeConfigurationError> {
        match self.submissions.try_recv() {
            Ok(ticket) => {
                let outcome =
                    self.runtime
                        .reconcile_submission(Ok(Some(CameraConfigurationSubmission {
                            ticket,
                            status: CameraConfigurationCallStatus::DriverCallReturned,
                        })));
                match outcome {
                    Ok(Some(CameraConfigurationDecision::Rejected { .. })) => {
                        Err(self.stale_completion_error(ticket))
                    }
                    Ok(Some(_)) => {
                        self.deadline = None;
                        let _reconciled = self.runtime.take_reconciled_response();
                        Ok(Some(NativeConfigurationSubmission {
                            ticket,
                            status: NativeConfigurationCallStatus::DriverCallReturned,
                        }))
                    }
                    Ok(None) => Ok(None),
                    Err(_) => Err(NativeConfigurationError::SubmissionNotificationsClosed),
                }
            }
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => {
                if self.runtime.pending_sensor.is_pending() {
                    let _failed_state = self.runtime.fail_pending_submission(
                        "camera configuration submission notifications are closed",
                    );
                    self.deadline = None;
                }
                Err(NativeConfigurationError::SubmissionNotificationsClosed)
            }
        }
    }

    fn stale_completion_error(
        &self,
        ticket: NativeConfigurationTicket,
    ) -> NativeConfigurationError {
        if let Some(pending) = self.runtime.pending_sensor.pending() {
            if ticket.session_generation != pending.ticket.session_generation {
                return NativeConfigurationError::StaleSessionGeneration;
            }
            return NativeConfigurationError::StaleRequestId;
        }
        if self.runtime.is_quarantined()
            && self
                .runtime
                .state()
                .is_some_and(|state| state.session_generation != ticket.session_generation)
        {
            return NativeConfigurationError::StaleSessionGeneration;
        }
        NativeConfigurationError::StaleRequestId
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CONFIGURATION_COMPLETION_TIMEOUT, NativeConfigurationQueueReceiver,
        native_configuration_queue,
    };
    use capture_protocol_core::wire;
    use native_acquisition::{
        CameraConfigurationDecision, DeviceSensorConfiguration, initial_state_from_sensor,
    };
    use std::sync::mpsc::{self, TryRecvError};

    struct SessionFixture {
        session: ConfigurationSession,
        receiver: NativeConfigurationQueueReceiver,
        submissions: mpsc::Sender<NativeConfigurationTicket>,
    }

    fn fixture() -> SessionFixture {
        let (sender, receiver) = native_configuration_queue();
        let (submissions, submission_receiver) = mpsc::channel();
        let session = ConfigurationSession::new(
            sender,
            submission_receiver,
            CONFIGURATION_COMPLETION_TIMEOUT,
            Some(NativeSensorConfiguration::evk4_default()),
        )
        .unwrap();
        SessionFixture {
            session,
            receiver,
            submissions,
        }
    }

    fn bumped_configuration(
        session: &ConfigurationSession,
        increment: u8,
    ) -> NativeSensorConfiguration {
        let mut configuration = session
            .initial_configuration()
            .expect("initial configuration query")
            .expect("initial configuration present");
        configuration.biases.fo = configuration.biases.fo.saturating_add(increment);
        configuration
    }

    fn ticket(session_generation: u64, request_id: u64) -> NativeConfigurationTicket {
        NativeConfigurationTicket {
            session_generation,
            request_id,
        }
    }

    #[test]
    fn initial_configuration_absent_state_is_a_distinct_none_outcome() {
        let (sender, _receiver) = native_configuration_queue();
        let (_submissions, submission_receiver) = mpsc::channel();
        let session = ConfigurationSession::new(
            sender,
            submission_receiver,
            CONFIGURATION_COMPLETION_TIMEOUT,
            None,
        )
        .expect("configuration session without initial state");
        assert_eq!(session.initial_configuration(), Ok(None));
    }

    fn core_runtime_with_initial() -> CameraConfigurationRuntime {
        let mut runtime = CameraConfigurationRuntime::new();
        let state =
            initial_state_from_sensor(&DeviceSensorConfiguration::default(), 73, 50, 120).unwrap();
        runtime.replace(state);
        runtime
    }

    fn core_request_state(
        runtime: &CameraConfigurationRuntime,
        request_id: u64,
        configuration: &NativeSensorConfiguration,
    ) -> ConfigurationState {
        let previous = runtime.state().unwrap();
        let mut request = previous.clone();
        request.session_generation = 73;
        request.request_id = request_id;
        request.requested = configuration.to_application_configuration();
        request
    }

    #[test]
    fn initial_configuration_preserves_validation_error_and_submit_reports_invalid() {
        let SessionFixture {
            mut session,
            receiver,
            submissions: _submissions,
        } = fixture();
        let mut state = session
            .runtime
            .state()
            .cloned()
            .expect("initial configuration state");
        let mut invalid = state.requested.clone();
        invalid.biases.fo = -1;
        state.requested = invalid.clone();
        state.current = Some(invalid);
        session.runtime.current.replace(state);
        let expected = NativeConfigurationValidationError::BiasRegisterOutOfRange {
            field: capture_protocol_core::configuration::BiasField::Fo,
            value: -1,
        };
        assert_eq!(session.initial_configuration(), Err(expected.clone()));
        assert_eq!(
            session.submit_at(
                ticket(73, 2),
                &NativeSensorConfiguration::evk4_default(),
                true,
                false,
                Instant::now(),
            ),
            Err(NativeConfigurationError::InitialConfigurationInvalid(
                expected
            ))
        );
        assert!(matches!(
            receiver.receiver.try_recv(),
            Err(TryRecvError::Empty)
        ));
    }

    #[test]
    fn adapter_projections_follow_core_configuration_runtime() {
        let SessionFixture {
            mut session,
            receiver,
            submissions,
        } = fixture();
        let start = Instant::now();
        let initial = session
            .initial_configuration()
            .expect("initial configuration query")
            .expect("initial configuration present");
        let requested = bumped_configuration(&session, 1);
        let pending_ticket = ticket(73, 2);
        assert_eq!(
            session.submit_at(pending_ticket, &requested, true, false, start),
            Ok(())
        );
        let queued = receiver.receiver.try_recv().unwrap();
        assert_eq!(queued.ticket, pending_ticket);
        assert_eq!(queued.configuration, requested);
        assert_eq!(
            session
                .initial_configuration()
                .expect("initial configuration query"),
            Some(initial.clone())
        );
        assert_eq!(
            session.call_deadline(),
            Some(start + CONFIGURATION_COMPLETION_TIMEOUT)
        );
        assert_eq!(
            session.call(),
            NativeConfigurationCall::Awaiting {
                ticket: pending_ticket,
                deadline: start + CONFIGURATION_COMPLETION_TIMEOUT,
            }
        );
        assert!(session.recording_requires_reopen());
        assert!(!session.is_quarantined());

        let mut core = core_runtime_with_initial();
        let core_request = core_request_state(&core, 2, &requested);
        assert_eq!(
            core.apply_request_with_display_generation(
                core_request,
                false,
                false,
                wire::RecordingPhase::Idle,
                false,
                2,
            ),
            CameraConfigurationDecision::BeginSensorApply
        );
        assert_eq!(
            core.recording_requires_reopen(),
            session.recording_requires_reopen()
        );

        submissions.send(pending_ticket).unwrap();
        assert_eq!(
            session.try_next_submission().unwrap(),
            Some(NativeConfigurationSubmission {
                ticket: pending_ticket,
                status: NativeConfigurationCallStatus::DriverCallReturned,
            })
        );
        assert_eq!(
            session.call(),
            NativeConfigurationCall::Returned {
                ticket: pending_ticket
            }
        );
        assert_eq!(
            session
                .initial_configuration()
                .expect("initial configuration query"),
            Some(requested.clone())
        );
        assert!(session.recording_requires_reopen());
        assert_eq!(session.call_deadline(), None);
        let core_result = core
            .reconcile_submission(Ok(Some(CameraConfigurationSubmission {
                ticket: pending_ticket,
                status: CameraConfigurationCallStatus::DriverCallReturned,
            })))
            .unwrap();
        assert!(matches!(
            core_result,
            Some(CameraConfigurationDecision::Unchanged)
        ));
        assert_eq!(
            core.recording_requires_reopen(),
            session.recording_requires_reopen()
        );
        assert_eq!(core.is_quarantined(), session.is_quarantined());
        assert_eq!(
            core.state().map(|state| state.apply_status),
            session.runtime.state().map(|state| state.apply_status)
        );
    }

    #[test]
    fn timeout_quarantines_connection_until_explicit_reopen_reset() {
        let SessionFixture {
            mut session,
            receiver,
            submissions,
        } = fixture();
        let start = Instant::now();
        let pending = ticket(73, 2);
        let initial = session
            .initial_configuration()
            .expect("initial configuration query")
            .expect("initial configuration present");
        let requested = bumped_configuration(&session, 1);
        session
            .submit_at(pending, &requested, true, false, start)
            .unwrap();
        let _queued = receiver.receiver.try_recv().unwrap();
        let deadline = start + CONFIGURATION_COMPLETION_TIMEOUT;
        assert!(
            session
                .expire(deadline - Duration::from_millis(1))
                .is_none()
        );
        let expired = session.expire(deadline).expect("timeout submission");
        assert_eq!(
            expired,
            NativeConfigurationSubmission {
                ticket: pending,
                status: NativeConfigurationCallStatus::NotificationLost,
            }
        );
        assert_eq!(
            session.call(),
            NativeConfigurationCall::Failed { ticket: pending }
        );
        assert!(session.is_quarantined());
        assert_eq!(session.call_deadline(), None);
        assert_eq!(
            session
                .initial_configuration()
                .expect("initial configuration query"),
            Some(initial.clone())
        );
        assert!(session.recording_requires_reopen());

        let mut core = core_runtime_with_initial();
        core.begin_sensor_call(ticket(73, 2));
        let core_timeout = core
            .reconcile_submission(Ok(Some(CameraConfigurationSubmission {
                ticket: pending,
                status: CameraConfigurationCallStatus::NotificationLost,
            })))
            .unwrap();
        assert!(matches!(
            core_timeout,
            Some(CameraConfigurationDecision::Unchanged)
        ));
        assert_eq!(core.is_quarantined(), session.is_quarantined());
        assert_eq!(
            core.recording_requires_reopen(),
            session.recording_requires_reopen()
        );

        submissions.send(pending).unwrap();
        assert_eq!(
            session.try_next_submission(),
            Err(NativeConfigurationError::StaleRequestId)
        );
        assert_eq!(
            session
                .initial_configuration()
                .expect("initial configuration query"),
            Some(initial.clone())
        );
        assert!(session.recording_requires_reopen());
        assert!(session.is_quarantined());

        let retry = ticket(73, 3);
        let retry_configuration = bumped_configuration(&session, 2);
        assert_eq!(
            session.submit_at(retry, &retry_configuration, true, false, deadline),
            Err(NativeConfigurationError::CallOutstanding)
        );
        assert!(matches!(
            receiver.receiver.try_recv(),
            Err(TryRecvError::Empty)
        ));

        session
            .reopen_with_configuration(Some(initial.clone()))
            .unwrap();
        assert_eq!(session.call(), NativeConfigurationCall::Idle);
        assert!(!session.is_quarantined());
        assert!(!session.recording_requires_reopen());
        assert_eq!(
            session
                .initial_configuration()
                .expect("initial configuration query"),
            Some(initial.clone())
        );

        session
            .submit_at(retry, &retry_configuration, true, false, deadline)
            .unwrap();
        let queued = receiver.receiver.try_recv().unwrap();
        assert_eq!(queued.ticket, retry);
        assert_eq!(queued.configuration, retry_configuration);
        assert_eq!(
            session
                .initial_configuration()
                .expect("initial configuration query"),
            Some(initial.clone())
        );

        submissions.send(pending).unwrap();
        assert_eq!(
            session.try_next_submission(),
            Err(NativeConfigurationError::StaleRequestId)
        );
        assert_eq!(
            session
                .initial_configuration()
                .expect("initial configuration query"),
            Some(initial)
        );
        assert!(session.recording_requires_reopen());

        submissions.send(retry).unwrap();
        let completed = session.try_next_submission().unwrap().unwrap();
        assert_eq!(
            completed.status,
            NativeConfigurationCallStatus::DriverCallReturned
        );
        assert_eq!(
            session
                .initial_configuration()
                .expect("initial configuration query"),
            Some(retry_configuration)
        );
        assert!(session.recording_requires_reopen());
    }

    #[test]
    fn stale_or_mismatched_completions_leave_pending_operation_and_accepted_configuration_unchanged()
     {
        let SessionFixture {
            mut session,
            receiver,
            submissions,
        } = fixture();
        let start = Instant::now();
        let pending = ticket(73, 2);
        let initial = session
            .initial_configuration()
            .expect("initial configuration query")
            .expect("initial configuration present");
        let requested = bumped_configuration(&session, 1);
        session
            .submit_at(pending, &requested, true, false, start)
            .unwrap();
        let _queued = receiver.receiver.try_recv().unwrap();
        let deadline = start + CONFIGURATION_COMPLETION_TIMEOUT;

        submissions.send(ticket(72, 2)).unwrap();
        assert_eq!(
            session.try_next_submission(),
            Err(NativeConfigurationError::StaleSessionGeneration)
        );
        assert_eq!(
            session.call(),
            NativeConfigurationCall::Awaiting {
                ticket: pending,
                deadline,
            }
        );
        assert_eq!(
            session
                .initial_configuration()
                .expect("initial configuration query"),
            Some(initial.clone())
        );
        assert!(session.recording_requires_reopen());

        submissions.send(ticket(73, 3)).unwrap();
        assert_eq!(
            session.try_next_submission(),
            Err(NativeConfigurationError::StaleRequestId)
        );
        assert_eq!(
            session.call(),
            NativeConfigurationCall::Awaiting {
                ticket: pending,
                deadline,
            }
        );
        assert_eq!(
            session
                .initial_configuration()
                .expect("initial configuration query"),
            Some(initial.clone())
        );

        submissions.send(pending).unwrap();
        let completed = session.try_next_submission().unwrap().unwrap();
        assert_eq!(
            completed,
            NativeConfigurationSubmission {
                ticket: pending,
                status: NativeConfigurationCallStatus::DriverCallReturned,
            }
        );
        assert_eq!(
            session.call(),
            NativeConfigurationCall::Returned { ticket: pending }
        );
        assert_eq!(
            session
                .initial_configuration()
                .expect("initial configuration query"),
            Some(requested)
        );
        assert!(session.recording_requires_reopen());

        submissions.send(pending).unwrap();
        assert_eq!(
            session.try_next_submission(),
            Err(NativeConfigurationError::StaleRequestId)
        );
        assert_eq!(
            session.call(),
            NativeConfigurationCall::Returned { ticket: pending }
        );
        assert!(session.recording_requires_reopen());
    }

    #[test]
    fn completion_channel_loss_fails_pending_call_without_commit() {
        let SessionFixture {
            mut session,
            receiver,
            submissions,
        } = fixture();
        let start = Instant::now();
        let pending = ticket(73, 2);
        let initial = session
            .initial_configuration()
            .expect("initial configuration query")
            .expect("initial configuration present");
        let requested = bumped_configuration(&session, 1);
        session
            .submit_at(pending, &requested, true, false, start)
            .unwrap();
        let _queued = receiver.receiver.try_recv().unwrap();
        drop(submissions);
        assert_eq!(
            session.try_next_submission(),
            Err(NativeConfigurationError::SubmissionNotificationsClosed)
        );
        assert_eq!(
            session.call(),
            NativeConfigurationCall::Failed { ticket: pending }
        );
        assert_eq!(
            session
                .initial_configuration()
                .expect("initial configuration query"),
            Some(initial)
        );
        assert!(session.recording_requires_reopen());
        assert!(!session.is_quarantined());
        assert_eq!(session.call_deadline(), None);
        assert_eq!(
            session.submit_at(
                ticket(73, 3),
                &requested,
                true,
                false,
                start + Duration::from_millis(1)
            ),
            Err(NativeConfigurationError::CallOutstanding)
        );
        assert!(matches!(
            receiver.receiver.try_recv(),
            Err(TryRecvError::Empty)
        ));
    }

    #[test]
    fn reopen_preserves_ticket_fence_and_rejects_reused_request_ids() {
        let SessionFixture {
            mut session,
            receiver,
            submissions,
        } = fixture();
        let start = Instant::now();
        let initial = session
            .initial_configuration()
            .expect("initial configuration query")
            .expect("initial configuration present");
        let requested = bumped_configuration(&session, 1);
        let pending = ticket(73, 2);
        session
            .submit_at(pending, &requested, true, false, start)
            .unwrap();
        let _queued = receiver.receiver.try_recv().unwrap();
        submissions.send(pending).unwrap();
        session.try_next_submission().unwrap().unwrap();
        session
            .reopen_with_configuration(Some(initial.clone()))
            .unwrap();
        assert_eq!(
            session.submit_at(pending, &requested, true, false, start),
            Err(NativeConfigurationError::StaleRequestId)
        );
        session
            .submit_at(ticket(73, 3), &requested, true, false, start)
            .unwrap();
        let queued = receiver.receiver.try_recv().unwrap();
        assert_eq!(queued.ticket, ticket(73, 3));
    }
}
