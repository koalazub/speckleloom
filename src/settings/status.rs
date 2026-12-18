use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SettingsTransitionError {
    Busy,
    NotSaving,
    NotRecovering,
    Stale,
}

impl std::fmt::Display for SettingsTransitionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy => formatter.write_str("Another settings operation is still running."),
            Self::NotSaving => formatter.write_str("No settings save is pending."),
            Self::NotRecovering => formatter.write_str("No settings recovery is pending."),
            Self::Stale => formatter.write_str("A newer settings change replaced this one."),
        }
    }
}

impl std::error::Error for SettingsTransitionError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SettingsStatus {
    Info(String),
    Saving { generation: u64 },
    Saved,
    SaveFailed { message: String },
    Recovering { generation: u64 },
    Recovered { backup: PathBuf },
    RecoveryFailed { message: String },
}

impl SettingsStatus {
    pub(crate) fn text(&self) -> String {
        match self {
            Self::Info(message) => message.clone(),
            Self::Saving { .. } => "Saving…".into(),
            Self::Saved => "Saved.".into(),
            Self::SaveFailed { message } => {
                format!(
                    "Couldn't save settings: {message}. Check the settings folder, then try again."
                )
            }
            Self::Recovering { .. } => "Recovering settings…".into(),
            Self::Recovered { backup } => format!(
                "Settings recovered. The damaged file was saved as {}.",
                backup.display()
            ),
            Self::RecoveryFailed { message } => {
                format!(
                    "Couldn't recover settings: {message}. Check the settings folder, then try again."
                )
            }
        }
    }

    pub(crate) fn is_error(&self) -> bool {
        matches!(self, Self::SaveFailed { .. } | Self::RecoveryFailed { .. })
    }

    pub(crate) fn is_busy(&self) -> bool {
        matches!(self, Self::Saving { .. } | Self::Recovering { .. })
    }

    pub(crate) fn begin_save(&self, generation: u64) -> Result<Self, SettingsTransitionError> {
        if matches!(self, Self::Recovering { .. }) {
            return Err(SettingsTransitionError::Busy);
        }
        Ok(Self::Saving { generation })
    }

    pub(crate) fn finish_save(
        &self,
        generation: u64,
        result: Result<(), String>,
    ) -> Result<Self, SettingsTransitionError> {
        let Self::Saving {
            generation: current,
        } = self
        else {
            return Err(SettingsTransitionError::NotSaving);
        };
        if *current != generation {
            return Err(SettingsTransitionError::Stale);
        }
        Ok(match result {
            Ok(()) => Self::Saved,
            Err(message) => Self::SaveFailed { message },
        })
    }

    pub(crate) fn begin_recovery(&self, generation: u64) -> Result<Self, SettingsTransitionError> {
        if self.is_busy() {
            return Err(SettingsTransitionError::Busy);
        }
        Ok(Self::Recovering { generation })
    }

    pub(crate) fn finish_recovery(
        &self,
        generation: u64,
        result: Result<PathBuf, String>,
    ) -> Result<Self, SettingsTransitionError> {
        let Self::Recovering {
            generation: current,
        } = self
        else {
            return Err(SettingsTransitionError::NotRecovering);
        };
        if *current != generation {
            return Err(SettingsTransitionError::Stale);
        }
        Ok(match result {
            Ok(backup) => Self::Recovered { backup },
            Err(message) => Self::RecoveryFailed { message },
        })
    }
}
