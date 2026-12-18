use std::fmt::{Display, Formatter};

use crate::configuration::bias::{BiasBoundsTable, BiasField};
use crate::configuration::capabilities::capability_profile_supported;
use crate::configuration::model::{
    CONFIGURATION_SCHEMA_VERSION, ConfigurationError, ConfigurationState,
    DeviceSensorConfiguration, Evk4DeviceCapabilities, FieldError, FieldIdentity, FieldProblem,
    TransportOptions,
};
use crate::configuration::profile::{EVK4_SENSOR_CONFIGURATION_PROFILE, SensorMaskField};
use crate::pixel_profile::{self, PixelMaskEntryError};
use crate::wire;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SensorConfigurationValidationError {
    BiasOutOfBounds {
        field: BiasField,
        minimum: i16,
        maximum: i16,
        actual: i16,
    },
    InvalidMaskLength {
        mask: SensorMaskField,
        expected: usize,
        actual: usize,
    },
    MaskTrailingBits {
        mask: SensorMaskField,
        last_word: u64,
        allowed_mask: u64,
    },
    PixelMaskProfileInvalid,
    PixelMaskEntryUnreadable {
        offset: usize,
    },
    PixelMaskEntryBeyondGeometry {
        offset: usize,
        code: u64,
    },
    PixelMaskEntryInvalid {
        offset: usize,
    },
    RateLimiterPeriodOutOfBounds {
        reference_period_us: u16,
        minimum: u16,
        maximum: u16,
    },
    RateLimiterEventCountOutOfBounds {
        maximum_events_per_period: u32,
        maximum: u32,
    },
    UnsupportedClock {
        clock: wire::ClockValue,
    },
}

impl Display for SensorConfigurationValidationError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BiasOutOfBounds {
                field,
                minimum,
                maximum,
                actual,
            } => write!(
                formatter,
                "{} must be between {minimum} and {maximum} (received {actual})",
                field.path()
            ),
            Self::InvalidMaskLength {
                mask,
                expected,
                actual,
            } => write!(
                formatter,
                "{mask} must contain {expected} words (received {actual})"
            ),
            Self::MaskTrailingBits {
                mask,
                last_word,
                allowed_mask,
            } => write!(
                formatter,
                "{mask} last word {last_word:#x} sets bits outside {allowed_mask:#x}"
            ),
            Self::PixelMaskProfileInvalid => {
                formatter.write_str("pixel mask profile is invalid for the sensor geometry")
            }
            Self::PixelMaskEntryUnreadable { offset } => {
                write!(formatter, "pixel mask entry {offset} is unreadable")
            }
            Self::PixelMaskEntryBeyondGeometry { offset, code } => write!(
                formatter,
                "pixel mask entry {offset} encodes index {code} outside the sensor geometry"
            ),
            Self::PixelMaskEntryInvalid { offset } => {
                write!(formatter, "pixel mask entry {offset} is invalid")
            }
            Self::RateLimiterPeriodOutOfBounds {
                reference_period_us,
                minimum,
                maximum,
            } => write!(
                formatter,
                "rate limiter reference period {reference_period_us} is outside {minimum}..={maximum} microseconds"
            ),
            Self::RateLimiterEventCountOutOfBounds {
                maximum_events_per_period,
                maximum,
            } => write!(
                formatter,
                "rate limiter event count {maximum_events_per_period} exceeds {maximum}"
            ),
            Self::UnsupportedClock { clock } => {
                write!(formatter, "clock value {clock:?} is not supported")
            }
        }
    }
}

impl std::error::Error for SensorConfigurationValidationError {}

