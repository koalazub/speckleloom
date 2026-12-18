use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use capture_protocol_core::configuration;
use capture_protocol_core::wire;
use native_stream_types::recording_provenance::{
    ConfigurationStateMetadataKey, ProvenanceStatus, RecordingProvenanceKey, SnapshotMissingReason,
};
use prophesee_events::provenance::{CompletionClassification, RecordingInspection};

use super::evidence::{
    CompletionEvidence, ProvenanceNotice, RecordingProvenance, ValidationEvidence,
};

#[derive(Debug, thiserror::Error)]
pub enum RecordingProvenanceError {
    #[error("Choose an MCAP recording to inspect its provenance.")]
    NotMcap,
    #[error("Recording provenance inspection cancelled")]
    Cancelled {
        #[source]
        source: prophesee_events::provenance::ProvenanceError,
    },
    #[error("Recording provenance inspection failed: {source}")]
    Inspect {
        #[source]
        source: prophesee_events::provenance::ProvenanceError,
    },
    #[error("Recorded configuration is invalid: {source}")]
    Configuration {
        #[source]
        source: configuration::ConfigurationError,
    },
    #[error("Recorded device capabilities are invalid: {source}")]
    Capabilities {
        #[source]
        source: configuration::ConfigurationError,
    },
}

impl RecordingProvenanceError {
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled { .. })
    }
}

#[derive(Default)]
pub struct InspectionCancellation(Arc<AtomicBool>);

impl InspectionCancellation {
    pub fn token(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.0)
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

impl Drop for InspectionCancellation {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

pub fn load_provenance(
    path: &Path,
    cancelled: &AtomicBool,
) -> Result<RecordingProvenance, RecordingProvenanceError> {
    let has_mcap_extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mcap"));
    if !has_mcap_extension {
        return Err(RecordingProvenanceError::NotMcap);
    }
    let inspection = match prophesee_events::provenance::inspect(path, cancelled) {
        Ok(inspection) => inspection,
        Err(error) => {
            let typed_error = match error {
                error @ prophesee_events::provenance::ProvenanceError::Cancelled => {
                    RecordingProvenanceError::Cancelled { source: error }
                }
                source => RecordingProvenanceError::Inspect { source },
            };
            return Err(typed_error);
        }
    };
    present_provenance(inspection)
}

pub fn present_provenance(
    inspection: RecordingInspection,
) -> Result<RecordingProvenance, RecordingProvenanceError> {
    let configuration_state = match inspection.configuration_state_packet.as_ref() {
        Some(packet) => match configuration::decode_configuration_state(packet, None, None, None) {
            Ok(state) => Some(state),
            Err(source) => return Err(RecordingProvenanceError::Configuration { source }),
        },
        None => None,
    };
    let capabilities = match inspection.device_capabilities_packet.as_ref() {
        Some(packet) => match configuration::decode_device_capabilities(packet) {
            Ok(decoded) => Some(decoded),
            Err(source) => return Err(RecordingProvenanceError::Capabilities { source }),
        },
        None => None,
    };
    let completion = match inspection.completion {
        CompletionClassification::Verified => CompletionEvidence::Verified,
        CompletionClassification::LegacyUnknown => CompletionEvidence::LegacyUnknown,
    };
    let validation = ValidationEvidence {
        completion: Some(completion),
        completion_detail: Some(inspection.completion_description),
        event_count: Some(inspection.event_count),
        trigger_count: Some(inspection.trigger_count),
        source_sha256: Some(inspection.source_sha256),
        capabilities,
    };
    let mut notices = Vec::new();
    for (key, value) in inspection.configuration_metadata.into_iter().flatten() {
        notices.push(ProvenanceNotice::configuration(
            configuration_metadata_label(&key),
            configuration_metadata_value(&key, &value),
        ));
    }
    for (key, value) in inspection.bench_metadata.into_iter().flatten() {
        notices.push(ProvenanceNotice::legacy(
            human_words(&key),
            human_value(&value),
        ));
    }
    for notice in inspection.notices {
        notices.push(ProvenanceNotice::inspection(notice));
    }
    Ok(RecordingProvenance {
        path: inspection.path,
        context: inspection.recording_context,
        configuration: configuration_state,
        validation,
        notices,
    })
}

fn human_words(value: &str) -> String {
    let words = value
        .split('_')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => {
            let mut formatted = String::new();
            formatted.push(first.to_ascii_uppercase());
            formatted.push_str(chars.as_str());
            formatted
        }
        None => words,
    }
}

fn human_value(value: &str) -> String {
    match value {
        "True" | "true" => "Yes".into(),
        "False" | "false" => "No".into(),
        "available" => "Available".into(),
        "unavailable" => "Not recorded".into(),
        "not_applicable" => "Not applicable".into(),
        "not_available_at_recording_start" => "Not available at recording start".into(),
        _ => human_words(value),
    }
}

fn invalid_recorded_value(value: &str, error: &impl std::fmt::Display) -> String {
    format!("{} (invalid recorded value: {error})", human_value(value))
}

fn provenance_status_label(status: ProvenanceStatus) -> &'static str {
    match status {
        ProvenanceStatus::Available => "Available",
        ProvenanceStatus::Unavailable => "Not recorded",
        ProvenanceStatus::LegacyUnknown => "Legacy unknown",
    }
}

