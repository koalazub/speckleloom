use std::sync::{Arc, Mutex};

use native_camera::{
    CameraCancelHandle, CameraModelId, CameraOpenError, NativeCamera, NativeSensorConfiguration,
    open_camera, open_camera_with_configuration,
};
use native_stream_types::NativeDeviceInfo;

#[derive(Debug)]
pub(super) enum NativeWorkerFailure {
    CameraOpen(CameraOpenError),
    Categorized {
        category: &'static str,
        message: String,
    },
    Other(String),
}

impl NativeWorkerFailure {
    pub(super) fn category(&self) -> &'static str {
        match self {
            Self::CameraOpen(error) => error.category(),
            Self::Categorized { category, .. } => category,
            Self::Other(_) => "native_worker",
        }
    }
}

impl std::fmt::Display for NativeWorkerFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CameraOpen(error) => write!(formatter, "could not open camera: {error}"),
            Self::Categorized { message, .. } | Self::Other(message) => {
                formatter.write_str(message)
            }
        }
    }
}

impl From<String> for NativeWorkerFailure {
    fn from(error: String) -> Self {
        Self::Other(error)
    }
}

impl From<&str> for NativeWorkerFailure {
    fn from(error: &str) -> Self {
        Self::Other(error.to_owned())
    }
}

#[allow(clippy::large_enum_variant)]
enum CameraState {
    Open(NativeCamera),
    Closed,
}

pub(super) struct CameraSession {
    state: CameraState,
    info: NativeDeviceInfo,
    cancel: Arc<Mutex<CameraCancelHandle>>,
}

impl CameraSession {
    pub(super) fn open() -> Result<Self, NativeWorkerFailure> {
        let camera = open_camera(None).map_err(NativeWorkerFailure::CameraOpen)?;
        let info = camera.info().clone();
        let cancel = Arc::new(Mutex::new(camera.cancel_handle()));
        Ok(Self {
            state: CameraState::Open(camera),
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
        match &self.state {
            CameraState::Open(camera) => Ok(camera),
            CameraState::Closed => Err("camera is closed".into()),
        }
    }

    pub(super) fn camera_mut(&mut self) -> Result<&mut NativeCamera, NativeWorkerFailure> {
        match &mut self.state {
            CameraState::Open(camera) => Ok(camera),
            CameraState::Closed => Err("camera is closed".into()),
        }
    }

    pub(super) fn reopen(
        &mut self,
        sensor: &NativeSensorConfiguration,
    ) -> Result<(), NativeWorkerFailure> {
        let (serial, model): (String, CameraModelId) = match &self.state {
            CameraState::Open(camera) => (camera.info().serial.clone(), camera.model().clone()),
            CameraState::Closed => return Err("camera is already closed for reopen".into()),
        };
        if serial.is_empty() {
            return Err(
                "camera serial is unavailable; refusing to reopen a different device".into(),
            );
        }
        let previous = std::mem::replace(&mut self.state, CameraState::Closed);
        if let CameraState::Open(camera) = previous {
            drop(camera);
        }
        let reopened = match open_camera_with_configuration(Some(&serial), Some(sensor)) {
            Ok(reopened) => reopened,
            Err(error) => return Err(NativeWorkerFailure::CameraOpen(error)),
        };
        if *reopened.model() != model || reopened.info().serial != serial {
            return Err("reopened camera identity does not match the prior device".into());
        }
        self.info = reopened.info().clone();
        *self
            .cancel
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = reopened.cancel_handle();
        self.state = CameraState::Open(reopened);
        Ok(())
    }

    pub(super) fn interrupt_cancel(&self) {
        self.cancel
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .interrupt();
    }

    pub(super) fn wake_cancel(&self) {
        self.cancel
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .wake();
    }
}
