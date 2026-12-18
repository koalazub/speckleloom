use std::fmt;

use capture_protocol_core::wire;
use native_recording::{
    NativeRecordingError, NativeRecordingFailureKind, NativeRecordingFinalizeError,
    NativeRecordingStats,
};

use crate::diagnostic_category::DiagnosticCategory;

use super::{
    camera_configuration::RecordingConfigurationError,
    output::OutputError,
};

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RecordingFailureScope {
    TrialCritical,
    DerivedOnly,
}

pub(super) use native_acquisition::RecordingStartFailureKind;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RecordingStartFailureCause {
    Configuration {
        source: Box<RecordingConfigurationError>,
    },
    Output {
        source: Box<OutputError>,
    },
}

impl fmt::Display for RecordingStartFailureCause {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Configuration { source } => write!(formatter, "{source}"),
            Self::Output { source } => write!(formatter, "{source}"),
        }
    }
}

impl std::error::Error for RecordingStartFailureCause {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Configuration { source } => Some(&**source),
            Self::Output { source } => Some(&**source),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RecordingStartFailure {
    kind: RecordingStartFailureKind,
    message: String,
    cause: Option<RecordingStartFailureCause>,
}

impl RecordingStartFailure {
    pub(super) fn new(kind: RecordingStartFailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            cause: None,
        }
    }

    pub(super) fn from_configuration(
        kind: RecordingStartFailureKind,
        source: RecordingConfigurationError,
    ) -> Self {
        Self {
            kind,
            message: source.to_string(),
            cause: Some(RecordingStartFailureCause::Configuration {
                source: Box::new(source),
            }),
        }
    }

    pub(super) fn from_output(
        kind: RecordingStartFailureKind,
        source: OutputError,
    ) -> Self {
        Self {
            kind,
            message: source.to_string(),
            cause: Some(RecordingStartFailureCause::Output {
                source: Box::new(source),
            }),
        }
    }

    pub(super) fn with_bounded_message(&self, message: String) -> Self {
        Self {
            kind: self.kind,
            message,
            cause: self.cause.clone(),
        }
    }

    pub(super) fn kind(&self) -> RecordingStartFailureKind {
        self.kind
    }

    pub(super) fn message(&self) -> &str {
        &self.message
    }

    pub(super) fn category(&self) -> DiagnosticCategory {
        DiagnosticCategory::RecordingStart
    }

    #[cfg(test)]
    pub(super) fn scope(&self) -> RecordingFailureScope {
        RecordingFailureScope::TrialCritical
    }

    #[cfg(test)]
    pub(super) fn cause(&self) -> Option<&RecordingStartFailureCause> {
        self.cause.as_ref()
    }
}

impl fmt::Display for RecordingStartFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for RecordingStartFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.cause {
            Some(cause) => Some(cause),
            None => None,
        }
    }
}

pub(super) use native_acquisition::RawFinalizeFailureKind;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RawFinalizeFailure {
    kind: RawFinalizeFailureKind,
    outcome: wire::RecordingOutcome,
    message: String,
}

impl RawFinalizeFailure {
    pub(super) fn new(
        kind: RawFinalizeFailureKind,
        outcome: wire::RecordingOutcome,
        message: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            outcome,
            message: message.into(),
        }
    }

    #[cfg(test)]
    pub(super) fn kind(&self) -> RawFinalizeFailureKind {
        self.kind
    }

    pub(super) fn outcome(&self) -> wire::RecordingOutcome {
        self.outcome
    }

    pub(super) fn message(&self) -> &str {
        &self.message
    }

    pub(super) fn category(&self) -> DiagnosticCategory {
        match self.kind {
            RawFinalizeFailureKind::OperatorAbort => DiagnosticCategory::RecordingAbort,
            RawFinalizeFailureKind::ExecutionAbort
            | RawFinalizeFailureKind::AdmissionFailure
            | RawFinalizeFailureKind::SinkDetached
            | RawFinalizeFailureKind::WriterUnavailable
            | RawFinalizeFailureKind::IncompleteEvidence
            | RawFinalizeFailureKind::MissingEvidencePath
            | RawFinalizeFailureKind::FinalizationPanic
            | RawFinalizeFailureKind::PiezoSpool => DiagnosticCategory::RecordingRawFinalize,
        }
    }

    #[cfg(test)]
    pub(super) fn scope(&self) -> RecordingFailureScope {
        RecordingFailureScope::TrialCritical
    }
}

impl fmt::Display for RawFinalizeFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::ops::Deref for RawFinalizeFailure {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.message
    }
}

impl PartialEq<&str> for RawFinalizeFailure {
    fn eq(&self, other: &&str) -> bool {
        self.message == *other
    }
}