impl From<SensorConfigurationValidationError> for ConfigurationError {
    fn from(error: SensorConfigurationValidationError) -> Self {
        match error {
            SensorConfigurationValidationError::BiasOutOfBounds {
                field,
                minimum,
                maximum,
                actual,
            } => ConfigurationError::Field(FieldError::new(
                FieldIdentity::Bias(field),
                FieldProblem::OutOfBounds {
                    minimum,
                    maximum,
                    actual,
                },
            )),
            SensorConfigurationValidationError::InvalidMaskLength { mask, .. } => {
                ConfigurationError::InvalidMaskLength(mask.name())
            }
            SensorConfigurationValidationError::MaskTrailingBits { mask, .. } => {
                ConfigurationError::BoundsViolation(match mask {
                    SensorMaskField::X => "x_mask.sensor_geometry",
                    SensorMaskField::Y => "y_mask.sensor_geometry",
                    SensorMaskField::Pixel => "pixel_mask.sensor_geometry",
                })
            }
            SensorConfigurationValidationError::PixelMaskProfileInvalid => {
                ConfigurationError::BoundsViolation("pixel_mask.entry")
            }
            SensorConfigurationValidationError::PixelMaskEntryUnreadable { offset } => {
                ConfigurationError::PixelMaskEntryUnreadable { offset }
            }
            SensorConfigurationValidationError::PixelMaskEntryBeyondGeometry { .. } => {
                ConfigurationError::BoundsViolation("pixel_mask.entry")
            }
            SensorConfigurationValidationError::PixelMaskEntryInvalid { offset } => {
                ConfigurationError::PixelMaskEntryInvalid { offset }
            }
            SensorConfigurationValidationError::RateLimiterPeriodOutOfBounds { .. } => {
                ConfigurationError::BoundsViolation("rate_limiter.reference_period_us")
            }
            SensorConfigurationValidationError::RateLimiterEventCountOutOfBounds { .. } => {
                ConfigurationError::BoundsViolation("rate_limiter.maximum_events_per_period")
            }
            SensorConfigurationValidationError::UnsupportedClock { .. } => {
                ConfigurationError::InvalidField("clock value")
            }
        }
    }
}

fn pixel_mask_error(error: PixelMaskEntryError) -> SensorConfigurationValidationError {
    match error {
        PixelMaskEntryError::WordCount { expected, actual } => {
            SensorConfigurationValidationError::InvalidMaskLength {
                mask: SensorMaskField::Pixel,
                expected,
                actual,
            }
        }
        PixelMaskEntryError::UnsupportedSupport => {
            SensorConfigurationValidationError::PixelMaskProfileInvalid
        }
        PixelMaskEntryError::InvalidProfile(_) => {
            SensorConfigurationValidationError::PixelMaskProfileInvalid
        }
        PixelMaskEntryError::UnreadableEntry { slot } => {
            SensorConfigurationValidationError::PixelMaskEntryUnreadable { offset: slot }
        }
        PixelMaskEntryError::EntryBeyondGeometry { slot, code } => {
            SensorConfigurationValidationError::PixelMaskEntryBeyondGeometry { offset: slot, code }
        }
        PixelMaskEntryError::BitmapTailOccupied { slot } => {
            SensorConfigurationValidationError::PixelMaskEntryInvalid { offset: slot }
        }
    }
}

pub fn validate_sensor_configuration_detailed(
    config: &DeviceSensorConfiguration,
    bias_bounds: Option<&BiasBoundsTable>,
) -> Result<(), SensorConfigurationValidationError> {
    let profile = EVK4_SENSOR_CONFIGURATION_PROFILE;
    for field in BiasField::ALL {
        let Some(bounds) = bias_bounds.and_then(|table| table.get(field)) else {
            continue;
        };
        let actual = field.value(&config.biases);
        if !bounds.contains(actual) {
            return Err(SensorConfigurationValidationError::BiasOutOfBounds {
                field,
                minimum: bounds.minimum(),
                maximum: bounds.maximum(),
                actual,
            });
        }
    }
    for mask in SensorMaskField::ALL {
        let words = mask.words(config);
        if let Some(mask_profile) = profile.linear_mask_profile(mask) {
            if let Err(error) = mask_profile.validate_words(words) {
                return Err(match error {
                    native_stream_types::SensorMaskError::WordCount { expected, actual } => {
                        SensorConfigurationValidationError::InvalidMaskLength {
                            mask,
                            expected,
                            actual,
                        }
                    }
                    native_stream_types::SensorMaskError::TrailingBitsOccupied {
                        last_word,
                        allowed_mask,
                    } => SensorConfigurationValidationError::MaskTrailingBits {
                        mask,
                        last_word,
                        allowed_mask,
                    },
                });
            }
            continue;
        }
        let pixel_profile = profile.pixel_mask_profile();
        if words.len() != pixel_profile.word_count {
            return Err(SensorConfigurationValidationError::InvalidMaskLength {
                mask,
                expected: pixel_profile.word_count,
                actual: words.len(),
            });
        }
        if let Err(error) = pixel_profile::validate_mask_entries(pixel_profile, words) {
            return Err(pixel_mask_error(error));
        }
    }
    if let Some(rate_limiter) = &config.rate_limiter {
        if !profile.reference_period_in_range(rate_limiter.reference_period_us) {
            return Err(
                SensorConfigurationValidationError::RateLimiterPeriodOutOfBounds {
                    reference_period_us: rate_limiter.reference_period_us,
                    minimum: profile.min_rate_limiter_period_us(),
                    maximum: profile.max_rate_limiter_period_us(),
                },
            );
        }
        if !profile.maximum_events_in_range(rate_limiter.maximum_events_per_period) {
            return Err(
                SensorConfigurationValidationError::RateLimiterEventCountOutOfBounds {
                    maximum_events_per_period: rate_limiter.maximum_events_per_period,
                    maximum: profile.max_rate_limiter_events(),
                },
            );
        }
    }
    if !profile.supports_clock(config.clock) {
        return Err(SensorConfigurationValidationError::UnsupportedClock {
            clock: config.clock,
        });
    }
    Ok(())
}

