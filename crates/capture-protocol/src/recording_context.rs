use crate::wire;
use flatbuffers::{FlatBufferBuilder, WIPOffset};

pub use native_stream_types::recording_context::*;

pub fn encode_start_recording(
    path: &str,
    accumulation_ms: u32,
    context: &RecordingContext,
) -> Result<Vec<u8>, String> {
    if path.is_empty() || path.len() > 4096 || path.chars().any(char::is_control) {
        return Err("recording destination requires nonempty text of at most 4096 bytes without control characters".into());
    }
    if accumulation_ms > 10_000 {
        return Err("recording accumulation exceeds 10000 ms".into());
    }
    context.validate()?;
    let mut builder = FlatBufferBuilder::new();
    let path = builder.create_string(path);
    let context = encode_context(&mut builder, context);
    let command = wire::Command::create(
        &mut builder,
        &wire::CommandArgs {
            kind: wire::CommandKind::StartRecording,
            path: Some(path),
            accumulation_ms,
            recording_context: Some(context),
            baseline_generation: 0,
        },
    );
    let envelope = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: 1,
            payload_type: wire::Payload::Command,
            payload: Some(command.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    Ok(builder.finished_data().to_vec())
}

fn encode_text<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    value: &ContextValue<String>,
) -> WIPOffset<wire::ContextText<'a>> {
    let (state, value) = match value {
        ContextValue::Unknown => (wire::ContextValueState::Unknown, None),
        ContextValue::NotApplicable => (wire::ContextValueState::NotApplicable, None),
        ContextValue::Known(value) => (
            wire::ContextValueState::Known,
            Some(builder.create_string(value)),
        ),
    };
    wire::ContextText::create(builder, &wire::ContextTextArgs { state, value })
}

fn encode_quantity<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    quantity: &ContextValue<ContextQuantity>,
) -> WIPOffset<wire::ContextQuantity<'a>> {
    let (state, value, unit) = match quantity {
        ContextValue::Unknown => (
            wire::ContextValueState::Unknown,
            0.0,
            wire::ContextUnit::Unspecified,
        ),
        ContextValue::NotApplicable => (
            wire::ContextValueState::NotApplicable,
            0.0,
            wire::ContextUnit::Unspecified,
        ),
        ContextValue::Known(quantity) => (
            wire::ContextValueState::Known,
            quantity.value,
            wire::ContextUnit(quantity.unit as u8),
        ),
    };
    wire::ContextQuantity::create(builder, &wire::ContextQuantityArgs { state, value, unit })
}

fn encode_context<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    context: &RecordingContext,
) -> WIPOffset<wire::RecordingContext<'a>> {
    let skin_sample = encode_text(builder, &context.skin_sample);
    let calibration_reference = encode_text(builder, &context.calibration_reference);
    let reference_channel = encode_text(builder, &context.reference_channel);
    let rig_identity = encode_text(builder, &context.rig_identity);
    let profile_identity = encode_text(builder, &context.profile_identity);
    let profile_sha256 = encode_text(builder, &context.profile_sha256);
    let drift_rate = encode_quantity(builder, &context.drift_rate);
    let contact_force = encode_quantity(builder, &context.contact_force);
    let contact_timing = encode_quantity(builder, &context.contact_timing);
    wire::RecordingContext::create(
        builder,
        &wire::RecordingContextArgs {
            schema_version: CONTEXT_SCHEMA_VERSION,
            intent: wire::RecordingIntent(context.intent as u8),
            loading_mode: wire::LoadingMode(context.loading_mode as u8),
            calibration_status: wire::CalibrationStatus(context.calibration_status as u8),
            skin_sample: Some(skin_sample),
            calibration_reference: Some(calibration_reference),
            reference_channel: Some(reference_channel),
            rig_identity: Some(rig_identity),
            profile_identity: Some(profile_identity),
            profile_sha256: Some(profile_sha256),
            drift_rate: Some(drift_rate),
            contact_force: Some(contact_force),
            contact_timing: Some(contact_timing),
        },
    )
}

fn decode_text(text: wire::ContextText<'_>) -> Result<ContextValue<String>, String> {
    let value = text.value().unwrap_or_default();
    match text.state() {
        wire::ContextValueState::Unknown if value.is_empty() => Ok(ContextValue::Unknown),
        wire::ContextValueState::NotApplicable if value.is_empty() => {
            Ok(ContextValue::NotApplicable)
        }
        wire::ContextValueState::Known if value.len() <= MAX_CONTEXT_TEXT_BYTES => {
            Ok(ContextValue::Known(value.into()))
        }
        _ => Err("recording context text has invalid state/value or exceeds 512 bytes".into()),
    }
}

fn decode_quantity(
    quantity: wire::ContextQuantity<'_>,
) -> Result<ContextValue<ContextQuantity>, String> {
    let unit = ContextUnit::try_from(quantity.unit().0)?;
    match quantity.state() {
        wire::ContextValueState::Unknown
            if quantity.value() == 0.0 && unit == ContextUnit::Unspecified =>
        {
            Ok(ContextValue::Unknown)
        }
        wire::ContextValueState::NotApplicable
            if quantity.value() == 0.0 && unit == ContextUnit::Unspecified =>
        {
            Ok(ContextValue::NotApplicable)
        }
        wire::ContextValueState::Known => Ok(ContextValue::Known(ContextQuantity {
            value: quantity.value(),
            unit,
        })),
        _ => Err("recording context quantity has invalid state/value/unit".into()),
    }
}

