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
    wire::ContextText::create(
        builder,
        &wire::ContextTextArgs {
            state: state.into(),
            value,
        },
    )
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
    wire::ContextQuantity::create(
        builder,
        &wire::ContextQuantityArgs {
            state: state.into(),
            value,
            unit,
        },
    )
}

pub(crate) fn encode_context<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    context: &RecordingContext,
) -> Result<WIPOffset<wire::RecordingContext<'a>>, RecordingContextCodecError> {
    context
        .validate_checked()
        .map_err(RecordingContextCodecError::Context)?;
    let mut args = wire::RecordingContextArgs {
        schema_version: CONTEXT_SCHEMA_VERSION,
        intent: wire::RecordingIntent(context.intent as u8),
        loading_mode: wire::LoadingMode(context.loading_mode as u8),
        calibration_status: wire::CalibrationStatus(context.calibration_status as u8),
        ..Default::default()
    };
    for field in TextField::ALL {
        let encoded = encode_text(builder, field.value(context));
        match field {
            TextField::SkinSample => args.skin_sample = Some(encoded),
            TextField::CalibrationReference => args.calibration_reference = Some(encoded),
            TextField::ReferenceChannel => args.reference_channel = Some(encoded),
            TextField::RigIdentity => args.rig_identity = Some(encoded),
            TextField::ProfileIdentity => args.profile_identity = Some(encoded),
            TextField::ProfileSha256 => args.profile_sha256 = Some(encoded),
        }
    }
    for field in QuantityField::ALL {
        let encoded = encode_quantity(builder, field.value(context));
        match field {
            QuantityField::DriftRate => args.drift_rate = Some(encoded),
            QuantityField::ContactForce => args.contact_force = Some(encoded),
            QuantityField::ContactTiming => args.contact_timing = Some(encoded),
        }
    }
    Ok(wire::RecordingContext::create(builder, &args))
}

fn context_value_state(
    state: wire::raw::ContextValueState,
) -> Result<wire::ContextValueState, RecordingContextCodecError> {
    wire::ContextValueState::try_from(state).map_err(|error| {
        RecordingContextCodecError::Context(RecordingContextError::InvalidEnumDiscriminant {
            enum_name: error.enum_name,
            value: error.raw as u8,
        })
    })
}

fn decode_text(
    text: wire::ContextText<'_>,
) -> Result<ContextValue<String>, RecordingContextCodecError> {
    let value = match text.value() {
        Some(value) => value,
        None => "",
    };
    match context_value_state(text.state())? {
        wire::ContextValueState::Unknown if value.is_empty() => Ok(ContextValue::Unknown),
        wire::ContextValueState::Unknown => Err(RecordingContextCodecError::InvalidTextValue),
        wire::ContextValueState::NotApplicable if value.is_empty() => {
            Ok(ContextValue::NotApplicable)
        }
        wire::ContextValueState::NotApplicable => Err(RecordingContextCodecError::InvalidTextValue),
        wire::ContextValueState::Known if value.len() <= MAX_CONTEXT_TEXT_BYTES => {
            Ok(ContextValue::Known(value.into()))
        }
        wire::ContextValueState::Known => Err(RecordingContextCodecError::InvalidTextValue),
    }
}

fn decode_quantity(
    quantity: wire::ContextQuantity<'_>,
) -> Result<ContextValue<ContextQuantity>, RecordingContextCodecError> {
    let unit =
        ContextUnit::try_from(quantity.unit().0).map_err(RecordingContextCodecError::Context)?;
    match context_value_state(quantity.state())? {
        wire::ContextValueState::Unknown
            if quantity.value() == 0.0 && unit == ContextUnit::Unspecified =>
        {
            Ok(ContextValue::Unknown)
        }
        wire::ContextValueState::Unknown => Err(RecordingContextCodecError::InvalidQuantityValue),
        wire::ContextValueState::NotApplicable
            if quantity.value() == 0.0 && unit == ContextUnit::Unspecified =>
        {
            Ok(ContextValue::NotApplicable)
        }
        wire::ContextValueState::NotApplicable => {
            Err(RecordingContextCodecError::InvalidQuantityValue)
        }
        wire::ContextValueState::Known => Ok(ContextValue::Known(ContextQuantity {
            value: quantity.value(),
            unit,
        })),
    }
}

