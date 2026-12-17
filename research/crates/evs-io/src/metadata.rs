use crate::TrialIoError;
use capture_protocol_core::{
    DeviceDescriptor, Source, decode_device_descriptor, decode_envelope, encode_session_finished,
    encode_session_ready, wire,
};
use evs_schema::{
    EvtFormat, LoadingMode, ReferenceChannel, RigConfig, SCHEMA_VERSION, SensorConfig,
    SensorGeometry, SourceKind, TrialMeta,
};
use native_stream_types::recording_context::{
    ContextQuantity, ContextValue, LoadingMode as NativeLoadingMode, RecordingContext,
    RecordingIntent,
};
use std::collections::BTreeMap;

pub(crate) const BENCH_METADATA_NAME: &str = "bench";
pub(crate) const CONTEXT_METADATA_NAME: &str =
    native_stream_types::recording_context::CONTEXT_METADATA_NAME;
pub(crate) const CONFIGURATION_METADATA_NAME: &str = "recording_configuration";
pub(crate) const RUN_STATS_METADATA_NAME: &str = "run_stats";
pub(crate) const DEVICE_ATTACHMENT_NAME: &str = "device.pcapmsg";
pub(crate) const COMPLETION_ATTACHMENT_NAME: &str = "completion.pcapmsg";
pub(crate) const CONFIGURATION_STATE_ATTACHMENT_NAME: &str = "configuration-state.pcapmsg";
pub(crate) const DEVICE_CAPABILITIES_ATTACHMENT_NAME: &str = "device-capabilities.pcapmsg";
pub(crate) const FLATBUFFERS_MEDIA_TYPE: &str = "application/x-flatbuffers";

const MAX_BENCH_FIELDS: usize = 64;
const MAX_BENCH_TEXT_BYTES: usize = 4096;
const MAX_BENCH_BYTES: usize = 128 * 1024;
const MAX_CONFIGURATION_FIELDS: usize = 32;
const MAX_CONFIGURATION_TEXT_BYTES: usize = 4096;
const MAX_CONFIGURATION_BYTES: usize = 256 * 1024;

const RESEARCH_SOURCE_KEY: &str = "research_source";
const RESEARCH_RIG_KEY: &str = "research_rig";
const RESEARCH_DENSE_REFERENCE_KEY: &str = "research_dense_reference";
const EVT_FORMAT_KEY: &str = "evt_format";
const SOFTWARE_KEY: &str = "software";
const NOTES_KEY: &str = "notes";

pub(crate) struct DeviceIdentity {
    pub(crate) name: String,
    pub(crate) serial: String,
    pub(crate) geometry: SensorGeometry,
}

pub(crate) fn trial_geometry(meta: &TrialMeta) -> SensorGeometry {
    meta.sensor
        .as_ref()
        .and_then(|sensor| sensor.geometry)
        .unwrap_or(SensorGeometry::EVK4)
}

fn validate_bounded_metadata(
    name: &str,
    metadata: &BTreeMap<String, String>,
    max_fields: usize,
    max_text_bytes: usize,
    max_bytes: usize,
) -> Result<(), TrialIoError> {
    if metadata.len() > max_fields {
        return Err(TrialIoError::InvalidMeta(format!(
            "{name} metadata has {} fields, maximum is {max_fields}",
            metadata.len()
        )));
    }
    let mut total = name.len();
    for (key, value) in metadata {
        if key.is_empty() || key.len() > max_text_bytes || value.len() > max_text_bytes {
            return Err(TrialIoError::InvalidMeta(format!(
                "{name} metadata field exceeds {max_text_bytes} bytes or has an empty key"
            )));
        }
        total = total.saturating_add(key.len()).saturating_add(value.len());
    }
    if total > max_bytes {
        return Err(TrialIoError::InvalidMeta(format!(
            "{name} metadata exceeds {max_bytes} bytes"
        )));
    }
    Ok(())
}

