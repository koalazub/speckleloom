use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SettingsTransitionError {
    #[error("Another settings operation is still running.")]
    Busy,
    #[error("No settings save is pending.")]
    NotSaving,
    #[error("No settings recovery is pending.")]
    NotRecovering,
    #[error("A newer settings change replaced this one.")]
    Stale,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsStatus {
    Info(String),
    Saving { generation: u64 },
    Saved,
    SaveFailed { message: String },
    Recovering { generation: u64 },
    Recovered { backup: PathBuf },
    RecoveryFailed { message: String },
}

impl SettingsStatus {
    pub fn text(&self) -> String {
        match self {
            Self::Info(message) => message.clone(),
            Self::Saving { .. } => "Saving…".to_owned(),
            Self::Saved => "Saved.".to_owned(),
            Self::SaveFailed { message } => format!(
                "Couldn't save settings: {message}. Check the settings folder, then try again."
            ),
            Self::Recovering { .. } => "Recovering settings…".to_owned(),
            Self::Recovered { backup } => format!(
                "Settings recovered. The damaged file was saved as {}.",
                backup.display()
            ),
            Self::RecoveryFailed { message } => format!(
                "Couldn't recover settings: {message}. Check the settings folder, then try again."
            ),
        }
    }

    pub fn is_error(&self) -> bool {
        matches!(self, Self::SaveFailed { .. } | Self::RecoveryFailed { .. })
    }

    pub fn is_busy(&self) -> bool {
        matches!(self, Self::Saving { .. } | Self::Recovering { .. })
    }

    pub fn begin_save(&self, generation: u64) -> Result<Self, SettingsTransitionError> {
        if matches!(self, Self::Recovering { .. }) {
            return Err(SettingsTransitionError::Busy);
        }
        Ok(Self::Saving { generation })
    }

    pub fn finish_save(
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

    pub fn begin_recovery(&self, generation: u64) -> Result<Self, SettingsTransitionError> {
        if self.is_busy() {
            return Err(SettingsTransitionError::Busy);
        }
        Ok(Self::Recovering { generation })
    }

    pub fn finish_recovery(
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
