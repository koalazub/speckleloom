use std::{
    error::Error,
    fmt::{Display, Formatter},
};

use flatbuffers::{FlatBufferBuilder, WIPOffset};

use crate::wire;

pub use native_stream_types::recording_context::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordingContextCodecError {
    InvalidDestination,
    AccumulationTooLarge,
    Context(RecordingContextError),
    UnsupportedSchemaVersion,
    InvalidTextValue,
    InvalidQuantityValue,
    ContextOnNonStartCommand,
    PacketTooLarge(Box<crate::ProtocolError>),
}

impl Display for RecordingContextCodecError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidDestination => formatter.write_str(
                "recording destination requires nonempty text of at most 4096 bytes without control characters",
            ),
            Self::AccumulationTooLarge => {
                formatter.write_str("recording accumulation exceeds 10000 ms")
            }
            Self::Context(error) => error.fmt(formatter),
            Self::UnsupportedSchemaVersion => {
                formatter.write_str("unsupported recording context schema version")
            }
            Self::InvalidTextValue => formatter.write_str(
                "recording context text has invalid state/value or exceeds 512 bytes",
            ),
            Self::InvalidQuantityValue => {
                formatter.write_str("recording context quantity has invalid state/value/unit")
            }
            Self::ContextOnNonStartCommand => {
                formatter.write_str("recording context is only valid on StartRecording")
            }
            Self::PacketTooLarge(_) => {
                formatter.write_str("recording command exceeds the 4 MiB payload limit")
            }
        }
    }
}

impl Error for RecordingContextCodecError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Context(error) => Some(error),
            Self::PacketTooLarge(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

impl From<RecordingContextError> for RecordingContextCodecError {
    fn from(error: RecordingContextError) -> Self {
        Self::Context(error)
    }
}

impl From<RecordingContextCodecError> for String {
    fn from(error: RecordingContextCodecError) -> Self {
        error.to_string()
    }
}

pub fn encode_start_recording(
    path: &str,
    accumulation_ms: u32,
    context: &RecordingContext,
) -> Result<Vec<u8>, RecordingContextCodecError> {
    if path.is_empty() || path.len() > 4096 || path.chars().any(char::is_control) {
        return Err(RecordingContextCodecError::InvalidDestination);
    }
    if accumulation_ms > 10_000 {
        return Err(RecordingContextCodecError::AccumulationTooLarge);
    }
    crate::commands::encode_wire_command(
        wire::CommandKind::StartRecording,
        Some(path),
        accumulation_ms,
        Some(context),
        0,
    )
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

pub(crate) fn encode_context<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    context: &RecordingContext,
) -> Result<WIPOffset<wire::RecordingContext<'a>>, RecordingContextCodecError> {
    context
        .validate_checked()
        .map_err(RecordingContextCodecError::Context)?;
    let skin_sample = encode_text(builder, &context.skin_sample);
    let calibration_reference = encode_text(builder, &context.calibration_reference);
    let reference_channel = encode_text(builder, &context.reference_channel);
    let rig_identity = encode_text(builder, &context.rig_identity);
    let profile_identity = encode_text(builder, &context.profile_identity);
    let profile_sha256 = encode_text(builder, &context.profile_sha256);
    let drift_rate = encode_quantity(builder, &context.drift_rate);
    let contact_force = encode_quantity(builder, &context.contact_force);
    let contact_timing = encode_quantity(builder, &context.contact_timing);
    Ok(wire::RecordingContext::create(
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
    ))
}

fn decode_text(
    text: wire::ContextText<'_>,
) -> Result<ContextValue<String>, RecordingContextCodecError> {
    let value = text.value().unwrap_or_default();
    match text.state() {
        wire::ContextValueState::Unknown if value.is_empty() => Ok(ContextValue::Unknown),
        wire::ContextValueState::NotApplicable if value.is_empty() => {
            Ok(ContextValue::NotApplicable)
        }
        wire::ContextValueState::Known if value.len() <= MAX_CONTEXT_TEXT_BYTES => {
            Ok(ContextValue::Known(value.into()))
        }
        _ => Err(RecordingContextCodecError::InvalidTextValue),
    }
}

fn decode_quantity(
    quantity: wire::ContextQuantity<'_>,
) -> Result<ContextValue<ContextQuantity>, RecordingContextCodecError> {
    let unit =
        ContextUnit::try_from(quantity.unit().0).map_err(RecordingContextCodecError::Context)?;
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
        _ => Err(RecordingContextCodecError::InvalidQuantityValue),
    }
}

pub fn decode_context(
    context: wire::RecordingContext<'_>,
) -> Result<RecordingContext, RecordingContextCodecError> {
    if context.schema_version() != CONTEXT_SCHEMA_VERSION {
        return Err(RecordingContextCodecError::UnsupportedSchemaVersion);
    }
    let decoded = RecordingContext {
        intent: RecordingIntent::try_from(context.intent().0)
            .map_err(RecordingContextCodecError::Context)?,
        loading_mode: LoadingMode::try_from(context.loading_mode().0)
            .map_err(RecordingContextCodecError::Context)?,
        calibration_status: CalibrationStatus::try_from(context.calibration_status().0)
            .map_err(RecordingContextCodecError::Context)?,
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
    decoded
        .validate_checked()
        .map_err(RecordingContextCodecError::Context)?;
    Ok(decoded)
}

pub fn command_context_typed(
    command: wire::Command<'_>,
) -> Result<RecordingContext, RecordingContextCodecError> {
    match command.recording_context() {
        Some(context) if command.kind() == wire::CommandKind::StartRecording => {
            decode_context(context)
        }
        Some(_) => Err(RecordingContextCodecError::ContextOnNonStartCommand),
        None => Ok(RecordingContext::default()),
    }
}

pub fn command_context(command: wire::Command<'_>) -> Result<RecordingContext, String> {
    command_context_typed(command).map_err(String::from)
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
