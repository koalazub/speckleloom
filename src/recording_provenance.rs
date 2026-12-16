use crate::{
    capture_protocol::configuration,
    recording_context_ui::{
        CompletionEvidence, ProvenanceNotice, RecordingProvenance, ValidationEvidence,
    },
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

pub fn load(path: &Path, cancelled: &AtomicBool) -> Result<RecordingProvenance, String> {
    if !path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mcap"))
    {
        return Err("Choose an MCAP recording to inspect its provenance.".into());
    }
    let inspection = prophesee_events::provenance::inspect(path, cancelled)
        .map_err(|error| error.to_string())?;
    present(inspection)
}

fn present(inspection: RecordingInspection) -> Result<RecordingProvenance, String> {
    let configuration = inspection
        .configuration_state_packet
        .as_ref()
        .map(|packet| {
            configuration::decode_configuration_state(packet, None, None, None)
                .map_err(|error| format!("Recorded configuration is invalid: {error}"))
        })
        .transpose()?;
    let capabilities = inspection
        .device_capabilities_packet
        .as_ref()
        .map(|packet| {
            configuration::decode_device_capabilities(packet)
                .map_err(|error| format!("Recorded device capabilities are invalid: {error}"))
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
        "NotRequested" => "No request".into(),
        "Pending" => "Request pending".into(),
        "Rejected" => "Rejected".into(),
        "Submitted" => "Submitted".into(),
        "DriverCallReturned" => "Driver call returned".into(),
        "AppliedUnverified" => "Applied, not verified".into(),
        "VerifiedReadback" => "Verified by device readback".into(),
        "DriverDefault" => "Driver default".into(),
        "ApplicationRequest" => "Application request".into(),
        "DeviceReadback" => "Device readback".into(),
        "ApplicationShadow" => "Application shadow".into(),
        "FreezeDuringRecording" => "Frozen while recording".into(),
        "ExplicitOverrideRequired" => "Explicit override required".into(),
        _ => human_words(value),
    }
}

fn configuration_metadata_label(key: &str) -> String {
    match key {
        "configuration_state_status" => "Configuration state",
        "configuration_state_sha256" => "Configuration state SHA-256",
        "configuration_state_missing_reason" => "Why configuration state is absent",
        "configuration_acknowledged_application_status" => "Acknowledged application",
        "configuration_session_generation" => "Session generation",
        "configuration_request_id" => "Request ID",
        "configuration_apply_status" => "Apply status",
        "configuration_acknowledged_request_id" => "Acknowledged request ID",
        "configuration_readback_mode" => "Readback mode",
        "configuration_current_origin" => "Current value origin",
        "configuration_applied_origin" => "Applied value origin",
        "configuration_recording_phase" => "Recording phase",
        "configuration_sensor_policy" => "Sensor configuration policy",
        "device_capabilities_status" => "Device capabilities",
        "device_capabilities_sha256" => "Device capabilities SHA-256",
        "device_capabilities_missing_reason" => "Why capabilities are absent",
        _ => return human_words(key),
    }
    .into()
}

fn configuration_metadata_value(key: &str, value: &str) -> String {
    if matches!(
        value,
        "available" | "unavailable" | "not_applicable" | "not_available_at_recording_start"
    ) {
        human_value(value)
    } else if key.ends_with("_sha256") {
        value.to_string()
    } else {
        human_value(value)
    }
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
        let view = present(source).unwrap();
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
        assert_eq!(present(source.clone()).unwrap().context, Some(context));
        source.configuration_state_packet = Some(vec![0; 16]);
        assert!(
            present(source)
                .unwrap_err()
                .contains("Recorded configuration is invalid")
        );
        let mut source = inspection();
        source.device_capabilities_packet = Some(vec![0; 16]);
        assert!(
            present(source)
                .unwrap_err()
                .contains("Recorded device capabilities are invalid")
        );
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
        let capabilities = configuration::evk4_device_capabilities("0.17.0", None).unwrap();
        let mut source = inspection();
        source.configuration_state_packet =
            Some(configuration::encode_configuration_state(&expected).unwrap());
        source.device_capabilities_packet =
            Some(configuration::encode_device_capabilities(&capabilities).unwrap());
        let presented = present(source).unwrap();
        assert_eq!(presented.configuration, Some(expected));
        assert!(presented.context.is_none());
        let recorded = presented.validation.capabilities.unwrap();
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
        let view = present(source).unwrap();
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
    fn dropping_inspection_owner_cancels_the_background_scan() {
        let cancellation = InspectionCancellation::default();
        let token = cancellation.token();
        assert!(!token.load(Ordering::Acquire));
        drop(cancellation);
        assert!(token.load(Ordering::Acquire));
        assert!(
            load(Path::new("missing.mcap"), &token)
                .unwrap_err()
                .contains("cancelled")
        );
    }
}