pub fn validate_sensor_configuration(
    config: &DeviceSensorConfiguration,
    bias_bounds: Option<&BiasBoundsTable>,
) -> Result<(), ConfigurationError> {
    validate_sensor_configuration_detailed(config, bias_bounds).map_err(ConfigurationError::from)
}

pub fn validate_reopen_sensor_configuration(
    before: &DeviceSensorConfiguration,
    after: &DeviceSensorConfiguration,
    capabilities: &Evk4DeviceCapabilities,
) -> Result<bool, ConfigurationError> {
    use crate::wire::{AttributeId, ChangeMode, DeviceModel};

    if !capability_profile_supported(
        capabilities.model,
        &capabilities.driver_name,
        &capabilities.driver_version,
    ) || capabilities.model != DeviceModel::PropheseeEvk4
    {
        return Err(ConfigurationError::UnsupportedModel);
    }

    let mut unchanged = before.clone();
    unchanged.enable_external_trigger = after.enable_external_trigger;
    unchanged.clock = after.clock;
    unchanged.rate_limiter.clone_from(&after.rate_limiter);
    if unchanged != *after {
        return Err(ConfigurationError::InvalidField(
            "reopen request may change only external trigger, clock, and rate limiter",
        ));
    }

    let changes = [
        (
            AttributeId::EnableExternalTrigger,
            before.enable_external_trigger != after.enable_external_trigger,
        ),
        (AttributeId::Clock, before.clock != after.clock),
        (
            AttributeId::RateLimiter,
            before.rate_limiter != after.rate_limiter,
        ),
    ];
    let mut changed = false;
    for (id, differs) in changes {
        if !differs {
            continue;
        }
        let descriptor = capabilities
            .attributes
            .iter()
            .find(|attribute| attribute.id == id)
            .ok_or(ConfigurationError::InvalidField(
                "reopen attribute descriptor",
            ))?;
        if !descriptor.writable || descriptor.change_mode != ChangeMode::ReopenRequired {
            return Err(ConfigurationError::InvalidField(
                "changed camera attribute is not writable at open",
            ));
        }
        changed = true;
    }

    if !EVK4_SENSOR_CONFIGURATION_PROFILE.supports_clock(after.clock) {
        return Err(ConfigurationError::InvalidField("clock value"));
    }
    validate_sensor_configuration(after, None)?;
    Ok(changed)
}

pub fn validate_transport_options(options: &TransportOptions) -> Result<(), ConfigurationError> {
    if options.ring.buffer_length == 0
        || options.ring.ring_length == 0
        || options.ring.parallel_submissions == 0
    {
        return Err(ConfigurationError::InvalidField("ring configuration"));
    }
    if options
        .iterator_timeout_seconds
        .is_some_and(|value| !value.is_finite() || value < 0.0)
    {
        return Err(ConfigurationError::InvalidField("iterator timeout"));
    }
    Ok(())
}

pub(crate) fn validate_configuration_header(
    model: crate::wire::DeviceModel,
    schema_version: u16,
) -> Result<(), ConfigurationError> {
    if model != crate::wire::DeviceModel::PropheseeEvk4 {
        return Err(ConfigurationError::UnsupportedModel);
    }
    if schema_version != CONFIGURATION_SCHEMA_VERSION {
        return Err(ConfigurationError::UnsupportedSchemaVersion(schema_version));
    }
    Ok(())
}