fn snapshot_missing_reason_label(reason: SnapshotMissingReason) -> &'static str {
    match reason {
        SnapshotMissingReason::NotApplicable => "Not applicable",
        SnapshotMissingReason::NotAvailableAtRecordingStart => "Not available at recording start",
        SnapshotMissingReason::NotDeclared => "Not declared",
    }
}

fn apply_status_label(status: wire::ApplyStatus) -> &'static str {
    match status {
        wire::ApplyStatus::NotRequested => "No request",
        wire::ApplyStatus::Pending => "Request pending",
        wire::ApplyStatus::Rejected => "Rejected",
        wire::ApplyStatus::Submitted => "Submitted",
        wire::ApplyStatus::DriverCallReturned => "Driver call returned",
        wire::ApplyStatus::AppliedUnverified => "Applied, not verified",
        wire::ApplyStatus::VerifiedReadback => "Verified by device readback",
        wire::ApplyStatus::Failed => "Failed",
    }
}

fn readback_mode_label(mode: wire::ReadbackMode) -> &'static str {
    match mode {
        wire::ReadbackMode::Unknown => "Unknown",
        wire::ReadbackMode::DeviceReadback => "Device readback",
        wire::ReadbackMode::ApplicationShadow => "Application shadow",
        wire::ReadbackMode::Unavailable => "Unavailable",
    }
}

fn value_origin_label(origin: wire::ValueOrigin) -> &'static str {
    match origin {
        wire::ValueOrigin::Unknown => "Unknown",
        wire::ValueOrigin::DriverDefault => "Driver default",
        wire::ValueOrigin::ApplicationRequest => "Application request",
        wire::ValueOrigin::DeviceReadback => "Device readback",
        wire::ValueOrigin::ApplicationShadow => "Application shadow",
    }
}

fn recording_phase_label(phase: wire::RecordingPhase) -> &'static str {
    match phase {
        wire::RecordingPhase::Idle => "Idle",
        wire::RecordingPhase::Starting => "Starting",
        wire::RecordingPhase::Recording => "Recording",
        wire::RecordingPhase::Flushing => "Flushing",
        wire::RecordingPhase::Completed => "Completed",
        wire::RecordingPhase::Failed => "Failed",
    }
}

fn sensor_policy_label(policy: wire::SensorConfigurationPolicy) -> &'static str {
    match policy {
        wire::SensorConfigurationPolicy::FreezeDuringRecording => "Frozen while recording",
        wire::SensorConfigurationPolicy::ExplicitOverrideRequired => "Explicit override required",
    }
}

fn hot_pixel_baseline_status_label(status: wire::HotPixelBaselineStatus) -> &'static str {
    match status {
        wire::HotPixelBaselineStatus::Idle => "Idle",
        wire::HotPixelBaselineStatus::Running => "Running",
        wire::HotPixelBaselineStatus::Completed => "Completed",
        wire::HotPixelBaselineStatus::Cancelled => "Cancelled",
        wire::HotPixelBaselineStatus::RejectedStaleGeneration => "Rejected stale generation",
        wire::HotPixelBaselineStatus::RejectedAlreadyRunning => "Rejected already running",
        wire::HotPixelBaselineStatus::RejectedUnknownGeneration => "Rejected unknown generation",
        wire::HotPixelBaselineStatus::RejectedNotIdle => "Rejected not idle",
        wire::HotPixelBaselineStatus::RejectedGeometry => "Rejected geometry",
    }
}