pub fn decode_context(context: wire::RecordingContext<'_>) -> Result<RecordingContext, String> {
    if context.schema_version() != CONTEXT_SCHEMA_VERSION {
        return Err("unsupported recording context schema version".into());
    }
    let decoded = RecordingContext {
        intent: RecordingIntent::try_from(context.intent().0)?,
        loading_mode: LoadingMode::try_from(context.loading_mode().0)?,
        calibration_status: CalibrationStatus::try_from(context.calibration_status().0)?,
        skin_sample: decode_text(context.skin_sample())?,
        calibration_reference: decode_text(context.calibration_reference())?,
        reference_channel: decode_text(context.reference_channel())?,
        rig_identity: decode_text(context.rig_identity())?,
        profile_identity: decode_text(context.profile_identity())?,
        profile_sha256: decode_text(context.profile_sha256())?,
        drift_rate: decode_quantity(context.drift_rate())?,
        contact_force: decode_quantity(context.contact_force())?,
        contact_timing: decode_quantity(context.contact_timing())?,
    };
    decoded.validate()?;
    Ok(decoded)
}

pub fn command_context(command: wire::Command<'_>) -> Result<RecordingContext, String> {
    match command.recording_context() {
        Some(context) if command.kind() == wire::CommandKind::StartRecording => {
            decode_context(context)
        }
        Some(_) => Err("recording context is only valid on StartRecording".into()),
        None => Ok(RecordingContext::default()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_recording_context_rejects_unknown_enums_and_non_start_commands() {
        for (intent, kind, quantity_state, unit) in [
            (
                wire::RecordingIntent(255),
                wire::CommandKind::StartRecording,
                wire::ContextValueState::Unknown,
                wire::ContextUnit::Unspecified,
            ),
            (
                wire::RecordingIntent::Bench,
                wire::CommandKind::StopRecording,
                wire::ContextValueState::Unknown,
                wire::ContextUnit::Unspecified,
            ),
            (
                wire::RecordingIntent::Bench,
                wire::CommandKind::StartRecording,
                wire::ContextValueState(255),
                wire::ContextUnit::Unspecified,
            ),
            (
                wire::RecordingIntent::Bench,
                wire::CommandKind::StartRecording,
                wire::ContextValueState::Known,
                wire::ContextUnit(255),
            ),
            (
                wire::RecordingIntent::Bench,
                wire::CommandKind::StartRecording,
                wire::ContextValueState::Unknown,
                wire::ContextUnit::Seconds,
            ),
        ] {
            let mut builder = FlatBufferBuilder::new();
            let text = wire::ContextText::create(&mut builder, &wire::ContextTextArgs::default());
            let quantity = wire::ContextQuantity::create(
                &mut builder,
                &wire::ContextQuantityArgs {
                    state: quantity_state,
                    unit,
                    ..Default::default()
                },
            );
            let context = wire::RecordingContext::create(
                &mut builder,
                &wire::RecordingContextArgs {
                    intent,
                    skin_sample: Some(text),
                    calibration_reference: Some(text),
                    reference_channel: Some(text),
                    rig_identity: Some(text),
                    profile_identity: Some(text),
                    profile_sha256: Some(text),
                    drift_rate: Some(quantity),
                    contact_force: Some(quantity),
                    contact_timing: Some(quantity),
                    ..Default::default()
                },
            );
            let command = wire::Command::create(
                &mut builder,
                &wire::CommandArgs {
                    kind,
                    recording_context: Some(context),
                    ..Default::default()
                },
            );
            builder.finish(command, None);
            let command = flatbuffers::root::<wire::Command<'_>>(builder.finished_data()).unwrap();
            assert!(command_context(command).is_err());
        }
    }

    #[test]
    fn typed_recording_context_round_trips_and_legacy_start_defaults_to_bench() {
        let context = RecordingContext {
            intent: RecordingIntent::ResearchDeclared,
            loading_mode: LoadingMode::Shear,
            skin_sample: ContextValue::Known("silicone fixture".into()),
            contact_force: ContextValue::Known(ContextQuantity {
                value: 12.5,
                unit: ContextUnit::RawCounts,
            }),
            contact_timing: ContextValue::NotApplicable,
            ..Default::default()
        };
        let bytes = encode_start_recording("/recording.mcap", 50, &context).unwrap();
        let envelope = wire::size_prefixed_root_as_envelope(&bytes).unwrap();
        assert_eq!(
            command_context(envelope.payload_as_command().unwrap()).unwrap(),
            context
        );
        let mut builder = FlatBufferBuilder::new();
        let command = wire::Command::create(&mut builder, &wire::CommandArgs::default());
        builder.finish(command, None);
        let command = flatbuffers::root::<wire::Command<'_>>(builder.finished_data()).unwrap();
        assert_eq!(
            command_context(command).unwrap(),
            RecordingContext::default()
        );
    }
}
