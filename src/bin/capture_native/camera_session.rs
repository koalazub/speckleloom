use std::sync::{Arc, Mutex};

use crate::diagnostic_category::DiagnosticCategory;
use native_acquisition::{
    CameraModelId as CoreCameraModelId, CameraOpenErrorKind as CoreCameraOpenErrorKind,
    CameraOpenFailure, CameraSessionCore, CameraSessionState, FailureCategory,
};
use native_camera::{
    CameraCancelHandle, CameraOpenError, CameraOpenErrorKind, NativeCamera,
    NativeSensorConfiguration, open_camera, open_camera_with_configuration,
};
use native_stream_types::NativeDeviceInfo;

use super::{
    camera_configuration::ConfigurationReconcileError,
    hot_pixel::HotPixelError,
    mutex_poison::{MutexPoison, MutexScope, lock_recovering},
    output::OutputError,
    recording_error::CameraTerminalFailure,
};

#[derive(Debug)]
pub(super) enum NativeWorkerFailure {
    CameraOpen(CameraOpenError),
    Terminal(CameraTerminalFailure),
    Output(Box<OutputError>),
    Configuration(Box<ConfigurationReconcileError>),
    CameraWithReconcile {
        category: DiagnosticCategory,
        message: String,
        source: Box<ConfigurationReconcileError>,
    },
    HotPixel(Box<HotPixelError>),
}

impl NativeWorkerFailure {
    pub(super) fn state(message: impl Into<String>) -> Self {
        Self::Terminal(CameraTerminalFailure::state(message))
    }

    pub(super) fn categorized(category: DiagnosticCategory, message: impl Into<String>) -> Self {
        Self::Terminal(CameraTerminalFailure::categorized(category, message))
    }

    pub(super) fn camera_with_reconcile(
        category: DiagnosticCategory,
        message: impl Into<String>,
        source: ConfigurationReconcileError,
    ) -> Self {
        Self::CameraWithReconcile {
            category,
            message: message.into(),
            source: Box::new(source),
        }
    }

    pub(super) fn category(&self) -> DiagnosticCategory {
        match self {
            Self::CameraOpen(error) => camera_open_category(error.kind()),
            Self::Terminal(failure) => failure.category(),
            Self::Output(_) | Self::HotPixel(_) => DiagnosticCategory::NativeWorker,
            Self::Configuration(_) => DiagnosticCategory::CameraConfiguration,
            Self::CameraWithReconcile { category, .. } => category.clone(),
        }
    }
}

fn camera_open_category(kind: CameraOpenErrorKind) -> DiagnosticCategory {
    match kind {
        CameraOpenErrorKind::Unavailable => DiagnosticCategory::CameraUnavailable,
        CameraOpenErrorKind::Busy => DiagnosticCategory::CameraBusy,
        CameraOpenErrorKind::PermissionDenied => DiagnosticCategory::CameraPermission,
        CameraOpenErrorKind::Communication => DiagnosticCategory::CameraRead,
        CameraOpenErrorKind::Unsupported => DiagnosticCategory::CameraUnsupported,
        CameraOpenErrorKind::OpenFailure => DiagnosticCategory::CameraOpen,
    }
}

fn core_open_kind(kind: CameraOpenErrorKind) -> CoreCameraOpenErrorKind {
    match kind {
        CameraOpenErrorKind::Unavailable => CoreCameraOpenErrorKind::Unavailable,
        CameraOpenErrorKind::Busy => CoreCameraOpenErrorKind::Busy,
        CameraOpenErrorKind::PermissionDenied => CoreCameraOpenErrorKind::PermissionDenied,
        CameraOpenErrorKind::Communication => CoreCameraOpenErrorKind::Communication,
        CameraOpenErrorKind::Unsupported => CoreCameraOpenErrorKind::Unsupported,
        CameraOpenErrorKind::OpenFailure => CoreCameraOpenErrorKind::OpenFailure,
    }
}

fn core_open_failure(error: &CameraOpenError) -> CameraOpenFailure {
    CameraOpenFailure::new(core_open_kind(error.kind()), error.to_string())
}

fn reopen_category(category: FailureCategory) -> DiagnosticCategory {
    match category {
        FailureCategory::CameraReopen => DiagnosticCategory::CameraReopen,
        _ => DiagnosticCategory::CameraConfiguration,
    }
}

impl std::fmt::Display for NativeWorkerFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CameraOpen(error) => write!(formatter, "could not open camera: {error}"),
            Self::Terminal(failure) => formatter.write_str(failure.message()),
            Self::Output(error) => write!(formatter, "{error}"),
            Self::Configuration(error) => {
                write!(
                    formatter,
                    "could not reconcile camera configuration: {error}"
                )
            }
            Self::CameraWithReconcile {
                message, source, ..
            } => write!(
                formatter,
                "{message}; configuration reconciliation failed: {source}"
            ),
            Self::HotPixel(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for NativeWorkerFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::CameraOpen(error) => Some(error),
            Self::Terminal(_) => None,
            Self::Output(error) => Some(&**error),
            Self::Configuration(error) => Some(&**error),
            Self::CameraWithReconcile { source, .. } => Some(&**source),
            Self::HotPixel(error) => Some(&**error),
        }
    }
}

