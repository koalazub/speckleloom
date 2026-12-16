use native_stream_types::EVK4_PIXEL_MASK_PROFILE;

use crate::configuration::bias::{BiasBoundsTable, BiasField};
use crate::configuration::capabilities::capability_profile_supported;
use crate::configuration::model::{
    CONFIGURATION_SCHEMA_VERSION, ConfigurationError, ConfigurationState,
    DeviceSensorConfiguration, Evk4DeviceCapabilities, FieldError, FieldProblem, TransportOptions,
};
use crate::pixel_profile;

fn validate_pixel_mask(mask: &[u64]) -> Result<(), ConfigurationError> {
    if mask.len() != EVK4_PIXEL_MASK_PROFILE.word_count {
        return Err(ConfigurationError::InvalidMaskLength("pixel_mask"));
    }
    pixel_profile::validate_mask_entries(EVK4_PIXEL_MASK_PROFILE, mask)
        .map_err(|_| ConfigurationError::BoundsViolation("pixel_mask.entry"))
}

pub fn validate_sensor_configuration(
    config: &DeviceSensorConfiguration,
    bias_bounds: Option<&BiasBoundsTable>,
) -> Result<(), ConfigurationError> {
    for field in BiasField::ALL {
        let Some(bounds) = bias_bounds.and_then(|table| table.get(field)) else {
            continue;
        };
        let actual = field.value(&config.biases);
        if !bounds.contains(actual) {
            return Err(ConfigurationError::Field(FieldError::new(
                crate::configuration::model::FieldIdentity::Bias(field),
                FieldProblem::OutOfBounds {
                    minimum: bounds.minimum(),
                    maximum: bounds.maximum(),
                    actual,
                },
            )));
        }
    }
    for (name, mask, expected) in [
        ("x_mask", &config.x_mask, 20),
        ("y_mask", &config.y_mask, 12),
    ] {
        if mask.len() != expected {
            return Err(ConfigurationError::InvalidMaskLength(name));
        }
    }
    if config.pixel_mask.len() != EVK4_PIXEL_MASK_PROFILE.word_count {
        return Err(ConfigurationError::InvalidMaskLength("pixel_mask"));
    }
    if config.y_mask[11] >> 16 != 0 {
        return Err(ConfigurationError::BoundsViolation(
            "y_mask.sensor_geometry",
        ));
    }
    validate_pixel_mask(&config.pixel_mask)?;
    if let Some(limiter) = &config.rate_limiter
        && !(1..=200).contains(&limiter.reference_period_us)
    {
        return Err(ConfigurationError::BoundsViolation(
            "rate_limiter.reference_period_us",
        ));
    }
    Ok(())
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

    if !matches!(
        after.clock,
        crate::wire::ClockValue::Internal
            | crate::wire::ClockValue::InternalWithOutputEnabled
            | crate::wire::ClockValue::External
    ) {
        return Err(ConfigurationError::InvalidField("clock value"));
    }
    validate_sensor_configuration(after, None)?;
    if after
        .rate_limiter
        .as_ref()
        .is_some_and(|limiter| limiter.maximum_events_per_period > ((1u32 << 22) - 1))
    {
        return Err(ConfigurationError::BoundsViolation(
            "rate_limiter.maximum_events_per_period",
        ));
    }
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