impl PartialEq<str> for RawFinalizeFailure {
    fn eq(&self, other: &str) -> bool {
        self.message == other
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NativeFinalizeFailureKind {
    Incomplete,
    Failed,
    WriterFailed,
    FinalizationFailed,
    WriterPanicked,
    WriterHandleMissing,
}

impl NativeFinalizeFailureKind {
    fn from_error(error: &NativeRecordingFinalizeError) -> Self {
        match error {
            NativeRecordingFinalizeError::Incomplete { .. } => Self::Incomplete,
            NativeRecordingFinalizeError::Failed { .. } => Self::Failed,
            NativeRecordingFinalizeError::WriterFailed { .. } => Self::WriterFailed,
            NativeRecordingFinalizeError::FinalizationFailed { .. } => Self::FinalizationFailed,
            NativeRecordingFinalizeError::WriterPanicked => Self::WriterPanicked,
            NativeRecordingFinalizeError::WriterHandleMissing => Self::WriterHandleMissing,
        }
    }
}

pub(super) use native_acquisition::DerivedOutputFailureKind;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DerivedOutputFailure {
    kind: DerivedOutputFailureKind,
    native_failure_kind: Option<NativeRecordingFailureKind>,
    finalize_failure_kind: Option<NativeFinalizeFailureKind>,
    message: String,
}

impl DerivedOutputFailure {
    pub(super) fn new(kind: DerivedOutputFailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            native_failure_kind: None,
            finalize_failure_kind: None,
            message: message.into(),
        }
    }

    #[cfg(test)]
    pub(super) fn admission(message: impl Into<String>) -> Self {
        Self {
            kind: DerivedOutputFailureKind::AdmissionOverflow,
            native_failure_kind: Some(NativeRecordingFailureKind::Admission),
            finalize_failure_kind: None,
            message: message.into(),
        }
    }

    #[cfg(test)]
    pub(super) fn other(message: impl Into<String>) -> Self {
        Self::new(DerivedOutputFailureKind::Recovery, message)
    }

    #[cfg(test)]
    pub(super) fn submit(message: impl Into<String>) -> Self {
        Self::new(DerivedOutputFailureKind::Submit, message)
    }

    pub(super) fn finish(message: impl Into<String>) -> Self {
        Self::new(DerivedOutputFailureKind::Finalize, message)
    }

    pub(super) fn recovery(message: impl Into<String>) -> Self {
        Self::new(DerivedOutputFailureKind::Recovery, message)
    }

    pub(super) fn piezo_spool(message: impl Into<String>) -> Self {
        Self::new(DerivedOutputFailureKind::PiezoSpool, message)
    }

    pub(super) fn from_native_error(
        error: &NativeRecordingError,
        message: impl Into<String>,
    ) -> Self {
        let kind = match error.kind() {
            NativeRecordingFailureKind::Admission => DerivedOutputFailureKind::AdmissionOverflow,
            NativeRecordingFailureKind::Configuration
            | NativeRecordingFailureKind::DeviceGeometry
            | NativeRecordingFailureKind::Marker
            | NativeRecordingFailureKind::Io
            | NativeRecordingFailureKind::State
            | NativeRecordingFailureKind::Writer
            | NativeRecordingFailureKind::Startup => DerivedOutputFailureKind::Submit,
        };
        Self {
            kind,
            native_failure_kind: Some(error.kind()),
            finalize_failure_kind: None,
            message: message.into(),
        }
    }

    pub(super) fn from_native_start(
        error: &NativeRecordingError,
        message: impl Into<String>,
    ) -> Self {
        Self {
            kind: DerivedOutputFailureKind::Start,
            native_failure_kind: Some(error.kind()),
            finalize_failure_kind: None,
            message: message.into(),
        }
    }

    pub(super) fn from_native_snapshot(snapshot: &NativeRecordingStats) -> Self {
        let message = snapshot
            .error
            .clone()
            .unwrap_or_else(|| "native MCAP writer failed".into());
        Self {
            kind: DerivedOutputFailureKind::Finalize,
            native_failure_kind: snapshot.failure_kind,
            finalize_failure_kind: None,
            message,
        }
    }

    pub(super) fn from_finalize_error(
        error: &NativeRecordingFinalizeError,
        message: impl Into<String>,
    ) -> Self {
        Self {
            kind: DerivedOutputFailureKind::Finalize,
            native_failure_kind: None,
            finalize_failure_kind: Some(NativeFinalizeFailureKind::from_error(error)),
            message: message.into(),
        }
    }

    pub(super) fn with_message(&self, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            ..self.clone()
        }
    }

    #[cfg(test)]
    pub(super) fn native_failure_kind(&self) -> Option<NativeRecordingFailureKind> {
        self.native_failure_kind
    }

    #[cfg(test)]
    pub(super) fn finalize_failure_kind(&self) -> Option<NativeFinalizeFailureKind> {
        self.finalize_failure_kind
    }

    pub(super) fn is_admission(&self) -> bool {
        self.native_failure_kind == Some(NativeRecordingFailureKind::Admission)
    }

    pub(super) fn message(&self) -> &str {
        &self.message
    }