pub fn configuration_metadata_label(key: &str) -> String {
    if let Some(provenance_key) = RecordingProvenanceKey::from_key(key) {
        let label = match provenance_key {
            RecordingProvenanceKey::ConfigurationStateStatus => Some("Configuration state"),
            RecordingProvenanceKey::ConfigurationStateSha256 => Some("Configuration state SHA-256"),
            RecordingProvenanceKey::ConfigurationStateMissingReason => {
                Some("Why configuration state is absent")
            }
            RecordingProvenanceKey::ConfigurationAcknowledgedApplicationStatus => {
                Some("Acknowledged application")
            }
            RecordingProvenanceKey::DeviceCapabilitiesStatus => Some("Device capabilities"),
            RecordingProvenanceKey::DeviceCapabilitiesSha256 => Some("Device capabilities SHA-256"),
            RecordingProvenanceKey::DeviceCapabilitiesMissingReason => {
                Some("Why capabilities are absent")
            }
            RecordingProvenanceKey::ConfigurationAcknowledgedApplicationSha256
            | RecordingProvenanceKey::ConfigurationAcknowledgedApplicationRequestId => None,
        };
        if let Some(found_label) = label {
            return found_label.into();
        }
    }
    if let Some(state_key) = ConfigurationStateMetadataKey::from_key(key) {
        return match state_key {
            ConfigurationStateMetadataKey::SessionGeneration => "Session generation",
            ConfigurationStateMetadataKey::RequestId => "Request ID",
            ConfigurationStateMetadataKey::ApplyStatus => "Apply status",
            ConfigurationStateMetadataKey::AcknowledgedRequestId => "Acknowledged request ID",
            ConfigurationStateMetadataKey::ReadbackMode => "Readback mode",
            ConfigurationStateMetadataKey::CurrentOrigin => "Current value origin",
            ConfigurationStateMetadataKey::AppliedOrigin => "Applied value origin",
            ConfigurationStateMetadataKey::RecordingPhase => "Recording phase",
            ConfigurationStateMetadataKey::SensorConfigurationPolicy => {
                "Sensor configuration policy"
            }
        }
        .into();
    }
    human_words(key)
}

