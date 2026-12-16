#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum AutoCalibrationLifecycle {
    #[default]
    Idle,
    Requested {
        started_session_generation: u64,
    },
    Settled {
        session_generation: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AutoCalibrationEvent {
    SessionReset,
    RequestStarted { session_generation: u64 },
    StartRejected { session_generation: u64 },
    AlreadyCurrent { session_generation: u64 },
    Settled { session_generation: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AutoCalibrationTransitionError {
    InvalidSessionGeneration,
    AlreadyRequested,
    AlreadySettled,
    NotRequested,
}

impl AutoCalibrationLifecycle {
    pub(crate) fn transition(
        &mut self,
        event: AutoCalibrationEvent,
    ) -> Result<(), AutoCalibrationTransitionError> {
        match event {
            AutoCalibrationEvent::SessionReset => {
                *self = Self::Idle;
                Ok(())
            }
            AutoCalibrationEvent::RequestStarted { session_generation } => {
                if session_generation == 0 {
                    return Err(AutoCalibrationTransitionError::InvalidSessionGeneration);
                }
                match *self {
                    Self::Idle => {
                        *self = Self::Requested {
                            started_session_generation: session_generation,
                        };
                        Ok(())
                    }
                    Self::Requested { .. } => Err(AutoCalibrationTransitionError::AlreadyRequested),
                    Self::Settled { .. } => Err(AutoCalibrationTransitionError::AlreadySettled),
                }
            }
            AutoCalibrationEvent::StartRejected { session_generation }
            | AutoCalibrationEvent::AlreadyCurrent { session_generation } => {
                if session_generation == 0 {
                    return Err(AutoCalibrationTransitionError::InvalidSessionGeneration);
                }
                match *self {
                    Self::Idle => {
                        *self = Self::Settled { session_generation };
                        Ok(())
                    }
                    Self::Requested { .. } => Err(AutoCalibrationTransitionError::AlreadyRequested),
                    Self::Settled { .. } => Err(AutoCalibrationTransitionError::AlreadySettled),
                }
            }
            AutoCalibrationEvent::Settled { session_generation } => {
                if session_generation == 0 {
                    return Err(AutoCalibrationTransitionError::InvalidSessionGeneration);
                }
                match *self {
                    Self::Requested {
                        started_session_generation,
                    } => {
                        *self = Self::Settled {
                            session_generation: session_generation.max(started_session_generation),
                        };
                        Ok(())
                    }
                    Self::Idle | Self::Settled { .. } => {
                        Err(AutoCalibrationTransitionError::NotRequested)
                    }
                }
            }
        }
    }
}
