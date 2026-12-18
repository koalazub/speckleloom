use std::{error::Error, fmt};

use capture_protocol_core::HotPixelProfileState;
use native_stream_types::{NativeBatch, SensorGeometry};

use crate::diagnostic_category::DiagnosticCategory;

pub(super) use native_acquisition::{
    HotPixelBaselineReport as NativeHotPixelReport, HotPixelBaselineStatus as NativeHotPixelStatus,
    HotPixelRecordingEvidence, hot_pixel_baseline_metadata, rejected_hot_pixel_report,
};
#[cfg(test)]
pub(super) use native_acquisition::{HotPixelCandidate, HotPixelEvidenceState};
use native_acquisition::{HotPixelGeometryError, HotPixelRuntime as CoreHotPixelRuntime};

use super::output::{OutputBus, OutputError, publish_error};

#[cfg(test)]
pub(super) type HotPixelBaselineEvidence = NativeHotPixelReport;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum HotPixelError {
    Geometry(HotPixelGeometryError),
    Protocol(capture_protocol_core::ProtocolError),
    Output(OutputError),
}

impl fmt::Display for HotPixelError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Geometry(error) => write!(
                formatter,
                "could not initialize the hot-pixel runtime: {error}"
            ),
            Self::Protocol(error) => write!(
                formatter,
                "could not encode the hot-pixel baseline report: {error}"
            ),
            Self::Output(error) => write!(
                formatter,
                "could not publish the hot-pixel baseline report: {error}"
            ),
        }
    }
}

impl Error for HotPixelError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Geometry(error) => Some(error),
            Self::Protocol(error) => Some(error),
            Self::Output(error) => Some(error),
        }
    }
}

impl From<HotPixelError> for super::camera_session::NativeWorkerFailure {
    fn from(error: HotPixelError) -> Self {
        Self::HotPixel(Box::new(error))
    }
}

pub(super) fn hot_pixel_report_packet(
    report: &NativeHotPixelReport,
) -> Result<Vec<u8>, HotPixelError> {
    native_acquisition::hot_pixel_report_packet(report).map_err(HotPixelError::Protocol)
}

pub(super) struct HotPixelRuntime {
    core: CoreHotPixelRuntime,
    profile: HotPixelProfileState,
}

impl HotPixelRuntime {
    pub(super) fn new(profile: HotPixelProfileState) -> Result<Self, HotPixelError> {
        let core = CoreHotPixelRuntime::new(profile).map_err(HotPixelError::Geometry)?;
        Ok(Self { core, profile })
    }

    pub(super) fn observe(&mut self, batch: &NativeBatch) {
        self.core.observe(&batch.events, batch.sensor_clock_us);
    }

    pub(super) fn invalidate_for_mask_apply(&mut self) {
        self.core.invalidate_for_mask_apply();
    }

    pub(super) fn invalidate_for_camera_reopen(&mut self) {
        self.core.invalidate_for_camera_reopen();
    }

    pub(super) fn recording_evidence(&self) -> HotPixelRecordingEvidence<'_> {
        self.core.recording_evidence()
    }

    pub(super) fn start_baseline(
        &mut self,
        recording_requested: bool,
        generation: u64,
        geometry: SensorGeometry,
        bus: &OutputBus,
    ) -> Result<(), HotPixelError> {
        if self.profile.is_legacy() {
            publish_error(
                bus,
                DiagnosticCategory::HotPixelProfile,
                "the worker has no pixel-mask profile for this camera; the hot-pixel baseline was not started",
            );
            return Ok(());
        }
        let report = if self.profile.active().is_none() {
            let status = if recording_requested {
                NativeHotPixelStatus::RejectedNotIdle
            } else {
                NativeHotPixelStatus::RejectedGeometry
            };
            rejected_hot_pixel_report(self.profile, generation, geometry, status)
        } else if recording_requested {
            rejected_hot_pixel_report(
                self.profile,
                generation,
                geometry,
                NativeHotPixelStatus::RejectedNotIdle,
            )
        } else {
            Some(self.core.start_baseline(false, generation))
        };
        match report {
            Some(report) => bus
                .publish_critical(hot_pixel_report_packet(&report)?)
                .map_err(HotPixelError::Output),
            None => {
                publish_error(
                    bus,
                    DiagnosticCategory::HotPixelProfile,
                    "the worker has no pixel-mask profile for this camera; the hot-pixel baseline was not started",
                );
                Ok(())
            }
        }
    }

    pub(super) fn stop_baseline(
        &mut self,
        generation: u64,
        geometry: SensorGeometry,
        bus: &OutputBus,
    ) -> Result<(), HotPixelError> {
        if self.profile.is_legacy() {
            publish_error(
                bus,
                DiagnosticCategory::HotPixelProfile,
                "the worker has no pixel-mask profile for this camera; the hot-pixel baseline could not be finalized",
            );
            return Ok(());
        }
        let report = if self.profile.active().is_none() {
            rejected_hot_pixel_report(
                self.profile,
                generation,
                geometry,
                NativeHotPixelStatus::RejectedGeometry,
            )
        } else {
            Some(self.core.stop_baseline(generation))
        };
        match report {
            Some(report) => bus
                .publish_critical(hot_pixel_report_packet(&report)?)
                .map_err(HotPixelError::Output),
            None => {
                publish_error(
                    bus,
                    DiagnosticCategory::HotPixelProfile,
                    "the worker has no pixel-mask profile for this camera; the hot-pixel baseline could not be finalized",
                );
                Ok(())
            }
        }
    }

    pub(super) fn cancel(&mut self, bus: &OutputBus) -> Result<Option<u64>, HotPixelError> {
        let Some(report) = self.core.cancel() else {
            return Ok(None);
        };
        let generation = report.generation;
        bus.publish_critical(hot_pixel_report_packet(&report)?)
            .map_err(HotPixelError::Output)?;
        Ok(Some(generation))
    }
}
