use crate::{
    capture_protocol::{configuration, wire},
    recording_context_ui::{
        CompletionEvidence, ProvenanceNotice, RecordingProvenance, ValidationEvidence,
    },
};
use native_stream_types::recording_provenance::{
    ConfigurationStateMetadataKey, ProvenanceStatus, RecordingProvenanceKey, SnapshotMissingReason,
};
use prophesee_events::provenance::{CompletionClassification, RecordingInspection};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Default)]
pub struct InspectionCancellation(Arc<AtomicBool>);

impl InspectionCancellation {
    pub fn token(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.0)
    }
}

impl Drop for InspectionCancellation {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

#[derive(Debug)]
pub enum RecordingProvenanceError {
    NotMcap,
    Inspect {
        source: prophesee_events::provenance::ProvenanceError,
    },
    Configuration {
        source: configuration::ConfigurationError,
    },
    Capabilities {
        source: configuration::ConfigurationError,
    },
}

impl std::fmt::Display for RecordingProvenanceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotMcap => {
                formatter.write_str("Choose an MCAP recording to inspect its provenance.")
            }
            Self::Inspect { source } => write!(formatter, "{source}"),
            Self::Configuration { source } => {
                write!(formatter, "Recorded configuration is invalid: {source}")
            }
            Self::Capabilities { source } => {
                write!(
                    formatter,
                    "Recorded device capabilities are invalid: {source}"
                )
            }
        }
    }
}

impl std::error::Error for RecordingProvenanceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Inspect { source } => Some(source),
            Self::Configuration { source } | Self::Capabilities { source } => Some(source),
            Self::NotMcap => None,
        }
    }
}

pub fn load(
    path: &Path,
    cancelled: &AtomicBool,
) -> Result<RecordingProvenance, RecordingProvenanceError> {
    if !path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mcap"))
    {
        return Err(RecordingProvenanceError::NotMcap);
    }
    let inspection = prophesee_events::provenance::inspect(path, cancelled)
        .map_err(|source| RecordingProvenanceError::Inspect { source })?;
    present(inspection)
}

