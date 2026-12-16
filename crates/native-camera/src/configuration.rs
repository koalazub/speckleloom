use std::{
    num::NonZeroU64,
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};

use crate::{
    NativeConfigurationCall, NativeConfigurationCallStatus, NativeConfigurationError,
    NativeConfigurationQueueSender, NativeConfigurationSubmission, NativeConfigurationTicket,
    NativeConfigurationValidationError, NativeSensorConfiguration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ValidatedConfigurationTicket {
    session_generation: NonZeroU64,
    request_id: NonZeroU64,
}

impl ValidatedConfigurationTicket {
    pub(crate) fn try_from_ticket(
        ticket: NativeConfigurationTicket,
    ) -> Result<Self, NativeConfigurationError> {
        let session_generation = NonZeroU64::new(ticket.session_generation)
            .ok_or(NativeConfigurationError::ZeroTicketIdentifier)?;
        let request_id = NonZeroU64::new(ticket.request_id)
            .ok_or(NativeConfigurationError::ZeroTicketIdentifier)?;
        Ok(Self {
            session_generation,
            request_id,
        })
    }

    pub(crate) fn session_generation(self) -> u64 {
        self.session_generation.get()
    }

    pub(crate) fn request_id(self) -> u64 {
        self.request_id.get()
    }

    pub(crate) fn ticket(self) -> NativeConfigurationTicket {
        NativeConfigurationTicket {
            session_generation: self.session_generation(),
            request_id: self.request_id(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ValidatedSensorConfiguration(NativeSensorConfiguration);

impl ValidatedSensorConfiguration {
    pub(crate) fn try_new(
        configuration: NativeSensorConfiguration,
    ) -> Result<Self, NativeConfigurationValidationError> {
        configuration.validate()?;
        Ok(Self(configuration))
    }

    pub(crate) fn inner(&self) -> &NativeSensorConfiguration {
        &self.0
    }

    pub(crate) fn into_inner(self) -> NativeSensorConfiguration {
        self.0
    }

    pub(crate) fn validate_live_update(
        &self,
        configuration: &NativeSensorConfiguration,
    ) -> Result<Self, NativeConfigurationValidationError> {
        if configuration.enable_external_trigger != self.0.enable_external_trigger
            || configuration.clock != self.0.clock
            || configuration.rate_limiter != self.0.rate_limiter
        {
            return Err(NativeConfigurationValidationError::RequiresReopen);
        }
        if configuration.biases.pr != self.0.biases.pr {
            return Err(NativeConfigurationValidationError::BiasPrNotWritable);
        }
        Self::try_new(configuration.clone())
    }
}

impl PartialEq<NativeSensorConfiguration> for ValidatedSensorConfiguration {
    fn eq(&self, other: &NativeSensorConfiguration) -> bool {
        &self.0 == other
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AcceptedConfiguration {
    sensor: ValidatedSensorConfiguration,
    recording_requires_reopen: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ConfigurationPhase {
    Idle,
    Pending {
        ticket: ValidatedConfigurationTicket,
        requested: Box<ValidatedSensorConfiguration>,
        deadline: Instant,
    },
    Applied {
        ticket: ValidatedConfigurationTicket,
    },
    Failed {
        ticket: ValidatedConfigurationTicket,
    },
    Quarantined {
        ticket: ValidatedConfigurationTicket,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PreparedConfigurationSubmission {
    ticket: ValidatedConfigurationTicket,
    requested: ValidatedSensorConfiguration,
    deadline: Instant,
}

enum ConfigurationEvent {
    SubmissionQueued {
        submission: PreparedConfigurationSubmission,
    },
    CompletionReceived {
        ticket: NativeConfigurationTicket,
    },
    CompletionNotificationsClosed,
    DeadlineElapsed {
        now: Instant,
    },
    Reopened {
        accepted: Option<AcceptedConfiguration>,
    },
    #[cfg(test)]
    RestoreCall(NativeConfigurationCall),
}

enum ConfigurationTransition {
    Queued,
    Completed(NativeConfigurationSubmission),
    Expired(NativeConfigurationSubmission),
    Unchanged,
    Reopened,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ConfigurationLifecycle {
    accepted: Option<AcceptedConfiguration>,
    phase: ConfigurationPhase,
    generation: Option<u64>,
    last_request_id: u64,
    fence_generation: u64,
}

impl ConfigurationLifecycle {
    fn new(accepted: Option<AcceptedConfiguration>) -> Self {
        Self {
            accepted,
            phase: ConfigurationPhase::Idle,
            generation: None,
            last_request_id: 1,
            fence_generation: 0,
        }
    }

    fn initial_configuration(&self) -> Option<&ValidatedSensorConfiguration> {
        self.accepted.as_ref().map(|accepted| &accepted.sensor)
    }

    fn recording_requires_reopen(&self) -> bool {
        self.accepted
            .as_ref()
            .is_some_and(|accepted| accepted.recording_requires_reopen)
    }

    fn call(&self) -> NativeConfigurationCall {
        match &self.phase {
            ConfigurationPhase::Idle => NativeConfigurationCall::Idle,
            ConfigurationPhase::Pending {
                ticket, deadline, ..
            } => NativeConfigurationCall::Awaiting {
                ticket: (*ticket).ticket(),
                deadline: *deadline,
            },
            ConfigurationPhase::Applied { ticket } => NativeConfigurationCall::Returned {
                ticket: (*ticket).ticket(),
            },
            ConfigurationPhase::Failed { ticket } | ConfigurationPhase::Quarantined { ticket } => {
                NativeConfigurationCall::Failed {
                    ticket: (*ticket).ticket(),
                }
            }
        }
    }

    fn call_deadline(&self) -> Option<Instant> {
        match &self.phase {
            ConfigurationPhase::Pending { deadline, .. } => Some(*deadline),
            _ => None,
        }
    }

    fn prepare_submission(
        &self,
        ticket: NativeConfigurationTicket,
        configuration: &NativeSensorConfiguration,
        live_update_supported: bool,
        acquisition_closed: bool,
        now: Instant,
        timeout: Duration,
    ) -> Result<PreparedConfigurationSubmission, NativeConfigurationError> {
        if !live_update_supported {
            return Err(NativeConfigurationError::UnsupportedModel);
        }
        let ticket = ValidatedConfigurationTicket::try_from_ticket(ticket)?;
        if acquisition_closed {
            return Err(NativeConfigurationError::AcquisitionClosed);
        }
        if let Some(generation) = self.generation
            && generation != ticket.session_generation()
        {
            return Err(NativeConfigurationError::StaleSessionGeneration);
        }
        if ticket.request_id() <= self.last_request_id {
            return Err(NativeConfigurationError::StaleRequestId);
        }
        if !matches!(
            self.phase,
            ConfigurationPhase::Idle | ConfigurationPhase::Applied { .. }
        ) {
            return Err(NativeConfigurationError::CallOutstanding);
        }
        let previous = self
            .accepted
            .as_ref()
            .ok_or(NativeConfigurationError::InitialConfigurationUnavailable)?;
        let validated = previous.sensor.validate_live_update(configuration)?;
        Ok(PreparedConfigurationSubmission {
            ticket,
            requested: validated,
            deadline: now + timeout,
        })
    }

    fn transition(
        &mut self,
        event: ConfigurationEvent,
    ) -> Result<ConfigurationTransition, NativeConfigurationError> {
        match event {
            ConfigurationEvent::SubmissionQueued { submission } => {
                if !matches!(
                    self.phase,
                    ConfigurationPhase::Idle | ConfigurationPhase::Applied { .. }
                ) {
                    return Err(NativeConfigurationError::CallOutstanding);
                }
                self.generation = Some(submission.ticket.session_generation());
                self.last_request_id = submission.ticket.request_id();
                self.phase = ConfigurationPhase::Pending {
                    ticket: submission.ticket,
                    requested: Box::new(submission.requested),
                    deadline: submission.deadline,
                };
                Ok(ConfigurationTransition::Queued)
            }
            ConfigurationEvent::CompletionReceived { ticket } => match self.phase.clone() {
                ConfigurationPhase::Pending {
                    ticket: pending,
                    requested,
                    ..
                } => {
                    if ticket.session_generation != pending.session_generation() {
                        return Err(NativeConfigurationError::StaleSessionGeneration);
                    }
                    if ticket != pending.ticket() {
                        return Err(NativeConfigurationError::StaleRequestId);
                    }
                    self.accepted = Some(AcceptedConfiguration {
                        sensor: *requested,
                        recording_requires_reopen: true,
                    });
                    self.phase = ConfigurationPhase::Applied { ticket: pending };
                    Ok(ConfigurationTransition::Completed(
                        NativeConfigurationSubmission {
                            ticket: pending.ticket(),
                            status: NativeConfigurationCallStatus::DriverCallReturned,
                        },
                    ))
                }
                ConfigurationPhase::Quarantined { ticket: fenced } => {
                    if ticket.session_generation != fenced.session_generation() {
                        Err(NativeConfigurationError::StaleSessionGeneration)
                    } else {
                        Err(NativeConfigurationError::StaleRequestId)
                    }
                }
                ConfigurationPhase::Idle
                | ConfigurationPhase::Applied { .. }
                | ConfigurationPhase::Failed { .. } => {
                    Err(NativeConfigurationError::StaleRequestId)
                }
            },
            ConfigurationEvent::CompletionNotificationsClosed => match self.phase.clone() {
                ConfigurationPhase::Pending { ticket, .. } => {
                    self.fence_generation = self.fence_generation.saturating_add(1);
                    self.phase = ConfigurationPhase::Failed { ticket };
                    Err(NativeConfigurationError::SubmissionNotificationsClosed)
                }
                _ => Err(NativeConfigurationError::SubmissionNotificationsClosed),
            },
            ConfigurationEvent::DeadlineElapsed { now } => match self.phase.clone() {
                ConfigurationPhase::Pending {
                    ticket, deadline, ..
                } if now >= deadline => {
                    self.fence_generation = self.fence_generation.saturating_add(1);
                    self.phase = ConfigurationPhase::Quarantined { ticket };
                    Ok(ConfigurationTransition::Expired(
                        NativeConfigurationSubmission {
                            ticket: ticket.ticket(),
                            status: NativeConfigurationCallStatus::NotificationLost,
                        },
                    ))
                }
                _ => Ok(ConfigurationTransition::Unchanged),
            },
            ConfigurationEvent::Reopened { accepted } => {
                self.fence_generation = self.fence_generation.saturating_add(1);
                self.accepted = accepted;
                self.phase = ConfigurationPhase::Idle;
                Ok(ConfigurationTransition::Reopened)
            }
            #[cfg(test)]
            ConfigurationEvent::RestoreCall(call) => {
                match call {
                    NativeConfigurationCall::Idle => {
                        self.phase = ConfigurationPhase::Idle;
                    }
                    NativeConfigurationCall::Awaiting { ticket, deadline } => {
                        let ticket = ValidatedConfigurationTicket::try_from_ticket(ticket)?;
                        let requested = self
                            .accepted
                            .as_ref()
                            .map(|accepted| accepted.sensor.clone())
                            .ok_or(NativeConfigurationError::InitialConfigurationUnavailable)?;
                        self.generation = Some(ticket.session_generation());
                        self.last_request_id = self.last_request_id.max(ticket.request_id());
                        self.phase = ConfigurationPhase::Pending {
                            ticket,
                            requested: Box::new(requested),
                            deadline,
                        };
                    }
                    NativeConfigurationCall::Returned { ticket } => {
                        let ticket = ValidatedConfigurationTicket::try_from_ticket(ticket)?;
                        self.phase = ConfigurationPhase::Applied { ticket };
                    }
                    NativeConfigurationCall::Failed { ticket } => {
                        let ticket = ValidatedConfigurationTicket::try_from_ticket(ticket)?;
                        self.phase = ConfigurationPhase::Failed { ticket };
                    }
                }
                Ok(ConfigurationTransition::Unchanged)
            }
        }
    }
}

pub(crate) struct ConfigurationSession {
    sender: NativeConfigurationQueueSender,
    submissions: Receiver<NativeConfigurationTicket>,
    timeout: Duration,
    lifecycle: ConfigurationLifecycle,
}

impl ConfigurationSession {
    pub(crate) fn new(
        sender: NativeConfigurationQueueSender,
        submissions: Receiver<NativeConfigurationTicket>,
        timeout: Duration,
        initial_configuration: Option<NativeSensorConfiguration>,
    ) -> Result<Self, NativeConfigurationValidationError> {
        let accepted = initial_configuration
            .map(ValidatedSensorConfiguration::try_new)
            .transpose()?
            .map(|sensor| AcceptedConfiguration {
                sensor,
                recording_requires_reopen: false,
            });
        Ok(Self {
            sender,
            submissions,
            timeout,
            lifecycle: ConfigurationLifecycle::new(accepted),
        })
    }

    pub(crate) fn initial_configuration(&self) -> Option<NativeSensorConfiguration> {
        self.lifecycle
            .initial_configuration()
            .map(|configuration| configuration.inner().clone())
    }

    pub(crate) fn recording_requires_reopen(&self) -> bool {
        self.lifecycle.recording_requires_reopen()
    }

    pub(crate) fn call(&self) -> NativeConfigurationCall {
        self.lifecycle.call()
    }

    pub(crate) fn call_deadline(&self) -> Option<Instant> {
        self.lifecycle.call_deadline()
    }

    pub(crate) fn is_quarantined(&self) -> bool {
        matches!(self.lifecycle.phase, ConfigurationPhase::Quarantined { .. })
    }

    pub(crate) fn reopen_with_configuration(
        &mut self,
        initial_configuration: Option<NativeSensorConfiguration>,
    ) -> Result<(), NativeConfigurationError> {
        let accepted = initial_configuration
            .map(ValidatedSensorConfiguration::try_new)
            .transpose()?
            .map(|sensor| AcceptedConfiguration {
                sensor,
                recording_requires_reopen: false,
            });
        self.lifecycle
            .transition(ConfigurationEvent::Reopened { accepted })
            .map(|_| ())
    }

    pub(crate) fn submit_at(
        &mut self,
        ticket: NativeConfigurationTicket,
        configuration: &NativeSensorConfiguration,
        live_update_supported: bool,
        acquisition_closed: bool,
        now: Instant,
    ) -> Result<(), NativeConfigurationError> {
        let prepared = self.lifecycle.prepare_submission(
            ticket,
            configuration,
            live_update_supported,
            acquisition_closed,
            now,
            self.timeout,
        )?;
        self.sender
            .submit_validated(prepared.ticket, prepared.requested.clone())?;
        self.lifecycle
            .transition(ConfigurationEvent::SubmissionQueued {
                submission: prepared,
            })?;
        Ok(())
    }

    pub(crate) fn expire(&mut self, now: Instant) -> Option<NativeConfigurationSubmission> {
        if let Ok(ConfigurationTransition::Expired(submission)) = self
            .lifecycle
            .transition(ConfigurationEvent::DeadlineElapsed { now })
        {
            Some(submission)
        } else {
            None
        }
    }

    pub(crate) fn try_next_submission(
        &mut self,
    ) -> Result<Option<NativeConfigurationSubmission>, NativeConfigurationError> {
        match self.submissions.try_recv() {
            Ok(ticket) => match self
                .lifecycle
                .transition(ConfigurationEvent::CompletionReceived { ticket })?
            {
                ConfigurationTransition::Completed(submission) => Ok(Some(submission)),
                ConfigurationTransition::Queued
                | ConfigurationTransition::Expired(_)
                | ConfigurationTransition::Unchanged
                | ConfigurationTransition::Reopened => Ok(None),
            },
            Err(std::sync::mpsc::TryRecvError::Empty) => Ok(None),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.lifecycle
                    .transition(ConfigurationEvent::CompletionNotificationsClosed)?;
                Ok(None)
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn set_call_for_test(&mut self, call: NativeConfigurationCall) {
        if self
            .lifecycle
            .transition(ConfigurationEvent::RestoreCall(call))
            .is_err()
        {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CONFIGURATION_COMPLETION_TIMEOUT, NativeConfigurationQueueReceiver,
        native_configuration_queue,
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
        let mut configuration = session.initial_configuration().unwrap();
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
    fn late_completion_after_timeout_is_rejected_without_mutating_accepted_configuration() {
        let SessionFixture {
            mut session,
            receiver,
            submissions,
        } = fixture();
        let start = Instant::now();
        let pending = ticket(73, 2);
        let initial = session.initial_configuration().unwrap();
        let requested = bumped_configuration(&session, 1);
        session
            .submit_at(pending, &requested, true, false, start)
            .unwrap();
        let queued = receiver.receiver.try_recv().unwrap();
        assert_eq!(queued.ticket, pending);
        assert_eq!(queued.configuration, requested);
        assert!(matches!(
            session.lifecycle.phase,
            ConfigurationPhase::Pending { ticket: active, .. } if active.ticket() == pending
        ));
        assert_eq!(session.initial_configuration(), Some(initial.clone()));
        assert!(!session.recording_requires_reopen());

        let deadline = start + CONFIGURATION_COMPLETION_TIMEOUT;
        assert_eq!(session.call_deadline(), Some(deadline));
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
        assert_eq!(session.lifecycle.fence_generation, 1);
        assert_eq!(session.call_deadline(), None);
        assert_eq!(session.initial_configuration(), Some(initial.clone()));
        assert!(!session.recording_requires_reopen());

        submissions.send(pending).unwrap();
        assert_eq!(
            session.try_next_submission(),
            Err(NativeConfigurationError::StaleRequestId)
        );
        assert_eq!(session.initial_configuration(), Some(initial));
        assert!(!session.recording_requires_reopen());
        assert!(session.is_quarantined());
        assert_eq!(
            session.call(),
            NativeConfigurationCall::Failed { ticket: pending }
        );
        assert_eq!(session.lifecycle.fence_generation, 1);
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
        let initial = session.initial_configuration().unwrap();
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
        assert_eq!(session.initial_configuration(), Some(initial.clone()));
        assert!(!session.recording_requires_reopen());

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
        assert_eq!(session.initial_configuration(), Some(initial));
        assert!(!session.recording_requires_reopen());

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
        assert_eq!(session.initial_configuration(), Some(requested));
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
    fn accepted_configuration_and_reopen_requirement_commit_only_after_driver_completion() {
        let SessionFixture {
            mut session,
            receiver,
            submissions,
        } = fixture();
        let start = Instant::now();
        let pending = ticket(73, 2);
        let initial = session.initial_configuration().unwrap();
        let requested = bumped_configuration(&session, 1);
        session
            .submit_at(pending, &requested, true, false, start)
            .unwrap();
        let _queued = receiver.receiver.try_recv().unwrap();
        assert!(matches!(
            session.lifecycle.phase,
            ConfigurationPhase::Pending { ticket: active, .. } if active.ticket() == pending
        ));
        assert_eq!(session.initial_configuration(), Some(initial));
        assert!(!session.recording_requires_reopen());
        assert_eq!(session.lifecycle.fence_generation, 0);

        submissions.send(pending).unwrap();
        let completed = session.try_next_submission().unwrap().unwrap();
        assert_eq!(
            completed.status,
            NativeConfigurationCallStatus::DriverCallReturned
        );
        assert!(matches!(
            session.lifecycle.phase,
            ConfigurationPhase::Applied { ticket: active } if active.ticket() == pending
        ));
        assert_eq!(session.initial_configuration(), Some(requested));
        assert!(session.recording_requires_reopen());
        assert_eq!(session.lifecycle.fence_generation, 0);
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
        let initial = session.initial_configuration().unwrap();
        let requested = bumped_configuration(&session, 1);
        session
            .submit_at(pending, &requested, true, false, start)
            .unwrap();
        let _queued = receiver.receiver.try_recv().unwrap();
        let deadline = start + CONFIGURATION_COMPLETION_TIMEOUT;
        let expired = session.expire(deadline).expect("timeout submission");
        assert_eq!(
            expired.status,
            NativeConfigurationCallStatus::NotificationLost
        );
        assert!(session.is_quarantined());
        assert!(matches!(
            session.lifecycle.phase,
            ConfigurationPhase::Quarantined { ticket: fenced } if fenced.ticket() == pending
        ));
        assert_eq!(session.lifecycle.fence_generation, 1);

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
        assert_eq!(session.initial_configuration(), Some(initial.clone()));
        assert!(!session.recording_requires_reopen());
        assert!(session.is_quarantined());

        session
            .reopen_with_configuration(Some(initial.clone()))
            .unwrap();
        assert_eq!(session.call(), NativeConfigurationCall::Idle);
        assert!(!session.is_quarantined());
        assert_eq!(session.lifecycle.fence_generation, 2);
        assert_eq!(session.initial_configuration(), Some(initial.clone()));
        assert!(!session.recording_requires_reopen());

        session
            .submit_at(retry, &retry_configuration, true, false, deadline)
            .unwrap();
        let queued = receiver.receiver.try_recv().unwrap();
        assert_eq!(queued.ticket, retry);
        assert_eq!(queued.configuration, retry_configuration);
        assert!(matches!(
            session.lifecycle.phase,
            ConfigurationPhase::Pending { ticket: active, .. } if active.ticket() == retry
        ));

        submissions.send(pending).unwrap();
        assert_eq!(
            session.try_next_submission(),
            Err(NativeConfigurationError::StaleRequestId)
        );
        assert_eq!(session.initial_configuration(), Some(initial));
        assert!(!session.recording_requires_reopen());
        assert!(matches!(
            session.lifecycle.phase,
            ConfigurationPhase::Pending { ticket: active, .. } if active.ticket() == retry
        ));

        submissions.send(retry).unwrap();
        let completed = session.try_next_submission().unwrap().unwrap();
        assert_eq!(
            completed.status,
            NativeConfigurationCallStatus::DriverCallReturned
        );
        assert_eq!(session.initial_configuration(), Some(retry_configuration));
        assert!(session.recording_requires_reopen());
    }

    #[test]
    fn completion_channel_loss_fails_pending_call_without_commit_and_fences_generation() {
        let SessionFixture {
            mut session,
            receiver,
            submissions,
        } = fixture();
        let start = Instant::now();
        let pending = ticket(73, 2);
        let initial = session.initial_configuration().unwrap();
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
        assert!(matches!(
            session.lifecycle.phase,
            ConfigurationPhase::Failed { ticket: failed } if failed.ticket() == pending
        ));
        assert_eq!(session.initial_configuration(), Some(initial));
        assert!(!session.recording_requires_reopen());
        assert_eq!(session.lifecycle.fence_generation, 1);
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
    }
}
