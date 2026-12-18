use native_instruments::{
    BenchInstrumentTargets, BenchInstrumentsUpdate, InstrumentDisplayState, InstrumentSetupState,
    LvdtReading, ScopeChannel,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LvdtRequestError {
    RequestRejected { detail: String },
}

impl LvdtRequestError {
    pub fn rejected(detail: impl Into<String>) -> Self {
        Self::RequestRejected {
            detail: detail.into(),
        }
    }

    pub fn detail(&self) -> &str {
        match self {
            Self::RequestRejected { detail } => detail,
        }
    }
}

impl std::fmt::Display for LvdtRequestError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.detail())
    }
}

impl std::error::Error for LvdtRequestError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LvdtReadingToken {
    Unknown,
    Measured(u64),
    Failed(u64),
}

pub fn lvdt_reading_token(reading: &LvdtReading) -> LvdtReadingToken {
    match reading {
        LvdtReading::Unknown => LvdtReadingToken::Unknown,
        LvdtReading::Measured {
            measured_unix_ms, ..
        } => LvdtReadingToken::Measured(*measured_unix_ms),
        LvdtReading::Failed {
            measured_unix_ms, ..
        } => LvdtReadingToken::Failed(*measured_unix_ms),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BenchRequestSignature {
    pub wavegen_setup: InstrumentSetupState,
    pub scope_setup: InstrumentSetupState,
    pub wavegen_display: InstrumentDisplayState,
    pub scope_display: InstrumentDisplayState,
    pub setup_generation: u64,
    pub display_generation: u64,
    pub applied_targets: BenchInstrumentTargets,
    pub applied_preset_present: bool,
    pub wavegen_snapshot_present: bool,
    pub scope_snapshot_present: bool,
    pub lvdt: LvdtReadingToken,
    pub lvdt_channel: ScopeChannel,
    pub selected_channel: ScopeChannel,
}

impl BenchRequestSignature {
    pub fn from_update(update: &BenchInstrumentsUpdate) -> Self {
        Self::from_update_for_channel(update, update.lvdt_channel)
    }

    pub fn from_update_for_channel(
        update: &BenchInstrumentsUpdate,
        selected_channel: ScopeChannel,
    ) -> Self {
        Self {
            wavegen_setup: update.wavegen_setup.clone(),
            scope_setup: update.scope_setup.clone(),
            wavegen_display: update.wavegen_display.clone(),
            scope_display: update.scope_display.clone(),
            setup_generation: update.setup_generation,
            display_generation: update.display_generation,
            applied_targets: update.applied_targets,
            applied_preset_present: update.applied_preset.is_some(),
            wavegen_snapshot_present: update.wavegen_snapshot.is_some(),
            scope_snapshot_present: update.scope_snapshot.is_some(),
            lvdt: lvdt_reading_token(&update.lvdt),
            lvdt_channel: update.lvdt_channel,
            selected_channel,
        }
    }

    pub fn with_selected_channel(mut self, selected_channel: ScopeChannel) -> Self {
        self.selected_channel = selected_channel;
        self
    }
}

#[derive(Clone, Debug)]
pub struct InactiveGate {
    last_observed: Option<LvdtReadingToken>,
    last_error: Option<LvdtRequestError>,
}

#[derive(Clone, Debug)]
pub struct ReadyGate {
    last_observed: Option<LvdtReadingToken>,
    last_requested: Option<(u64, BenchRequestSignature)>,
}

#[derive(Clone, Debug)]
pub struct PendingGate {
    last_observed: Option<LvdtReadingToken>,
    last_requested: Option<(u64, BenchRequestSignature)>,
}

#[derive(Clone, Debug)]
pub struct FailedGate {
    last_observed: Option<LvdtReadingToken>,
    failed_signature: Option<BenchRequestSignature>,
    last_error: LvdtRequestError,
}

#[derive(Clone, Debug)]
pub enum LvdtRequestGate {
    Inactive(InactiveGate),
    Ready(ReadyGate),
    Pending(PendingGate),
    Failed(FailedGate),
}

impl Default for LvdtRequestGate {
    fn default() -> Self {
        Self::Inactive(InactiveGate {
            last_observed: None,
            last_error: None,
        })
    }
}

impl LvdtRequestGate {
    fn last_observed(&self) -> Option<LvdtReadingToken> {
        match self {
            Self::Inactive(state) => state.last_observed,
            Self::Ready(state) => state.last_observed,
            Self::Pending(state) => state.last_observed,
            Self::Failed(state) => state.last_observed,
        }
    }

    pub fn observe(&mut self, reading: &LvdtReading, active: bool) -> bool {
        let token = lvdt_reading_token(reading);
        let fresh = self.last_observed() != Some(token);
        if !active {
            let last_error = match self {
                Self::Inactive(state) => state.last_error.clone(),
                Self::Failed(state) => Some(state.last_error.clone()),
                Self::Ready(_) | Self::Pending(_) => None,
            };
            *self = Self::Inactive(InactiveGate {
                last_observed: Some(token),
                last_error,
            });
            return fresh;
        }
        match self {
            Self::Inactive(_) => {
                *self = Self::Ready(ReadyGate {
                    last_observed: Some(token),
                    last_requested: None,
                });
            }
            Self::Ready(state) => {
                state.last_observed = Some(token);
            }
            Self::Pending(state) => {
                if fresh {
                    let last_observed = Some(token);
                    let last_requested = state.last_requested.clone();
                    *self = Self::Ready(ReadyGate {
                        last_observed,
                        last_requested,
                    });
                } else {
                    state.last_observed = Some(token);
                }
            }
            Self::Failed(state) => {
                state.last_observed = Some(token);
            }
        }
        fresh
    }

    pub fn should_request(
        &self,
        bench_updated_unix_ms: u64,
        signature: &BenchRequestSignature,
    ) -> bool {
        match self {
            Self::Inactive(_) | Self::Pending(_) => false,
            Self::Ready(state) => {
                !state
                    .last_requested
                    .as_ref()
                    .is_some_and(|(update_ms, requested_signature)| {
                        *update_ms == bench_updated_unix_ms && requested_signature == signature
                    })
            }
            Self::Failed(state) => state.failed_signature.as_ref() != Some(signature),
        }
    }

    pub fn mark_requested(
        &mut self,
        bench_updated_unix_ms: u64,
        signature: BenchRequestSignature,
        result: Result<(), LvdtRequestError>,
    ) {
        if let Self::Inactive(state) = self {
            match result {
                Ok(()) => state.last_error = None,
                Err(error) => state.last_error = Some(error),
            }
            return;
        }
        let last_observed = self.last_observed();
        match result {
            Ok(()) => {
                *self = Self::Pending(PendingGate {
                    last_observed,
                    last_requested: Some((bench_updated_unix_ms, signature)),
                });
            }
            Err(error) => {
                *self = Self::Failed(FailedGate {
                    last_observed,
                    failed_signature: Some(signature),
                    last_error: error,
                });
            }
        }
    }

    pub fn mark_manual_requested(&mut self, result: Result<(), LvdtRequestError>) {
        if let Self::Inactive(state) = self {
            match result {
                Ok(()) => state.last_error = None,
                Err(error) => state.last_error = Some(error),
            }
            return;
        }
        let last_observed = self.last_observed();
        match result {
            Ok(()) => {
                *self = Self::Pending(PendingGate {
                    last_observed,
                    last_requested: None,
                });
            }
            Err(error) => {
                *self = Self::Failed(FailedGate {
                    last_observed,
                    failed_signature: None,
                    last_error: error,
                });
            }
        }
    }

    pub fn last_error(&self) -> Option<&str> {
        match self {
            Self::Inactive(state) => state.last_error.as_ref().map(LvdtRequestError::detail),
            Self::Failed(state) => Some(state.last_error.detail()),
            Self::Ready(_) | Self::Pending(_) => None,
        }
    }

    pub fn reset_for_channel_change(&mut self) {
        *self = if matches!(self, Self::Inactive(_)) {
            Self::Inactive(InactiveGate {
                last_observed: None,
                last_error: None,
            })
        } else {
            Self::Ready(ReadyGate {
                last_observed: None,
                last_requested: None,
            })
        };
    }
}
