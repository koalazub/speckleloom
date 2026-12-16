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

pub(crate) struct ConfigurationSession {
    sender: NativeConfigurationQueueSender,
    submissions: Receiver<NativeConfigurationTicket>,
    generation: Option<u64>,
    last_request_id: u64,
    call: NativeConfigurationCall,
    timeout: Duration,
    accepted: Option<ValidatedSensorConfiguration>,
    recording_requires_reopen: bool,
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
            .transpose()?;
        Ok(Self {
            sender,
            submissions,
            generation: None,
            last_request_id: 1,
            call: NativeConfigurationCall::Idle,
            timeout,
            accepted,
            recording_requires_reopen: false,
        })
    }

    pub(crate) fn initial_configuration(&self) -> Option<NativeSensorConfiguration> {
        self.accepted
            .as_ref()
            .map(|configuration| configuration.inner().clone())
    }

    pub(crate) fn recording_requires_reopen(&self) -> bool {
        self.recording_requires_reopen
    }

    pub(crate) fn call(&self) -> NativeConfigurationCall {
        self.call
    }

    pub(crate) fn call_deadline(&self) -> Option<Instant> {
        match self.call {
            NativeConfigurationCall::Awaiting { deadline, .. } => Some(deadline),
            _ => None,
        }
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
        if matches!(self.call, NativeConfigurationCall::Awaiting { .. }) {
            return Err(NativeConfigurationError::CallOutstanding);
        }
        let previous = self
            .accepted
            .as_ref()
            .ok_or(NativeConfigurationError::InitialConfigurationUnavailable)?;
        let validated = previous.validate_live_update(configuration)?;
        self.sender.submit_validated(ticket, validated.clone())?;
        self.generation = Some(ticket.session_generation());
        self.last_request_id = ticket.request_id();
        self.call = NativeConfigurationCall::Awaiting {
            ticket: ticket.ticket(),
            deadline: now + self.timeout,
        };
        self.accepted = Some(validated);
        self.recording_requires_reopen = true;
        Ok(())
    }

    pub(crate) fn expire(&mut self, now: Instant) -> Option<NativeConfigurationSubmission> {
        let NativeConfigurationCall::Awaiting { ticket, deadline } = self.call else {
            return None;
        };
        if now < deadline {
            return None;
        }
        self.call = NativeConfigurationCall::Failed { ticket };
        Some(NativeConfigurationSubmission {
            ticket,
            status: NativeConfigurationCallStatus::NotificationLost,
        })
    }

    pub(crate) fn try_next_submission(
        &mut self,
    ) -> Result<Option<NativeConfigurationSubmission>, NativeConfigurationError> {
        match self.submissions.try_recv() {
            Ok(ticket) => match self.call {
                NativeConfigurationCall::Awaiting {
                    ticket: pending,
                    deadline: _,
                } if pending == ticket => {
                    self.call = NativeConfigurationCall::Returned { ticket };
                    Ok(Some(NativeConfigurationSubmission {
                        ticket,
                        status: NativeConfigurationCallStatus::DriverCallReturned,
                    }))
                }
                NativeConfigurationCall::Awaiting {
                    ticket: pending, ..
                } if pending.session_generation != ticket.session_generation => {
                    Err(NativeConfigurationError::StaleSessionGeneration)
                }
                _ => Err(NativeConfigurationError::StaleRequestId),
            },
            Err(std::sync::mpsc::TryRecvError::Empty) => Ok(None),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Err(NativeConfigurationError::SubmissionNotificationsClosed)
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn set_call_for_test(&mut self, call: NativeConfigurationCall) {
        self.call = call;
    }
}