fn wire_text_field<'a>(
    context: wire::RecordingContext<'a>,
    field: TextField,
) -> wire::ContextText<'a> {
    match field {
        TextField::SkinSample => context.skin_sample(),
        TextField::CalibrationReference => context.calibration_reference(),
        TextField::ReferenceChannel => context.reference_channel(),
        TextField::RigIdentity => context.rig_identity(),
        TextField::ProfileIdentity => context.profile_identity(),
        TextField::ProfileSha256 => context.profile_sha256(),
    }
}

fn wire_quantity_field<'a>(
    context: wire::RecordingContext<'a>,
    field: QuantityField,
) -> wire::ContextQuantity<'a> {
    match field {
        QuantityField::DriftRate => context.drift_rate(),
        QuantityField::ContactForce => context.contact_force(),
        QuantityField::ContactTiming => context.contact_timing(),
    }
}

pub fn decode_context(
    context: wire::RecordingContext<'_>,
) -> Result<RecordingContext, RecordingContextCodecError> {
    if context.schema_version() != CONTEXT_SCHEMA_VERSION {
        return Err(RecordingContextCodecError::UnsupportedSchemaVersion);
    }
    let mut decoded = RecordingContext {
        intent: RecordingIntent::try_from(context.intent().0)
            .map_err(RecordingContextCodecError::Context)?,
        loading_mode: LoadingMode::try_from(context.loading_mode().0)
            .map_err(RecordingContextCodecError::Context)?,
        calibration_status: CalibrationStatus::try_from(context.calibration_status().0)
            .map_err(RecordingContextCodecError::Context)?,
        ..Default::default()
    };
    for field in TextField::ALL {
        let value = decode_text(wire_text_field(context, field))?;
        field.assign(&mut decoded, value);
    }
    for field in QuantityField::ALL {
        let value = decode_quantity(wire_quantity_field(context, field))?;
        field.assign(&mut decoded, value);
    }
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

pub fn command_context(
    command: wire::Command<'_>,
) -> Result<RecordingContext, RecordingContextCodecError> {
    command_context_typed(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_recording_context_rejects_unknown_enums_and_non_start_commands()
    -> Result<(), Box<dyn std::error::Error>> {
        for (intent, kind, quantity_state, unit, expected) in [
            (
                wire::RecordingIntent(255),
                wire::CommandKind::StartRecording,
                wire::raw::ContextValueState::Unknown,
                wire::ContextUnit::Unspecified,
                RecordingContextCodecError::Context(
                    RecordingContextError::InvalidEnumDiscriminant {
                        enum_name: "RecordingIntent",
                        value: 255,
                    },
                ),
            ),
            (
                wire::RecordingIntent::Bench,
                wire::CommandKind::StopRecording,
                wire::raw::ContextValueState::Unknown,
                wire::ContextUnit::Unspecified,
                RecordingContextCodecError::ContextOnNonStartCommand,
            ),
            (
                wire::RecordingIntent::Bench,
                wire::CommandKind::StartRecording,
                wire::raw::ContextValueState(255),
                wire::ContextUnit::Unspecified,
                RecordingContextCodecError::Context(
                    RecordingContextError::InvalidEnumDiscriminant {
                        enum_name: "ContextValueState",
                        value: 255,
                    },
                ),
            ),
            (
                wire::RecordingIntent::Bench,
                wire::CommandKind::StartRecording,
                wire::raw::ContextValueState::Known,
                wire::ContextUnit(255),
                RecordingContextCodecError::Context(
                    RecordingContextError::InvalidEnumDiscriminant {
                        enum_name: "ContextUnit",
                        value: 255,
                    },
                ),
            ),
            (
                wire::RecordingIntent::Bench,
                wire::CommandKind::StartRecording,
                wire::raw::ContextValueState::Unknown,
                wire::ContextUnit::Seconds,
                RecordingContextCodecError::InvalidQuantityValue,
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
                    schema_version: CONTEXT_SCHEMA_VERSION,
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
            let command = flatbuffers::root::<wire::Command<'_>>(builder.finished_data())?;
            assert_eq!(command_context(command), Err(expected));
        }
        Ok(())
    }

    #[test]
    fn typed_recording_context_round_trips_and_legacy_start_defaults_to_bench()
    -> Result<(), Box<dyn std::error::Error>> {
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
        let bytes = encode_start_recording("/recording.mcap", 50, &context)?;
        let envelope = wire::size_prefixed_root_as_envelope(&bytes)?;
        let command = envelope
            .payload_as_command()
            .ok_or("command payload expected")?;
        assert_eq!(command_context(command)?, context);
        let mut builder = FlatBufferBuilder::new();
        let command = wire::Command::create(&mut builder, &wire::CommandArgs::default());
        builder.finish(command, None);
        let command = flatbuffers::root::<wire::Command<'_>>(builder.finished_data())?;
        assert_eq!(command_context(command)?, RecordingContext::default());
        Ok(())
    }

    #[test]
    fn typed_recording_context_round_trips_every_descriptor_field()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut context = RecordingContext {
            intent: RecordingIntent::ResearchDeclared,
            loading_mode: LoadingMode::Combined,
            calibration_status: CalibrationStatus::OperatorDeclaredCalibrated,
            ..Default::default()
        };
        for field in ContextField::ALL {
            match field.descriptor() {
                ContextFieldDescriptor::Text { field, .. } => {
                    let value = if field.is_sha256() {
                        "b".repeat(64)
                    } else {
                        format!("fixture-{}", field.key())
                    };
                    field.assign(&mut context, ContextValue::Known(value));
                }
                ContextFieldDescriptor::Quantity { field, units, .. } => {
                    let unit = *units.first().ok_or("quantity units fixture")?;
                    field.assign(
                        &mut context,
                        ContextValue::Known(ContextQuantity {
                            value: 2.5,
                            unit,
                        }),
                    );
                }
            }
        }
        let bytes = encode_start_recording("/recording.mcap", 50, &context)?;
        let envelope = wire::size_prefixed_root_as_envelope(&bytes)?;
        let command = envelope
            .payload_as_command()
            .ok_or("command payload expected")?;
        assert_eq!(command_context(command)?, context);
        let mut builder = FlatBufferBuilder::new();
        let text = wire::ContextText::create(&mut builder, &wire::ContextTextArgs::default());
        let quantity =
            wire::ContextQuantity::create(&mut builder, &wire::ContextQuantityArgs::default());
        let invalid = wire::RecordingContext::create(
            &mut builder,
            &wire::RecordingContextArgs {
                schema_version: CONTEXT_SCHEMA_VERSION + 1,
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
        builder.finish(invalid, None);
        let invalid =
            flatbuffers::root::<wire::RecordingContext<'_>>(builder.finished_data())?;
        assert_eq!(
            decode_context(invalid),
            Err(RecordingContextCodecError::UnsupportedSchemaVersion)
        );
        Ok(())
    }

    #[test]
    fn typed_recording_context_reports_unknown_state_discriminants()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut builder = FlatBufferBuilder::new();
        let value = builder.create_string("value");
        let text = wire::ContextText::create(
            &mut builder,
            &wire::ContextTextArgs {
                state: wire::raw::ContextValueState(255),
                value: Some(value),
            },
        );
        builder.finish(text, None);
        let text = flatbuffers::root::<wire::ContextText<'_>>(builder.finished_data())?;
        let expected_error = || {
            RecordingContextCodecError::Context(RecordingContextError::InvalidEnumDiscriminant {
                enum_name: "ContextValueState",
                value: 255,
            })
        };
        assert_eq!(decode_text(text), Err(expected_error()));
        let mut builder = FlatBufferBuilder::new();
        let quantity = wire::ContextQuantity::create(
            &mut builder,
            &wire::ContextQuantityArgs {
                state: wire::raw::ContextValueState(255),
                ..Default::default()
            },
        );
        builder.finish(quantity, None);
        let quantity =
            flatbuffers::root::<wire::ContextQuantity<'_>>(builder.finished_data())?;
        assert_eq!(decode_quantity(quantity), Err(expected_error()));
        Ok(())
    }
}