impl From<String> for NativeWorkerFailure {
    fn from(error: String) -> Self {
        Self::state(error)
    }
}

impl From<&str> for NativeWorkerFailure {
    fn from(error: &str) -> Self {
        Self::state(error)
    }
}

impl From<OutputError> for NativeWorkerFailure {
    fn from(error: OutputError) -> Self {
        Self::Output(Box::new(error))
    }
}

impl From<ConfigurationReconcileError> for NativeWorkerFailure {
    fn from(error: ConfigurationReconcileError) -> Self {
        Self::Configuration(Box::new(error))
    }
}

pub(super) struct CameraSession {
    core: CameraSessionCore,
    handle: Option<NativeCamera>,
    info: NativeDeviceInfo,
    cancel: Arc<Mutex<CameraCancelHandle>>,
}

impl CameraSession {
    pub(super) fn open() -> Result<Self, NativeWorkerFailure> {
        let mut core = CameraSessionCore::new();
        core.begin_open(None);
        let camera = match open_camera(None) {
            Ok(camera) => camera,
            Err(error) => {
                core.open_failed(&core_open_failure(&error));
                return Err(NativeWorkerFailure::CameraOpen(error));
            }
        };
        let info = camera.info().clone();
        let model = CoreCameraModelId::new(camera.model().as_str());
        core.open_succeeded(info.clone(), model, 1);
        let cancel = Arc::new(Mutex::new(camera.cancel_handle()));
        Ok(Self {
            core,
            handle: Some(camera),
            info,
            cancel,
        })
    }

    pub(super) fn info(&self) -> &NativeDeviceInfo {
        &self.info
    }

    pub(super) fn cancel_handle(&self) -> Arc<Mutex<CameraCancelHandle>> {
        Arc::clone(&self.cancel)
    }

    pub(super) fn camera(&self) -> Result<&NativeCamera, NativeWorkerFailure> {
        self.handle
            .as_ref()
            .ok_or_else(|| "camera is closed".into())
    }

    pub(super) fn camera_mut(&mut self) -> Result<&mut NativeCamera, NativeWorkerFailure> {
        self.handle
            .as_mut()
            .ok_or_else(|| "camera is closed".into())
    }

    pub(super) fn reopen(
        &mut self,
        sensor: &NativeSensorConfiguration,
    ) -> Result<(), NativeWorkerFailure> {
        if let CameraSessionState::Open { serial, .. } = self.core.state()
            && serial.is_empty()
        {
            return Err(
                "camera serial is unavailable; refusing to reopen a different device".into(),
            );
        }
        let (serial, _model) = self.core.begin_reopen().map_err(|category| {
            NativeWorkerFailure::categorized(
                reopen_category(category),
                "camera is already closed for reopen",
            )
        })?;
        self.handle = None;
        let reopened = match open_camera_with_configuration(Some(&serial), Some(sensor)) {
            Ok(reopened) => reopened,
            Err(error) => {
                self.core.close();
                return Err(NativeWorkerFailure::CameraOpen(error));
            }
        };
        let reopened_model = CoreCameraModelId::new(reopened.model().as_str());
        if self
            .core
            .reopen_succeeded(reopened.info().clone(), reopened_model)
            .is_err()
        {
            return Err("reopened camera identity does not match the prior device".into());
        }
        self.info = reopened.info().clone();
        let cancel_handle = reopened.cancel_handle();
        let (mut cancel, poison) = lock_recovering(&self.cancel, MutexScope::CameraCancel);
        if let Some(poison) = poison {
            self.handle = Some(reopened);
            return Err(NativeWorkerFailure::state(poison.to_string()));
        }
        *cancel = cancel_handle;
        drop(cancel);
        self.handle = Some(reopened);
        Ok(())
    }

    pub(super) fn interrupt_cancel(&self) -> Result<(), MutexPoison> {
        let (cancel, poison) = lock_recovering(&self.cancel, MutexScope::CameraCancel);
        if let Some(poison) = poison {
            return Err(poison);
        }
        cancel.interrupt();
        Ok(())
    }

    pub(super) fn wake_cancel(&self) -> Result<(), MutexPoison> {
        let (cancel, poison) = lock_recovering(&self.cancel, MutexScope::CameraCancel);
        if let Some(poison) = poison {
            return Err(poison);
        }
        cancel.wake();
        Ok(())
    }
}
