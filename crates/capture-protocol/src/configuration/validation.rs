use std::collections::BTreeMap;

use native_stream_types::EVK4_PIXEL_MASK_PROFILE;

use crate::configuration::capabilities::capability_profile_supported;
use crate::configuration::model::{
    CONFIGURATION_SCHEMA_VERSION, ConfigurationError, ConfigurationState,
    DeviceSensorConfiguration, Evk4DeviceCapabilities, TransportOptions,
};
use crate::pixel_profile;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BiasField {
    Pr,
    Fo,
    Hpf,
    DiffOn,
    Diff,
    DiffOff,
    Inv,
    Refr,
    Reqpuy,
    Reqpux,
    Sendreqpdy,
    Unknown1,
    Unknown2,
}

impl BiasField {
    pub const ALL: [Self; 13] = [
        Self::Pr,
        Self::Fo,
        Self::Hpf,
        Self::DiffOn,
        Self::Diff,
        Self::DiffOff,
        Self::Inv,
        Self::Refr,
        Self::Reqpuy,
        Self::Reqpux,
        Self::Sendreqpdy,
        Self::Unknown1,
        Self::Unknown2,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Pr => "pr",
            Self::Fo => "fo",
            Self::Hpf => "hpf",
            Self::DiffOn => "diff_on",
            Self::Diff => "diff",
            Self::DiffOff => "diff_off",
            Self::Inv => "inv",
            Self::Refr => "refr",
            Self::Reqpuy => "reqpuy",
            Self::Reqpux => "reqpux",
            Self::Sendreqpdy => "sendreqpdy",
            Self::Unknown1 => "unknown_1",
            Self::Unknown2 => "unknown_2",
        }
    }

    pub const fn attribute_number(self) -> u16 {
        match self {
            Self::Pr => 1,
            Self::Fo => 2,
            Self::Hpf => 3,
            Self::DiffOn => 4,
            Self::Diff => 5,
            Self::DiffOff => 6,
            Self::Inv => 7,
            Self::Refr => 8,
            Self::Reqpuy => 9,
            Self::Reqpux => 10,
            Self::Sendreqpdy => 11,
            Self::Unknown1 => 12,
            Self::Unknown2 => 13,
        }
    }

    pub fn from_attribute_number(number: u16) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|field| field.attribute_number() == number)
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|field| field.name() == name)
    }

    pub const fn value(self, biases: &crate::configuration::Biases) -> i16 {
        match self {
            Self::Pr => biases.pr,
            Self::Fo => biases.fo,
            Self::Hpf => biases.hpf,
            Self::DiffOn => biases.diff_on,
            Self::Diff => biases.diff,
            Self::DiffOff => biases.diff_off,
            Self::Inv => biases.inv,
            Self::Refr => biases.refr,
            Self::Reqpuy => biases.reqpuy,
            Self::Reqpux => biases.reqpux,
            Self::Sendreqpdy => biases.sendreqpdy,
            Self::Unknown1 => biases.unknown_1,
            Self::Unknown2 => biases.unknown_2,
        }
    }

    pub const fn set(self, biases: &mut crate::configuration::Biases, value: i16) {
        match self {
            Self::Pr => biases.pr = value,
            Self::Fo => biases.fo = value,
            Self::Hpf => biases.hpf = value,
            Self::DiffOn => biases.diff_on = value,
            Self::Diff => biases.diff = value,
            Self::DiffOff => biases.diff_off = value,
            Self::Inv => biases.inv = value,
            Self::Refr => biases.refr = value,
            Self::Reqpuy => biases.reqpuy = value,
            Self::Reqpux => biases.reqpux = value,
            Self::Sendreqpdy => biases.sendreqpdy = value,
            Self::Unknown1 => biases.unknown_1 = value,
            Self::Unknown2 => biases.unknown_2 = value,
        }
    }
}

pub(crate) fn bias_attribute_name(id: u16) -> Result<&'static str, ConfigurationError> {
    BiasField::from_attribute_number(id)
        .map(BiasField::name)
        .ok_or(ConfigurationError::InvalidField(
            "unknown bias attribute identifier",
        ))
}

fn validate_pixel_mask(mask: &[u64]) -> Result<(), ConfigurationError> {
    if mask.len() != EVK4_PIXEL_MASK_PROFILE.word_count {
        return Err(ConfigurationError::InvalidMaskLength("pixel_mask"));
    }
    pixel_profile::validate_mask_entries(EVK4_PIXEL_MASK_PROFILE, mask)
        .map_err(|_| ConfigurationError::BoundsViolation("pixel_mask.entry"))
}

pub fn validate_sensor_configuration(
    config: &DeviceSensorConfiguration,
    bias_bounds: Option<&BTreeMap<&'static str, (i16, i16)>>,
) -> Result<(), ConfigurationError> {
    for field in BiasField::ALL {
        let value = field.value(&config.biases);
        if let Some((minimum, maximum)) = bias_bounds.and_then(|bounds| bounds.get(field.name())) {
            if minimum > maximum {
                return Err(ConfigurationError::InvalidField("bias bounds"));
            }
            if value < *minimum || value > *maximum {
                return Err(ConfigurationError::BoundsViolation("bias"));
            }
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
    bias_bounds: Option<&BTreeMap<&'static str, (i16, i16)>>,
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
    bias_bounds: Option<&BTreeMap<&'static str, (i16, i16)>>,
) -> Result<(), ConfigurationError> {
    validate_configuration_identity(state, expected_generation, last_request_id)?;
    validate_configuration_sensor_state(state, bias_bounds)?;
    validate_configuration_recording_and_transport(state)
}

pub fn validate_configuration_state(
    state: &ConfigurationState,
    expected_generation: Option<u64>,
    last_request_id: Option<u64>,
    bias_bounds: Option<&BTreeMap<&'static str, (i16, i16)>>,
) -> Result<(), ConfigurationError> {
    validate_configuration_identity(state, expected_generation, last_request_id)?;
    validate_configuration_sensor_state(state, bias_bounds)?;
    validate_configuration_recording_and_transport(state)
}