pub(crate) fn validate_bench(metadata: &BTreeMap<String, String>) -> Result<(), TrialIoError> {
    validate_bounded_metadata(
        BENCH_METADATA_NAME,
        metadata,
        MAX_BENCH_FIELDS,
        MAX_BENCH_TEXT_BYTES,
        MAX_BENCH_BYTES,
    )
}

pub(crate) fn validate_configuration(
    metadata: &BTreeMap<String, String>,
) -> Result<(), TrialIoError> {
    validate_bounded_metadata(
        CONFIGURATION_METADATA_NAME,
        metadata,
        MAX_CONFIGURATION_FIELDS,
        MAX_CONFIGURATION_TEXT_BYTES,
        MAX_CONFIGURATION_BYTES,
    )
}

fn source_kind_name(source: &SourceKind) -> &str {
    match source {
        SourceKind::Synthetic { .. } => "synthetic",
        SourceKind::Camera { .. } | SourceKind::RawFile { .. } => "camera",
        SourceKind::Native { source_kind } => {
            if source_kind == "synthetic" {
                "synthetic"
            } else {
                "camera"
            }
        }
    }
}

pub(crate) fn bench_metadata(
    meta: &TrialMeta,
    geometry: SensorGeometry,
) -> Result<BTreeMap<String, String>, TrialIoError> {
    let sensor = meta.sensor.as_ref();
    let mut bench = BTreeMap::new();
    bench.insert("schema_version".into(), meta.schema_version.to_string());
    bench.insert("capture_id".into(), meta.trial_id.clone());
    bench.insert("started_at_utc".into(), meta.started_at_utc.clone());
    bench.insert("source_kind".into(), source_kind_name(&meta.source).into());
    bench.insert("sensor_width".into(), geometry.width.to_string());
    bench.insert("sensor_height".into(), geometry.height.to_string());
    bench.insert("sensor_time_unit".into(), "microseconds".into());
    bench.insert("sensor_time_domain".into(), "sensor_clock".into());
    bench.insert("research_trial".into(), "False".into());
    bench.insert("calibration".into(), "unknown".into());
    bench.insert(
        "skin_sample".into(),
        meta.skin_sample
            .clone()
            .unwrap_or_else(|| "unknown".to_owned()),
    );
    bench.insert(
        "loading_mode".into(),
        match &meta.loading_mode {
            Some(LoadingMode::Pressure) => "pressure".to_owned(),
            Some(LoadingMode::Shear) => "shear".to_owned(),
            Some(LoadingMode::Custom(value)) => value.clone(),
            None => "unknown".to_owned(),
        },
    );
    bench.insert(
        "drift_rate_setting".into(),
        meta.drift_rate_setting
            .clone()
            .unwrap_or_else(|| "unknown".to_owned()),
    );
    bench.insert(
        "contact_force_setting".into(),
        meta.contact_force_setting
            .clone()
            .unwrap_or_else(|| "unknown".to_owned()),
    );
    bench.insert(
        "contact_timing_setting".into(),
        meta.contact_timing_setting
            .clone()
            .unwrap_or_else(|| "unknown".to_owned()),
    );
    bench.insert(
        "contrast_threshold_setting".into(),
        sensor
            .and_then(|sensor| sensor.contrast_threshold_setting_verbatim.clone())
            .unwrap_or_else(|| "unknown".to_owned()),
    );
    bench.insert(
        "biases".into(),
        sensor
            .and_then(|sensor| sensor.biases_verbatim.clone())
            .unwrap_or_else(|| "unknown".to_owned()),
    );
    bench.insert(
        RESEARCH_DENSE_REFERENCE_KEY.into(),
        meta.dense_reference.to_string(),
    );
    bench.insert(
        RESEARCH_SOURCE_KEY.into(),
        serde_json::to_string(&meta.source)?,
    );
    bench.insert(RESEARCH_RIG_KEY.into(), serde_json::to_string(&meta.rig)?);
    bench.insert(SOFTWARE_KEY.into(), meta.software.clone());
    if let Some(evt_format) = sensor.and_then(|sensor| sensor.evt_format) {
        bench.insert(EVT_FORMAT_KEY.into(), evt_format.as_str().into());
    }
    if let Some(notes) = &meta.notes {
        bench.insert(NOTES_KEY.into(), notes.clone());
    }
    validate_bench(&bench)?;
    Ok(bench)
}