fn present(
    inspection: RecordingInspection,
) -> Result<RecordingProvenance, RecordingProvenanceError> {
    let configuration = inspection
        .configuration_state_packet
        .as_ref()
        .map(|packet| {
            configuration::decode_configuration_state(packet, None, None, None)
                .map_err(|source| RecordingProvenanceError::Configuration { source })
        })
        .transpose()?;
    let capabilities = inspection
        .device_capabilities_packet
        .as_ref()
        .map(|packet| {
            configuration::decode_device_capabilities(packet)
                .map_err(|source| RecordingProvenanceError::Capabilities { source })
        })
        .transpose()?;
    let validation = ValidationEvidence {
        completion: Some(match inspection.completion {
            CompletionClassification::Verified => CompletionEvidence::Verified,
            CompletionClassification::LegacyUnknown => CompletionEvidence::LegacyUnknown,
        }),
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
    notices.extend(
        inspection
            .notices
            .into_iter()
            .map(ProvenanceNotice::inspection),
    );
    Ok(RecordingProvenance {
        path: inspection.path,
        context: inspection.recording_context,
        configuration,
        validation,
        notices,
    })
}

fn human_words(value: &str) -> String {
    let mut words = value
        .split('_')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if let Some(first) = words.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    words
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

fn configuration_metadata_label(key: &str) -> String {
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
        if let Some(label) = label {
            return label.into();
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

fn configuration_metadata_value(key: &str, value: &str) -> String {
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
                if let Ok(status) = ProvenanceStatus::parse(value) {
                    return provenance_status_label(status).into();
                }
            }
            RecordingProvenanceKey::ConfigurationStateMissingReason
            | RecordingProvenanceKey::DeviceCapabilitiesMissingReason => {
                if let Ok(reason) = SnapshotMissingReason::parse(value) {
                    return snapshot_missing_reason_label(reason).into();
                }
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
                    Err(error) => {
                        eprintln!("recorded apply status {value} is invalid: {error}");
                        None
                    }
                }
            }
            ConfigurationStateMetadataKey::ReadbackMode => {
                match wire::ReadbackMode::parse_recorded_metadata_name(value) {
                    Ok(mode) => Some(readback_mode_label(mode)),
                    Err(error) => {
                        eprintln!("recorded readback mode {value} is invalid: {error}");
                        None
                    }
                }
            }
            ConfigurationStateMetadataKey::CurrentOrigin
            | ConfigurationStateMetadataKey::AppliedOrigin => {
                match wire::ValueOrigin::parse_recorded_metadata_name(value) {
                    Ok(origin) => Some(value_origin_label(origin)),
                    Err(error) => {
                        eprintln!("recorded value origin {value} is invalid: {error}");
                        None
                    }
                }
            }
            ConfigurationStateMetadataKey::RecordingPhase => {
                match wire::RecordingPhase::parse_recorded_metadata_name(value) {
                    Ok(phase) => Some(recording_phase_label(phase)),
                    Err(error) => {
                        eprintln!("recorded recording phase {value} is invalid: {error}");
                        None
                    }
                }
            }
            ConfigurationStateMetadataKey::SensorConfigurationPolicy => {
                match wire::SensorConfigurationPolicy::parse_recorded_metadata_name(value) {
                    Ok(policy) => Some(sensor_policy_label(policy)),
                    Err(error) => {
                        eprintln!("recorded sensor policy {value} is invalid: {error}");
                        None
                    }
                }
            }
            ConfigurationStateMetadataKey::SessionGeneration
            | ConfigurationStateMetadataKey::RequestId
            | ConfigurationStateMetadataKey::AcknowledgedRequestId => None,
        };
        if let Some(label) = label {
            return label.into();
        }
    }
    if key == "hot_pixel_baseline_status"
        && let Ok(status) = wire::HotPixelBaselineStatus::parse_recorded_metadata_name(value)
    {
        return hot_pixel_baseline_status_label(status).into();
    }
    human_value(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording_context_ui::NoticeCategory;
    use native_stream_types::recording_context::{ContextValue, RecordingContext};
    use std::{collections::BTreeMap, path::PathBuf};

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
    fn provenance_presentation_keeps_legacy_declarations_separate_from_missing_context() {
        let mut source = inspection();
        source.bench_metadata = Some(BTreeMap::from([
            ("research_trial".into(), "True".into()),
            ("loading_mode".into(), "pressure".into()),
        ]));
        let view = present(source).expect("recording provenance test operation");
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
    }

    #[test]
    fn provenance_presentation_retains_context_and_rejects_invalid_configuration_packets() {
        let mut source = inspection();
        let context = RecordingContext {
            skin_sample: ContextValue::Known("sample α".into()),
            contact_force: ContextValue::NotApplicable,
            ..Default::default()
        };
        source.recording_context = Some(context.clone());
        assert_eq!(
            present(source.clone())
                .expect("recording provenance test operation")
                .context,
            Some(context)
        );
        source.configuration_state_packet = Some(vec![0; 16]);
        let error = present(source).expect_err("invalid configuration packet must fail");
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
        let mut source = inspection();
        source.device_capabilities_packet = Some(vec![0; 16]);
        let error = present(source).expect_err("invalid capability packet must fail");
        assert!(matches!(
            &error,
            RecordingProvenanceError::Capabilities { .. }
        ));
        assert!(
            error
                .to_string()
                .contains("Recorded device capabilities are invalid")
        );
        assert!(std::error::Error::source(&error).is_some());
    }

    #[test]
    fn provenance_decodes_recorded_configuration_without_promoting_shadow_to_readback() {
        use crate::capture_protocol::wire;
        let mut requested = configuration::DeviceSensorConfiguration::default();
        requested.biases.diff_on = 77;
        let mut current = requested.clone();
        current.biases.diff_on = 66;
        let expected = configuration::ConfigurationState {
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
        let capabilities = configuration::evk4_device_capabilities("0.17.0", None)
            .expect("recording provenance test operation");
        let mut source = inspection();
        source.configuration_state_packet = Some(
            configuration::encode_configuration_state(&expected)
                .expect("recording provenance test operation"),
        );
        source.device_capabilities_packet = Some(
            configuration::encode_device_capabilities(&capabilities)
                .expect("recording provenance test operation"),
        );
        let presented = present(source).expect("recording provenance test operation");
        assert_eq!(presented.configuration, Some(expected));
        assert!(presented.context.is_none());
        let recorded = presented
            .validation
            .capabilities
            .expect("recording provenance test operation");
        assert_eq!(recorded.driver_version, "0.17.0");
        assert_eq!(recorded.width, 1280);
        assert_eq!(recorded.height, 720);
    }

    #[test]
    fn provenance_presentation_replaces_recorded_enum_names_with_operator_labels() {
        let mut source = inspection();
        source.configuration_metadata = Some(BTreeMap::from([
            (
                "configuration_apply_status".into(),
                "AppliedUnverified".into(),
            ),
            (
                "configuration_current_origin".into(),
                "ApplicationShadow".into(),
            ),
            (
                "configuration_readback_mode".into(),
                "ApplicationShadow".into(),
            ),
            (
                "configuration_sensor_policy".into(),
                "FreezeDuringRecording".into(),
            ),
            ("configuration_state_sha256".into(), "b".repeat(64)),
            ("device_capabilities_status".into(), "unavailable".into()),
        ]));
        let view = present(source).expect("recording provenance test operation");
        let configuration = view
            .notices
            .iter()
            .filter(|notice| notice.category == NoticeCategory::Configuration)
            .collect::<Vec<_>>();
        assert!(configuration.iter().any(|notice| {
            notice.label == "Apply status" && notice.text == "Applied, not verified"
        }));
        assert!(configuration.iter().any(|notice| {
            notice.label == "Current value origin" && notice.text == "Application shadow"
        }));
        assert!(configuration.iter().any(|notice| {
            notice.label == "Readback mode" && notice.text == "Application shadow"
        }));
        assert!(configuration.iter().any(|notice| {
            notice.label == "Sensor configuration policy" && notice.text == "Frozen while recording"
        }));
        assert!(configuration.iter().any(|notice| {
            notice.label == "Device capabilities" && notice.text == "Not recorded"
        }));
        assert!(!configuration.iter().any(|notice| {
            notice.text.contains("AppliedUnverified")
                || notice.text.contains("ApplicationShadow")
                || notice.text.contains("FreezeDuringRecording")
        }));
    }

    #[test]
    fn provenance_presentation_parses_canonical_metadata_enum_wire_names() {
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
        ]));
        let view = present(source).expect("recording provenance test operation");
        let configuration = view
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
        ] {
            assert!(
                configuration
                    .iter()
                    .any(|notice| notice.label == label && notice.text == text),
                "missing {label} => {text} in {configuration:?}"
            );
        }
        assert!(!configuration.iter().any(|notice| {
            notice.text.contains("APPLIED_UNVERIFIED")
                || notice.text.contains("APPLICATION_SHADOW")
                || notice.text.contains("FREEZE_DURING_RECORDING")
                || notice.text.contains("FLUSHING")
                || notice.text.contains("COMPLETED")
        }));
    }

    #[test]
    fn dropping_inspection_owner_cancels_the_background_scan() {
        let cancellation = InspectionCancellation::default();
        let token = cancellation.token();
        assert!(!token.load(Ordering::Acquire));
        drop(cancellation);
        assert!(token.load(Ordering::Acquire));
        let error =
            load(Path::new("missing.mcap"), &token).expect_err("cancelled inspection must fail");
        assert!(matches!(&error, RecordingProvenanceError::Inspect { .. }));
        assert!(error.to_string().contains("cancelled"));
        assert!(std::error::Error::source(&error).is_some());
    }
}