fn validate_configuration_identity(
    state: &ConfigurationState,
    expected_generation: Option<u64>,
    last_request_id: Option<u64>,
) -> Result<(), ConfigurationError> {
    if state.session_generation == 0
        || expected_generation.is_some_and(|value| value != state.session_generation)
    {
        return Err(ConfigurationError::InvalidGeneration);
    }
    if state.request_id == 0 || last_request_id.is_some_and(|value| state.request_id <= value) {
        return Err(ConfigurationError::InvalidRequestId);
    }
    if state.acknowledged_request_id > state.request_id {
        return Err(ConfigurationError::InvalidAcknowledgement);
    }
    Ok(())
}

fn validate_configuration_sensor_state(
    state: &ConfigurationState,
    bias_bounds: Option<&BiasBoundsTable>,
) -> Result<(), ConfigurationError> {
    validate_sensor_configuration(&state.requested, bias_bounds)?;
    if let Some(current) = &state.current {
        validate_sensor_configuration(current, bias_bounds)?;
        if !matches!(
            state.current_origin,
            crate::wire::ValueOrigin::ApplicationShadow | crate::wire::ValueOrigin::DeviceReadback
        ) {
            return Err(ConfigurationError::InvalidField("current origin"));
        }
    } else if state.current_origin != crate::wire::ValueOrigin::Unknown {
        return Err(ConfigurationError::InvalidField("absent current origin"));
    }
    if let Some(applied) = &state.applied {
        validate_sensor_configuration(applied, bias_bounds)?;
        if !matches!(
            state.applied_origin,
            crate::wire::ValueOrigin::ApplicationShadow | crate::wire::ValueOrigin::DeviceReadback
        ) {
            return Err(ConfigurationError::InvalidField("applied origin"));
        }
    } else if state.applied_origin != crate::wire::ValueOrigin::Unknown {
        return Err(ConfigurationError::InvalidField("absent applied origin"));
    }
    if matches!(
        state.apply_status,
        crate::wire::ApplyStatus::AppliedUnverified | crate::wire::ApplyStatus::VerifiedReadback
    ) && (state.acknowledged_request_id != state.request_id || state.applied.is_none())
    {
        return Err(ConfigurationError::InvalidAcknowledgement);
    }
    if state.apply_status == crate::wire::ApplyStatus::VerifiedReadback
        && (state.applied_origin != crate::wire::ValueOrigin::DeviceReadback
            || state.readback_mode != crate::wire::ReadbackMode::DeviceReadback)
    {
        return Err(ConfigurationError::InvalidField(
            "verified readback provenance",
        ));
    }
    Ok(())
}

fn validate_configuration_recording_and_transport(
    state: &ConfigurationState,
) -> Result<(), ConfigurationError> {
    if state.recording.session_generation != 0
        && state.recording.session_generation != state.session_generation
    {
        return Err(ConfigurationError::InvalidGeneration);
    }
    validate_transport_options(&state.transport)
}

pub(crate) fn validate_configuration_request(
    state: &ConfigurationState,
) -> Result<(), ConfigurationError> {
    validate_configuration_identity(state, None, None)?;
    validate_configuration_recording_and_transport(state)
}

pub(crate) fn validate_configuration_response(
    state: &ConfigurationState,
    expected_generation: Option<u64>,
    last_request_id: Option<u64>,
    bias_bounds: Option<&BiasBoundsTable>,
) -> Result<(), ConfigurationError> {
    validate_configuration_identity(state, expected_generation, last_request_id)?;
    validate_configuration_sensor_state(state, bias_bounds)?;
    validate_configuration_recording_and_transport(state)
}

pub fn validate_configuration_state(
    state: &ConfigurationState,
    expected_generation: Option<u64>,
    last_request_id: Option<u64>,
    bias_bounds: Option<&BiasBoundsTable>,
) -> Result<(), ConfigurationError> {
    validate_configuration_identity(state, expected_generation, last_request_id)?;
    validate_configuration_sensor_state(state, bias_bounds)?;
    validate_configuration_recording_and_transport(state)
}