pub(crate) fn recording_context_metadata(
    meta: &TrialMeta,
) -> Result<BTreeMap<String, String>, TrialIoError> {
    let loading_mode = match &meta.loading_mode {
        Some(LoadingMode::Pressure) => NativeLoadingMode::Pressure,
        Some(LoadingMode::Shear) => NativeLoadingMode::Shear,
        Some(LoadingMode::Custom(value)) => {
            NativeLoadingMode::parse(value).unwrap_or(NativeLoadingMode::Unknown)
        }
        None => NativeLoadingMode::Unknown,
    };
    let skin_sample = match &meta.skin_sample {
        Some(value) => ContextValue::Known(value.clone()),
        None => ContextValue::Unknown,
    };
    let reference_channel = ContextValue::Known(
        match meta.reference_channel {
            ReferenceChannel::ExternalTrigger => "external-trigger",
            ReferenceChannel::CorrelationProxy => "correlation-proxy",
            ReferenceChannel::DenseFrames => "dense-frames",
        }
        .to_owned(),
    );
    let rig_identity = match meta.rig.fields.get("rig_identity") {
        Some(value) => ContextValue::Known(value.clone()),
        None => ContextValue::Unknown,
    };
    let context = RecordingContext {
        intent: RecordingIntent::Bench,
        loading_mode,
        skin_sample,
        reference_channel,
        rig_identity,
        ..Default::default()
    };
    context
        .metadata()
        .map_err(|error| TrialIoError::InvalidMeta(error.to_string()))
}

pub(crate) fn device_attachment_payload(
    meta: &TrialMeta,
    geometry: SensorGeometry,
) -> Result<Vec<u8>, TrialIoError> {
    let sensor = meta.sensor.as_ref();
    let name = sensor
        .and_then(|sensor| sensor.name.clone())
        .unwrap_or_else(|| "speckle-rec".to_owned());
    let serial = sensor
        .and_then(|sensor| sensor.serial.clone())
        .unwrap_or_default();
    let source = match &meta.source {
        SourceKind::Synthetic { .. } => Source::Synthetic,
        SourceKind::RawFile { .. } => Source::Replay,
        SourceKind::Camera { .. } | SourceKind::Native { .. } => Source::Camera,
    };
    let descriptor = DeviceDescriptor {
        name,
        serial,
        width: u32::from(geometry.width),
        height: u32::from(geometry.height),
        error: None,
    };
    Ok(encode_session_ready(source, Some(&descriptor), 0)?)
}

pub(crate) fn completion_attachment_payload(
    events_total: u64,
    elapsed_seconds: f64,
) -> Result<Vec<u8>, TrialIoError> {
    Ok(encode_session_finished(
        events_total,
        elapsed_seconds,
        None,
    )?)
}