    pub(super) fn category(&self) -> DiagnosticCategory {
        match self.kind {
            DerivedOutputFailureKind::Start => DiagnosticCategory::RecordingStart,
            DerivedOutputFailureKind::Submit => DiagnosticCategory::RecordingSubmit,
            DerivedOutputFailureKind::AdmissionOverflow => DiagnosticCategory::RecordingOverflow,
            DerivedOutputFailureKind::Finalize => DiagnosticCategory::RecordingFinish,
            DerivedOutputFailureKind::Recovery => DiagnosticCategory::RecordingDerivedOutput,
            DerivedOutputFailureKind::PiezoSpool => DiagnosticCategory::PiezoSpool,
        }
    }

    #[cfg(test)]
    pub(super) fn scope(&self) -> RecordingFailureScope {
        RecordingFailureScope::DerivedOnly
    }
}

impl fmt::Display for DerivedOutputFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CameraTerminalFailureKind {
    Open,
    Read,
    Decode,
    Configuration,
    State,
}

impl CameraTerminalFailureKind {
    pub(super) fn from_category(category: &DiagnosticCategory) -> Self {
        match category {
            DiagnosticCategory::CameraUnavailable
            | DiagnosticCategory::CameraBusy
            | DiagnosticCategory::CameraPermission
            | DiagnosticCategory::CameraOpen
            | DiagnosticCategory::CameraReopen => Self::Open,
            DiagnosticCategory::CameraRead => Self::Read,
            DiagnosticCategory::CameraDecode => Self::Decode,
            DiagnosticCategory::CameraConfiguration => Self::Configuration,
            _ => Self::State,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CameraTerminalFailure {
    kind: CameraTerminalFailureKind,
    category: DiagnosticCategory,
    message: String,
}

impl CameraTerminalFailure {
    pub(super) fn new(
        kind: CameraTerminalFailureKind,
        category: DiagnosticCategory,
        message: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            category,
            message: message.into(),
        }
    }

    pub(super) fn categorized(category: DiagnosticCategory, message: impl Into<String>) -> Self {
        let kind = CameraTerminalFailureKind::from_category(&category);
        Self::new(kind, category, message)
    }

    pub(super) fn state(message: impl Into<String>) -> Self {
        Self::new(
            CameraTerminalFailureKind::State,
            DiagnosticCategory::NativeWorker,
            message,
        )
    }

    #[cfg(test)]
    pub(super) fn kind(&self) -> CameraTerminalFailureKind {
        self.kind
    }

    pub(super) fn category(&self) -> DiagnosticCategory {
        self.category.clone()
    }

    pub(super) fn message(&self) -> &str {
        &self.message
    }

    #[cfg(test)]
    pub(super) fn scope(&self) -> RecordingFailureScope {
        RecordingFailureScope::TrialCritical
    }
}

impl fmt::Display for CameraTerminalFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RecordingLifecycleError {
    StartRejected(RecordingStartFailure),
    RawFinalize(RawFinalizeFailure),
    DerivedOutput(DerivedOutputFailure),
    CameraTerminal(CameraTerminalFailure),
}

impl RecordingLifecycleError {
    pub(super) fn category(&self) -> DiagnosticCategory {
        match self {
            Self::StartRejected(failure) => failure.category(),
            Self::RawFinalize(failure) => failure.category(),
            Self::DerivedOutput(failure) => failure.category(),
            Self::CameraTerminal(failure) => failure.category(),
        }
    }

    #[cfg(test)]
    pub(super) fn scope(&self) -> RecordingFailureScope {
        match self {
            Self::StartRejected(failure) => failure.scope(),
            Self::RawFinalize(failure) => failure.scope(),
            Self::DerivedOutput(failure) => failure.scope(),
            Self::CameraTerminal(failure) => failure.scope(),
        }
    }

    pub(super) fn message(&self) -> &str {
        match self {
            Self::StartRejected(failure) => failure.message(),
            Self::RawFinalize(failure) => failure.message(),
            Self::DerivedOutput(failure) => failure.message(),
            Self::CameraTerminal(failure) => failure.message(),
        }
    }
}

impl fmt::Display for RecordingLifecycleError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl From<DerivedOutputFailure> for RecordingLifecycleError {
    fn from(failure: DerivedOutputFailure) -> Self {
        Self::DerivedOutput(failure)
    }
}

impl From<RawFinalizeFailure> for RecordingLifecycleError {
    fn from(failure: RawFinalizeFailure) -> Self {
        Self::RawFinalize(failure)
    }
}

impl From<RecordingStartFailure> for RecordingLifecycleError {
    fn from(failure: RecordingStartFailure) -> Self {
        Self::StartRejected(failure)
    }
}

impl From<CameraTerminalFailure> for RecordingLifecycleError {
    fn from(failure: CameraTerminalFailure) -> Self {
        Self::CameraTerminal(failure)
    }
}