pub fn configuration_metadata_value(key: &str, value: &str) -> String {
    if matches!(
        value,
        "available" | "unavailable" | "not_applicable" | "not_available_at_recording_start"
    ) {
        return human_value(value);
    }
    if key.ends_with("_sha256") {
        return value.to_owned();
    }
    if let Some(provenance_key) = RecordingProvenanceKey::from_key(key) {
        match provenance_key {
            RecordingProvenanceKey::ConfigurationStateStatus
            | RecordingProvenanceKey::DeviceCapabilitiesStatus
            | RecordingProvenanceKey::ConfigurationAcknowledgedApplicationStatus => {
                return match ProvenanceStatus::parse(value) {
                    Ok(status) => provenance_status_label(status).into(),
                    Err(error) => invalid_recorded_value(value, &error),
                };
            }
            RecordingProvenanceKey::ConfigurationStateMissingReason
            | RecordingProvenanceKey::DeviceCapabilitiesMissingReason => {
                return match SnapshotMissingReason::parse(value) {
                    Ok(reason) => snapshot_missing_reason_label(reason).into(),
                    Err(error) => invalid_recorded_value(value, &error),
                };
            }
            RecordingProvenanceKey::ConfigurationStateSha256
            | RecordingProvenanceKey::DeviceCapabilitiesSha256
            | RecordingProvenanceKey::ConfigurationAcknowledgedApplicationSha256
            | RecordingProvenanceKey::ConfigurationAcknowledgedApplicationRequestId => {}
        }
    }
    if let Some(state_key) = ConfigurationStateMetadataKey::from_key(key) {
        let label = match state_key {
            ConfigurationStateMetadataKey::ApplyStatus => {
                match wire::ApplyStatus::parse_recorded_metadata_name(value) {
                    Ok(status) => Some(apply_status_label(status)),
                    Err(error) => return invalid_recorded_value(value, &error),
                }
            }
            ConfigurationStateMetadataKey::ReadbackMode => {
                match wire::ReadbackMode::parse_recorded_metadata_name(value) {
                    Ok(mode) => Some(readback_mode_label(mode)),
                    Err(error) => return invalid_recorded_value(value, &error),
                }
            }
            ConfigurationStateMetadataKey::CurrentOrigin
            | ConfigurationStateMetadataKey::AppliedOrigin => {
                match wire::ValueOrigin::parse_recorded_metadata_name(value) {
                    Ok(origin) => Some(value_origin_label(origin)),
                    Err(error) => return invalid_recorded_value(value, &error),
                }
            }
            ConfigurationStateMetadataKey::RecordingPhase => {
                match wire::RecordingPhase::parse_recorded_metadata_name(value) {
                    Ok(phase) => Some(recording_phase_label(phase)),
                    Err(error) => return invalid_recorded_value(value, &error),
                }
            }
            ConfigurationStateMetadataKey::SensorConfigurationPolicy => {
                match wire::SensorConfigurationPolicy::parse_recorded_metadata_name(value) {
                    Ok(policy) => Some(sensor_policy_label(policy)),
                    Err(error) => return invalid_recorded_value(value, &error),
                }
            }
            ConfigurationStateMetadataKey::SessionGeneration
            | ConfigurationStateMetadataKey::RequestId
            | ConfigurationStateMetadataKey::AcknowledgedRequestId => None,
        };
        if let Some(found_label) = label {
            return found_label.into();
        }
    }
    if key == "hot_pixel_baseline_status" {
        match wire::HotPixelBaselineStatus::parse_recorded_metadata_name(value) {
            Ok(status) => return hot_pixel_baseline_status_label(status).into(),
            Err(error) => return invalid_recorded_value(value, &error),
        }
    }
    human_value(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rune_app::recording_context::evidence::NoticeCategory;
    use capture_protocol_core::configuration::{ConfigurationState, DeviceSensorConfiguration};
    use native_stream_types::recording_context::{ContextValue, RecordingContext};
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    fn inspection() -> RecordingInspection {
        RecordingInspection {
            path: PathBuf::from("fixture.mcap"),
            recording_context: None,
            configuration_metadata: None,
            bench_metadata: None,
            configuration_state_packet: None,
            device_capabilities_packet: None,
            completion: CompletionClassification::LegacyUnknown,
            completion_description: "legacy_unknown".into(),
            event_count: 6,
            trigger_count: 4,
            source_sha256: "a".repeat(64),
            notices: vec!["Configuration packet unavailable".into()],
        }
    }

    #[test]
    fn provenance_presentation_keeps_legacy_declarations_separate_from_missing_context()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut source = inspection();
        source.bench_metadata = Some(BTreeMap::from([
            ("research_trial".into(), "True".into()),
            ("loading_mode".into(), "pressure".into()),
        ]));
        let view = present_provenance(source)?;
        assert!(view.context.is_none());
        assert!(view.configuration.is_none());
        assert_eq!(
            view.validation.completion,
            Some(CompletionEvidence::LegacyUnknown)
        );
        assert_eq!(view.validation.event_count, Some(6));
        assert_eq!(view.validation.trigger_count, Some(4));
        assert!(
            view.notices
                .contains(&ProvenanceNotice::legacy("Loading mode", "Pressure"))
        );
        assert!(
            view.notices
                .contains(&ProvenanceNotice::legacy("Research trial", "Yes"))
        );
        assert!(view.notices.iter().any(|notice| {
            notice.category == NoticeCategory::Inspection
                && notice.text == "Configuration packet unavailable"
        }));
        assert!(
            !view
                .notices
                .iter()
                .any(|notice| notice.label == "Inspection detail")
        );
        Ok(())
    }

    #[test]
    fn provenance_presentation_retains_context_and_rejects_invalid_configuration_packets()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut source = inspection();
        let context = RecordingContext {
            skin_sample: ContextValue::Known("sample α".into()),
            contact_force: ContextValue::NotApplicable,
            ..Default::default()
        };
        source.recording_context = Some(context.clone());
        source.configuration_state_packet = Some(vec![0; 16]);
        let error = present_provenance(source)
            .err()
            .ok_or("invalid configuration packet must fail")?;
        assert!(matches!(
            &error,
            RecordingProvenanceError::Configuration { .. }
        ));
        assert!(
            error
                .to_string()
                .contains("Recorded configuration is invalid")
        );
        assert!(std::error::Error::source(&error).is_some());
        let mut capability_source = inspection();
        capability_source.device_capabilities_packet = Some(vec![0; 16]);
        let capability_error = present_provenance(capability_source)
            .err()
            .ok_or("invalid capability packet must fail")?;
        assert!(matches!(
            &capability_error,
            RecordingProvenanceError::Capabilities { .. }
        ));
        assert!(
            capability_error
                .to_string()
                .contains("Recorded device capabilities are invalid")
        );
        assert!(std::error::Error::source(&capability_error).is_some());
        Ok(())
    }

    #[test]
    fn provenance_decodes_recorded_configuration_without_promoting_shadow_to_readback()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut requested = DeviceSensorConfiguration::default();
        requested.biases.diff_on = 77;
        let mut current = requested.clone();
        current.biases.diff_on = 66;
        let expected = ConfigurationState {
            session_generation: 4,
            request_id: 5,
            acknowledged_request_id: 3,
            requested,
            current: Some(current),
            current_origin: wire::ValueOrigin::ApplicationShadow,
            applied: None,
            applied_origin: wire::ValueOrigin::Unknown,
            apply_status: wire::ApplyStatus::DriverCallReturned,
            readback_mode: wire::ReadbackMode::Unavailable,
            transport: configuration::TransportOptions::default(),
            visualization: configuration::VisualizationSettings::default(),
            recording: configuration::RecordingState {
                session_generation: 4,
                ..Default::default()
            },
            error: None,
        };
        let capabilities = configuration::evk4_device_capabilities("0.17.0", None)?;
        let mut source = inspection();
        source.configuration_state_packet =
            Some(configuration::encode_configuration_state(&expected)?);
        source.device_capabilities_packet =
            Some(configuration::encode_device_capabilities(&capabilities)?);
        let presented = present_provenance(source)?;
        assert_eq!(presented.configuration, Some(expected));
        assert!(presented.context.is_none());
        let recorded = presented
            .validation
            .capabilities
            .ok_or("recorded capabilities")?;
        assert_eq!(recorded.driver_version, "0.17.0");
        assert_eq!(recorded.width, 1280);
        assert_eq!(recorded.height, 720);
        Ok(())
    }

    #[test]
    fn provenance_presentation_parses_canonical_metadata_enum_wire_names_and_legacy_unknown()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut source = inspection();
        source.configuration_metadata = Some(BTreeMap::from([
            (
                "configuration_apply_status".into(),
                "APPLIED_UNVERIFIED".into(),
            ),
            (
                "configuration_current_origin".into(),
                "APPLICATION_SHADOW".into(),
            ),
            (
                "configuration_applied_origin".into(),
                "APPLICATION_SHADOW".into(),
            ),
            (
                "configuration_readback_mode".into(),
                "APPLICATION_SHADOW".into(),
            ),
            ("configuration_recording_phase".into(), "FLUSHING".into()),
            (
                "configuration_sensor_policy".into(),
                "FREEZE_DURING_RECORDING".into(),
            ),
            ("hot_pixel_baseline_status".into(), "COMPLETED".into()),
            (
                "configuration_state_missing_reason".into(),
                "not_declared".into(),
            ),
            ("configuration_state_status".into(), "legacy_unknown".into()),
            ("device_capabilities_status".into(), "unavailable".into()),
        ]));
        let presented = present_provenance(source)?;
        let configuration_notices = presented
            .notices
            .iter()
            .filter(|notice| notice.category == NoticeCategory::Configuration)
            .collect::<Vec<_>>();
        for (label, text) in [
            ("Apply status", "Applied, not verified"),
            ("Current value origin", "Application shadow"),
            ("Applied value origin", "Application shadow"),
            ("Readback mode", "Application shadow"),
            ("Recording phase", "Flushing"),
            ("Sensor configuration policy", "Frozen while recording"),
            ("Hot pixel baseline status", "Completed"),
            ("Why configuration state is absent", "Not declared"),
            ("Configuration state", "Legacy unknown"),
            ("Device capabilities", "Not recorded"),
        ] {
            assert!(
                configuration_notices
                    .iter()
                    .any(|notice| notice.label == label && notice.text == text),
                "missing {label} => {text} in {configuration_notices:?}"
            );
        }
        assert!(!configuration_notices.iter().any(|notice| {
            notice.text.contains("APPLIED_UNVERIFIED")
                || notice.text.contains("APPLICATION_SHADOW")
                || notice.text.contains("FREEZE_DURING_RECORDING")
                || notice.text.contains("FLUSHING")
                || notice.text.contains("COMPLETED")
                || notice.text.contains("legacy_unknown")
        }));
        Ok(())
    }

    #[test]
    fn dropping_inspection_owner_cancels_the_background_scan()
    -> Result<(), Box<dyn std::error::Error>> {
        let cancellation = InspectionCancellation::default();
        let token = cancellation.token();
        assert!(!token.load(Ordering::Acquire));
        drop(cancellation);
        assert!(token.load(Ordering::Acquire));
        let error = load_provenance(Path::new("missing.mcap"), &token)
            .err()
            .ok_or("cancelled inspection must fail")?;
        assert!(matches!(&error, RecordingProvenanceError::Cancelled { .. }));
        assert!(error.to_string().contains("cancelled"));
        assert!(std::error::Error::source(&error).is_some());
        let not_mcap = load_provenance(Path::new("recording.txt"), &AtomicBool::new(false))
            .err()
            .ok_or("non-mcap extension must fail")?;
        assert!(matches!(not_mcap, RecordingProvenanceError::NotMcap));
        Ok(())
    }
}