pub(crate) fn parse_device_attachment(data: &[u8]) -> Result<DeviceIdentity, TrialIoError> {
    let envelope = decode_envelope(data).map_err(|error| {
        TrialIoError::Mcap(format!(
            "invalid {DEVICE_ATTACHMENT_NAME} attachment: {error}"
        ))
    })?;
    if envelope.payload_type() != wire::Payload::SessionReady {
        return Err(TrialIoError::Mcap(format!(
            "MCAP {DEVICE_ATTACHMENT_NAME} payload is not SessionReady"
        )));
    }
    let ready = envelope.payload_as_session_ready().ok_or_else(|| {
        TrialIoError::Mcap(format!(
            "MCAP {DEVICE_ATTACHMENT_NAME} SessionReady payload is missing"
        ))
    })?;
    let device = ready.device().ok_or_else(|| {
        TrialIoError::Mcap(format!(
            "MCAP {DEVICE_ATTACHMENT_NAME} SessionReady has no device geometry"
        ))
    })?;
    let descriptor = decode_device_descriptor(device);
    if descriptor.width == 0
        || descriptor.height == 0
        || descriptor.width > u32::from(u16::MAX)
        || descriptor.height > u32::from(u16::MAX)
    {
        return Err(TrialIoError::Mcap(format!(
            "MCAP {DEVICE_ATTACHMENT_NAME} geometry {}x{} is outside uint16 bounds",
            descriptor.width, descriptor.height
        )));
    }
    let width = u16::try_from(descriptor.width)
        .map_err(|_| TrialIoError::Mcap(format!("invalid sensor width {}", descriptor.width)))?;
    let height = u16::try_from(descriptor.height)
        .map_err(|_| TrialIoError::Mcap(format!("invalid sensor height {}", descriptor.height)))?;
    Ok(DeviceIdentity {
        name: descriptor.name,
        serial: descriptor.serial,
        geometry: SensorGeometry { width, height },
    })
}

pub(crate) fn parse_completion_attachment(data: &[u8]) -> Result<u64, TrialIoError> {
    let envelope = decode_envelope(data).map_err(|error| {
        TrialIoError::Mcap(format!(
            "invalid {COMPLETION_ATTACHMENT_NAME} attachment: {error}"
        ))
    })?;
    if envelope.payload_type() != wire::Payload::SessionFinished {
        return Err(TrialIoError::Mcap(format!(
            "MCAP {COMPLETION_ATTACHMENT_NAME} payload is not SessionFinished"
        )));
    }
    let finished = envelope.payload_as_session_finished().ok_or_else(|| {
        TrialIoError::Mcap(format!(
            "MCAP {COMPLETION_ATTACHMENT_NAME} SessionFinished payload is missing"
        ))
    })?;
    let error = finished.error().unwrap_or("");
    if !error.is_empty() {
        return Err(TrialIoError::Mcap(format!(
            "MCAP {COMPLETION_ATTACHMENT_NAME} reports an incomplete recording: {error}"
        )));
    }
    let elapsed = finished.elapsed_seconds();
    if !elapsed.is_finite() || elapsed < 0.0 {
        return Err(TrialIoError::Mcap(format!(
            "MCAP {COMPLETION_ATTACHMENT_NAME} elapsed_seconds must be finite and nonnegative"
        )));
    }
    Ok(finished.total_events())
}

pub(crate) fn validate_flatbuffer_attachment(name: &str, data: &[u8]) -> Result<(), TrialIoError> {
    decode_envelope(data)
        .map_err(|error| TrialIoError::Mcap(format!("invalid MCAP {name} attachment: {error}")))?;
    Ok(())
}

fn required_field<'a>(
    map: &'a BTreeMap<String, String>,
    name: &str,
    key: &str,
) -> Result<&'a str, TrialIoError> {
    map.get(key)
        .map(String::as_str)
        .ok_or_else(|| TrialIoError::InvalidMeta(format!("{name} metadata is missing {key}")))
}

fn legacy_setting(map: &BTreeMap<String, String>, key: &str) -> Option<String> {
    map.get(key)
        .filter(|value| !matches!(value.as_str(), "" | "unknown" | "not_applicable"))
        .cloned()
}

fn declared_quantity_setting(quantity: &ContextQuantity) -> String {
    let value = format!("{:?}", quantity.value);
    let value = match value.split_once('e') {
        Some((mantissa, exponent)) => exponent.parse::<i32>().map_or_else(
            |_| value.clone(),
            |exponent| format!("{mantissa}e{exponent:+03}"),
        ),
        None => value,
    };
    format!("{value} {}", quantity.unit.as_str())
}

fn context_or_legacy_quantity_setting(
    context_value: Option<&ContextValue<ContextQuantity>>,
    bench: &BTreeMap<String, String>,
    key: &str,
) -> Option<String> {
    match context_value {
        Some(ContextValue::Known(quantity)) => Some(declared_quantity_setting(quantity)),
        Some(ContextValue::NotApplicable) => None,
        Some(ContextValue::Unknown) | None => legacy_setting(bench, key),
    }
}

fn parse_evt_format(value: &str) -> Result<EvtFormat, TrialIoError> {
    match value {
        "EVT2" => Ok(EvtFormat::Evt20),
        "EVT21" => Ok(EvtFormat::Evt21),
        "EVT3" => Ok(EvtFormat::Evt30),
        other => Err(TrialIoError::InvalidMeta(format!(
            "invalid evt_format metadata value {other:?}"
        ))),
    }
}

fn context_loading_mode(mode: NativeLoadingMode) -> Option<LoadingMode> {
    match mode {
        NativeLoadingMode::Unknown | NativeLoadingMode::NotApplicable => None,
        NativeLoadingMode::Pressure => Some(LoadingMode::Pressure),
        NativeLoadingMode::Shear => Some(LoadingMode::Shear),
        NativeLoadingMode::NoContact => Some(LoadingMode::Custom("no_contact".into())),
        NativeLoadingMode::Combined => Some(LoadingMode::Custom("combined".into())),
    }
}

fn bench_loading_mode(value: &str) -> Option<LoadingMode> {
    match value {
        "" | "unknown" | "not_applicable" => None,
        "pressure" => Some(LoadingMode::Pressure),
        "shear" => Some(LoadingMode::Shear),
        other => Some(LoadingMode::Custom(other.to_owned())),
    }
}

fn reference_channel_from_context(context: &RecordingContext) -> Option<ReferenceChannel> {
    let ContextValue::Known(value) = &context.reference_channel else {
        return None;
    };
    if value.starts_with("external-trigger") {
        Some(ReferenceChannel::ExternalTrigger)
    } else if value.starts_with("dense-frames") {
        Some(ReferenceChannel::DenseFrames)
    } else if value.starts_with("correlation-proxy") {
        Some(ReferenceChannel::CorrelationProxy)
    } else {
        None
    }
}

pub(crate) fn trial_meta_from_native(
    bench: &BTreeMap<String, String>,
    context: Option<&RecordingContext>,
    device: &DeviceIdentity,
) -> Result<TrialMeta, TrialIoError> {
    let capture_id = required_field(bench, BENCH_METADATA_NAME, "capture_id")?;
    let started_at_utc = required_field(bench, BENCH_METADATA_NAME, "started_at_utc")?;
    let mut meta = TrialMeta::new(capture_id, started_at_utc);
    if let Some(version) = bench.get("schema_version") {
        meta.schema_version = version.parse::<u32>().map_err(|_| {
            TrialIoError::InvalidMeta(format!("invalid bench schema_version {version:?}"))
        })?;
    } else {
        meta.schema_version = SCHEMA_VERSION;
    }
    if let Some(value) = bench.get(RESEARCH_DENSE_REFERENCE_KEY) {
        meta.dense_reference = value.parse::<bool>().map_err(|_| {
            TrialIoError::InvalidMeta(format!(
                "invalid {RESEARCH_DENSE_REFERENCE_KEY} metadata value {value:?}"
            ))
        })?;
    }
    if let Some(value) = legacy_setting(bench, "skin_sample") {
        meta.skin_sample = Some(value);
    }
    if let Some(value) = bench.get("loading_mode") {
        meta.loading_mode = bench_loading_mode(value);
    }
    if let Some(context) = context {
        if let Some(mode) = context_loading_mode(context.loading_mode) {
            meta.loading_mode = Some(mode);
        }
        if let ContextValue::Known(value) = &context.skin_sample {
            meta.skin_sample = Some(value.clone());
        }
        if let Some(reference_channel) = reference_channel_from_context(context) {
            meta.reference_channel = reference_channel;
        }
    }
    meta.drift_rate_setting = context_or_legacy_quantity_setting(
        context.map(|context| &context.drift_rate),
        bench,
        "drift_rate_setting",
    );
    meta.contact_force_setting = context_or_legacy_quantity_setting(
        context.map(|context| &context.contact_force),
        bench,
        "contact_force_setting",
    );
    meta.contact_timing_setting = context_or_legacy_quantity_setting(
        context.map(|context| &context.contact_timing),
        bench,
        "contact_timing_setting",
    );
    let mut rig = match bench.get(RESEARCH_RIG_KEY) {
        Some(rig) => serde_json::from_str::<RigConfig>(rig).map_err(|error| {
            TrialIoError::InvalidMeta(format!("invalid {RESEARCH_RIG_KEY} metadata: {error}"))
        })?,
        None => RigConfig::default(),
    };
    if let Some(context) = context {
        match &context.rig_identity {
            ContextValue::Known(value) => rig.set("rig_identity", value.clone()),
            ContextValue::NotApplicable => {
                rig.fields.remove("rig_identity");
            }
            ContextValue::Unknown => {}
        }
    }
    meta.rig = rig;
    if let Some(source) = bench.get(RESEARCH_SOURCE_KEY) {
        meta.source = serde_json::from_str::<SourceKind>(source).map_err(|error| {
            TrialIoError::InvalidMeta(format!("invalid {RESEARCH_SOURCE_KEY} metadata: {error}"))
        })?;
    } else {
        let source_kind = bench
            .get("source_kind")
            .map(String::as_str)
            .unwrap_or("camera");
        meta.source = match source_kind {
            "camera" => SourceKind::Camera {
                device: if device.name.is_empty() {
                    "unknown".to_owned()
                } else {
                    device.name.clone()
                },
            },
            other => SourceKind::Native {
                source_kind: other.to_owned(),
            },
        };
    }
    if let Some(software) = bench.get(SOFTWARE_KEY) {
        meta.software = software.clone();
    }
    meta.notes = legacy_setting(bench, NOTES_KEY);
    let evt_format = match bench.get(EVT_FORMAT_KEY) {
        Some(value) => Some(parse_evt_format(value)?),
        None => None,
    };
    meta.sensor = Some(SensorConfig {
        name: (!device.name.is_empty()).then(|| device.name.clone()),
        serial: (!device.serial.is_empty()).then(|| device.serial.clone()),
        geometry: Some(device.geometry),
        evt_format,
        contrast_threshold_setting_verbatim: legacy_setting(bench, "contrast_threshold_setting"),
        biases_verbatim: legacy_setting(bench, "biases"),
    });
    meta.validate()
        .map_err(|error| TrialIoError::InvalidMeta(error.to_string()))?;
    Ok(meta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use native_stream_types::recording_context::ContextUnit;

    fn device() -> DeviceIdentity {
        DeviceIdentity {
            name: "fixture-camera".into(),
            serial: "fixture-serial".into(),
            geometry: SensorGeometry {
                width: 64,
                height: 48,
            },
        }
    }

    fn bench_with_legacy_fields() -> BTreeMap<String, String> {
        let mut rig = RigConfig::default();
        rig.set("rig_identity", "legacy-rig");
        rig.set("mount", "left");
        BTreeMap::from([
            ("capture_id".into(), "fixture".into()),
            ("started_at_utc".into(), "2026-12-16T00:00:00Z".into()),
            ("source_kind".into(), "camera".into()),
            ("drift_rate_setting".into(), "legacy drift".into()),
            ("contact_force_setting".into(), "legacy force".into()),
            ("contact_timing_setting".into(), "legacy timing".into()),
            (
                RESEARCH_RIG_KEY.into(),
                serde_json::to_string(&rig).unwrap(),
            ),
        ])
    }

    #[test]
    fn typed_context_quantities_and_rig_identity_override_legacy_bench_fields() {
        let context = RecordingContext {
            drift_rate: ContextValue::Known(ContextQuantity {
                value: 1.5,
                unit: ContextUnit::MillimetersPerSecond,
            }),
            contact_force: ContextValue::Known(ContextQuantity {
                value: 2.5,
                unit: ContextUnit::RawCounts,
            }),
            contact_timing: ContextValue::Known(ContextQuantity {
                value: 10.0,
                unit: ContextUnit::Milliseconds,
            }),
            rig_identity: ContextValue::Known("context-rig".into()),
            ..Default::default()
        };
        let meta = trial_meta_from_native(&bench_with_legacy_fields(), Some(&context), &device())
            .expect("typed context metadata");
        assert_eq!(meta.drift_rate_setting.as_deref(), Some("1.5 mm/s"));
        assert_eq!(
            meta.contact_force_setting.as_deref(),
            Some("2.5 raw_counts")
        );
        assert_eq!(meta.contact_timing_setting.as_deref(), Some("10.0 ms"));
        assert_eq!(
            meta.rig.fields.get("rig_identity").map(String::as_str),
            Some("context-rig")
        );
        assert_eq!(
            meta.rig.fields.get("mount").map(String::as_str),
            Some("left")
        );
    }

    #[test]
    fn unknown_context_fields_fall_back_to_legacy_bench_values() {
        let default_context = RecordingContext::default();
        for context in [None, Some(&default_context)] {
            let meta = trial_meta_from_native(&bench_with_legacy_fields(), context, &device())
                .expect("legacy bench metadata");
            assert_eq!(meta.drift_rate_setting.as_deref(), Some("legacy drift"));
            assert_eq!(meta.contact_force_setting.as_deref(), Some("legacy force"));
            assert_eq!(
                meta.contact_timing_setting.as_deref(),
                Some("legacy timing")
            );
            assert_eq!(
                meta.rig.fields.get("rig_identity").map(String::as_str),
                Some("legacy-rig")
            );
            assert_eq!(
                meta.rig.fields.get("mount").map(String::as_str),
                Some("left")
            );
        }
    }

    #[test]
    fn not_applicable_context_fields_do_not_fall_back_to_legacy_bench_values() {
        let context = RecordingContext {
            drift_rate: ContextValue::NotApplicable,
            contact_force: ContextValue::NotApplicable,
            contact_timing: ContextValue::NotApplicable,
            rig_identity: ContextValue::NotApplicable,
            ..Default::default()
        };
        let meta = trial_meta_from_native(&bench_with_legacy_fields(), Some(&context), &device())
            .expect("not applicable context metadata");
        assert_eq!(meta.drift_rate_setting, None);
        assert_eq!(meta.contact_force_setting, None);
        assert_eq!(meta.contact_timing_setting, None);
        assert_eq!(meta.rig.fields.get("rig_identity"), None);
        assert_eq!(
            meta.rig.fields.get("mount").map(String::as_str),
            Some("left")
        );
    }

    #[test]
    fn context_quantity_formatting_matches_declared_setting_notation() {
        let context = RecordingContext {
            drift_rate: ContextValue::Known(ContextQuantity {
                value: 12.0,
                unit: ContextUnit::MicrometersPerSecond,
            }),
            ..Default::default()
        };
        let meta = trial_meta_from_native(&bench_with_legacy_fields(), Some(&context), &device())
            .expect("formatted quantity metadata");
        assert_eq!(meta.drift_rate_setting.as_deref(), Some("12.0 um/s"));
    }
}
