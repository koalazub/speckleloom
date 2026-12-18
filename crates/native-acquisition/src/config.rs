use std::fmt;

use capture_protocol_core::configuration::{self, NATIVE_DRIVER_PROFILE};
pub use capture_protocol_core::configuration::{
    BiasField, ConfigurationState, DeviceSensorConfiguration, RecordingState, RingConfiguration,
    SensorMaskField, TransportOptions, VisualizationSettings,
};
use capture_protocol_core::wire;

use crate::display_policy::DisplayPolicy;

pub const MIN_DISPLAY_TARGET_FPS: u16 = 1;
pub const MAX_DISPLAY_TARGET_FPS: u16 = 240;
pub const MIN_DISPLAY_ACCUMULATION_MS: u32 = 1;
pub const MAX_DISPLAY_ACCUMULATION_MS: u32 = 10_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigurationError {
    InvalidSensorConfiguration(configuration::ConfigurationError),
    RegisterOutOfRange { field: BiasField },
    BiasOutOfBounds { field: BiasField },
    BiasNotWritable { field: BiasField },
    UnsupportedClock { clock: wire::ClockValue },
    RequiresReopen,
    RateLimiterExceedsRegister,
    Evk4Capabilities(configuration::ConfigurationError),
    Evk3HdCapabilities(configuration::ConfigurationError),
    TargetFpsOutOfRange { actual: u16 },
    AccumulationMsOutOfRange { actual: u32 },
    UnknownSamplingPolicy,
    UnknownDisplayMode,
    DisplayPresetUnsupported(crate::display_policy::DisplayPolicyError),
    InitialState(configuration::ConfigurationError),
    MissingInitialSensorConfiguration,
    SessionGenerationExhausted,
    SessionGenerationZero,
    ReopenGenerationNotFresh,
    InvalidRequestId,
}

impl fmt::Display for ConfigurationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSensorConfiguration(error) => {
                write!(formatter, "invalid native sensor configuration: {error}")
            }
            Self::RegisterOutOfRange { field } => write!(
                formatter,
                "invalid native sensor configuration: {} raw register value must fit u8 (0..=255)",
                field.path()
            ),
            Self::BiasOutOfBounds { field } => write!(
                formatter,
                "invalid native sensor configuration: EVK4 {field:?} bias is outside the supported bounds"
            ),
            Self::BiasNotWritable { field } => write!(
                formatter,
                "invalid native sensor configuration: EVK4 {field:?} bias is not user-writable"
            ),
            Self::UnsupportedClock { clock } => write!(
                formatter,
                "invalid native sensor configuration: EVK4 clock mode {clock:?} is not supported"
            ),
            Self::RequiresReopen => formatter.write_str(
                "invalid native sensor configuration: EVK4 external trigger, clock and event-rate control require reopen",
            ),
            Self::RateLimiterExceedsRegister => formatter.write_str(
                "invalid native sensor configuration: rate_limiter.maximum_events_per_period must fit 22 bits",
            ),
            Self::Evk4Capabilities(error) => {
                write!(formatter, "could not describe native EVK4 capabilities: {error}")
            }
            Self::Evk3HdCapabilities(error) => {
                write!(formatter, "could not describe native EVK3 HD capabilities: {error}")
            }
            Self::TargetFpsOutOfRange { actual } => write!(
                formatter,
                "native display target FPS must be between {MIN_DISPLAY_TARGET_FPS} and {MAX_DISPLAY_TARGET_FPS} (received {actual})"
            ),
            Self::AccumulationMsOutOfRange { actual } => write!(
                formatter,
                "native display accumulation must be between {MIN_DISPLAY_ACCUMULATION_MS} and {MAX_DISPLAY_ACCUMULATION_MS} ms (received {actual})"
            ),
            Self::UnknownSamplingPolicy => {
                formatter.write_str("native display only supports replace-latest sampling")
            }
            Self::UnknownDisplayMode => formatter.write_str("unknown native display mode"),
            Self::DisplayPresetUnsupported(error) => {
                write!(formatter, "native display preset is unsupported: {error}")
            }
            Self::InitialState(error) => {
                write!(formatter, "invalid initial native camera state: {error}")
            }
            Self::MissingInitialSensorConfiguration => formatter.write_str(
                "this native camera model has no shared EVK4 configuration schema",
            ),
            Self::SessionGenerationExhausted => {
                formatter.write_str("native camera session generation is exhausted")
            }
            Self::SessionGenerationZero => {
                formatter.write_str("native camera session generation must be nonzero")
            }
            Self::ReopenGenerationNotFresh => {
                formatter.write_str("reopened camera session generation must be fresh")
            }
            Self::InvalidRequestId => formatter.write_str("configuration request ID must be nonzero"),
        }
    }
}

impl std::error::Error for ConfigurationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidSensorConfiguration(error) => Some(error),
            Self::Evk4Capabilities(error) => Some(error),
            Self::Evk3HdCapabilities(error) => Some(error),
            Self::DisplayPresetUnsupported(error) => Some(error),
            Self::InitialState(error) => Some(error),
            _ => None,
        }
    }
}

impl From<ConfigurationError> for String {
    fn from(error: ConfigurationError) -> Self {
        error.to_string()
    }
}

impl From<configuration::ConfigurationError> for ConfigurationError {
    fn from(error: configuration::ConfigurationError) -> Self {
        Self::InvalidSensorConfiguration(error)
    }
}

pub fn session_generation_from_nanoseconds(unix_ns: u64) -> u64 {
    unix_ns.max(1)
}

pub fn next_session_generation(previous: u64, now_unix_ns: u64) -> Result<u64, ConfigurationError> {
    let minimum = previous
        .checked_add(1)
        .ok_or(ConfigurationError::SessionGenerationExhausted)?;
    Ok(session_generation_from_nanoseconds(now_unix_ns).max(minimum))
}

pub fn native_transport_options() -> TransportOptions {
    TransportOptions {
        iterator_timeout_seconds: Some(0.1),
        raw: false,
        serial_selector: None,
        address_selector: None,
        ring: RingConfiguration {
            buffer_length: 32 * 1024,
            ring_length: 4096,
            parallel_submissions: 32,
        },
        iterator_maximum_raw_packets: 0,
    }
}

pub fn validate_visualization_settings(
    settings: &VisualizationSettings,
) -> Result<(), ConfigurationError> {
    if !(MIN_DISPLAY_TARGET_FPS..=MAX_DISPLAY_TARGET_FPS).contains(&settings.target_fps) {
        return Err(ConfigurationError::TargetFpsOutOfRange {
            actual: settings.target_fps,
        });
    }
    if !(MIN_DISPLAY_ACCUMULATION_MS..=MAX_DISPLAY_ACCUMULATION_MS)
        .contains(&settings.accumulation_ms)
    {
        return Err(ConfigurationError::AccumulationMsOutOfRange {
            actual: settings.accumulation_ms,
        });
    }
    if settings.sampling_policy != wire::VisualizationSamplingPolicy::ReplaceLatest {
        return Err(ConfigurationError::UnknownSamplingPolicy);
    }
    match settings.display_mode {
        wire::DisplayMode::Manual | wire::DisplayMode::Automatic => {}
    }
    DisplayPolicy::try_for_preset(settings.display_preset)
        .map_err(ConfigurationError::DisplayPresetUnsupported)?;
    Ok(())
}

pub fn evk4_capabilities() -> Result<configuration::Evk4DeviceCapabilities, ConfigurationError> {
    let defaults = configuration::Biases::native_evk4_default();
    let capabilities = configuration::evk4_device_capabilities_with_bias_defaults(
        NATIVE_DRIVER_PROFILE.version,
        None,
        &defaults,
    )
    .map_err(ConfigurationError::Evk4Capabilities)?;
    if capabilities.model != wire::DeviceModel::PropheseeEvk4
        || !NATIVE_DRIVER_PROFILE.matches(&capabilities.driver_name, &capabilities.driver_version)
    {
        return Err(ConfigurationError::Evk4Capabilities(
            configuration::ConfigurationError::UnsupportedModel,
        ));
    }
    Ok(capabilities)
}

pub fn evk3_hd_capabilities() -> Result<configuration::DeviceCapabilities, ConfigurationError> {
    configuration::evk3_hd_device_capabilities(NATIVE_DRIVER_PROFILE.version)
        .map_err(ConfigurationError::Evk3HdCapabilities)
}

pub fn initial_state_from_sensor(
    sensor: &DeviceSensorConfiguration,
    generation: u64,
    accumulation_ms: u32,
    target_fps: u16,
) -> Result<ConfigurationState, ConfigurationError> {
    if generation == 0 {
        return Err(ConfigurationError::SessionGenerationZero);
    }
    let state = ConfigurationState {
        session_generation: generation,
        request_id: 1,
        requested: sensor.clone(),
        current: Some(sensor.clone()),
        current_origin: wire::ValueOrigin::ApplicationShadow,
        applied: Some(sensor.clone()),
        applied_origin: wire::ValueOrigin::ApplicationShadow,
        apply_status: wire::ApplyStatus::AppliedUnverified,
        readback_mode: wire::ReadbackMode::Unavailable,
        acknowledged_request_id: 1,
        transport: native_transport_options(),
        visualization: VisualizationSettings {
            accumulation_ms,
            target_fps,
            ..VisualizationSettings::default()
        },
        recording: RecordingState {
            phase: wire::RecordingPhase::Idle,
            output_path: None,
            session_generation: generation,
            sensor_configuration_policy: wire::SensorConfigurationPolicy::FreezeDuringRecording,
        },
        error: None,
    };
    validate_visualization_settings(&state.visualization)?;
    configuration::validate_configuration_state(&state, None, None, None)
        .map_err(ConfigurationError::InitialState)?;
    Ok(state)
}

pub fn reopened_state_from_sensor(
    sensor: &DeviceSensorConfiguration,
    previous: &ConfigurationState,
    generation: u64,
) -> Result<ConfigurationState, ConfigurationError> {
    if generation <= previous.session_generation {
        return Err(ConfigurationError::ReopenGenerationNotFresh);
    }
    let mut state = initial_state_from_sensor(
        sensor,
        generation,
        previous.visualization.accumulation_ms,
        previous.visualization.target_fps,
    )?;
    state.transport = previous.transport.clone();
    state.visualization = previous.visualization.clone();
    Ok(state)
}

struct PreservedShadow {
    current: Option<DeviceSensorConfiguration>,
    current_origin: wire::ValueOrigin,
    applied: Option<DeviceSensorConfiguration>,
    applied_origin: wire::ValueOrigin,
    recording: RecordingState,
}

impl PreservedShadow {
    fn from_previous(previous: &ConfigurationState) -> Self {
        Self {
            current: previous.current.clone(),
            current_origin: previous.current_origin,
            applied: previous.applied.clone(),
            applied_origin: previous.applied_origin,
            recording: previous.recording.clone(),
        }
    }

    fn restore(self, state: &mut ConfigurationState) {
        state.current = self.current;
        state.current_origin = self.current_origin;
        state.applied = self.applied;
        state.applied_origin = self.applied_origin;
        state.recording = self.recording;
    }
}

enum ShadowTransition {
    Rejected(String),
    Pending,
    Failed(String),
    DriverCallReturned,
    UnchangedSensor,
}

fn preserve_shadow_fields(
    mut requested: ConfigurationState,
    previous: &ConfigurationState,
    transition: ShadowTransition,
) -> ConfigurationState {
    let request_id = requested.request_id;
    PreservedShadow::from_previous(previous).restore(&mut requested);
    let (readback_mode, acknowledged_request_id, apply_status, error, restore_requested) =
        match transition {
            ShadowTransition::Rejected(error) => (
                previous.readback_mode,
                previous.acknowledged_request_id,
                wire::ApplyStatus::Rejected,
                Some(error),
                true,
            ),
            ShadowTransition::Pending => (
                wire::ReadbackMode::Unavailable,
                previous.acknowledged_request_id,
                wire::ApplyStatus::Pending,
                None,
                false,
            ),
            ShadowTransition::Failed(error) => (
                wire::ReadbackMode::Unavailable,
                previous.acknowledged_request_id,
                wire::ApplyStatus::Failed,
                Some(error),
                false,
            ),
            ShadowTransition::DriverCallReturned => (
                wire::ReadbackMode::Unavailable,
                previous.acknowledged_request_id,
                wire::ApplyStatus::DriverCallReturned,
                None,
                false,
            ),
            ShadowTransition::UnchangedSensor => (
                previous.readback_mode,
                request_id,
                wire::ApplyStatus::AppliedUnverified,
                None,
                false,
            ),
        };
    if restore_requested {
        requested.requested = previous.requested.clone();
        requested.transport = previous.transport.clone();
        requested.visualization = previous.visualization.clone();
    }
    requested.readback_mode = readback_mode;
    requested.acknowledged_request_id = acknowledged_request_id;
    requested.apply_status = apply_status;
    requested.error = error;
    requested
}

pub fn rejected_state(
    requested: ConfigurationState,
    previous: &ConfigurationState,
    error: String,
) -> ConfigurationState {
    preserve_shadow_fields(requested, previous, ShadowTransition::Rejected(error))
}

pub fn pending_state(
    requested: ConfigurationState,
    previous: &ConfigurationState,
) -> ConfigurationState {
    preserve_shadow_fields(requested, previous, ShadowTransition::Pending)
}

pub fn failed_state(
    requested: ConfigurationState,
    previous: &ConfigurationState,
    error: String,
) -> ConfigurationState {
    preserve_shadow_fields(requested, previous, ShadowTransition::Failed(error))
}

pub fn driver_call_returned_state(
    requested: ConfigurationState,
    previous: &ConfigurationState,
) -> ConfigurationState {
    preserve_shadow_fields(requested, previous, ShadowTransition::DriverCallReturned)
}

pub fn unchanged_sensor_state(
    requested: ConfigurationState,
    previous: &ConfigurationState,
) -> ConfigurationState {
    preserve_shadow_fields(requested, previous, ShadowTransition::UnchangedSensor)
}

#[cfg(test)]
mod tests {
    use super::{
        ConfigurationError, DeviceSensorConfiguration, configuration, driver_call_returned_state,
        failed_state, initial_state_from_sensor, native_transport_options, next_session_generation,
        pending_state, rejected_state, unchanged_sensor_state, validate_visualization_settings,
    };
    use capture_protocol_core::configuration::{
        ConfigurationState, RateLimiter, VisualizationSettings,
    };
    use capture_protocol_core::wire;

    fn baseline_state() -> ConfigurationState {
        initial_state_from_sensor(&DeviceSensorConfiguration::default(), 73, 50, 120).unwrap()
    }

    #[test]
    fn session_generation_is_strictly_fresh_and_exhaustion_is_typed() {
        assert_eq!(next_session_generation(73, 0).unwrap(), 74);
        assert_eq!(next_session_generation(73, 1_000).unwrap(), 1_000);
        assert_eq!(
            next_session_generation(u64::MAX, 0),
            Err(ConfigurationError::SessionGenerationExhausted)
        );
        assert_eq!(
            initial_state_from_sensor(&DeviceSensorConfiguration::default(), 0, 50, 120),
            Err(ConfigurationError::SessionGenerationZero)
        );
    }

    #[test]
    fn rejected_pending_failed_and_returned_transitions_preserve_applied_shadow() {
        let previous = baseline_state();
        let mut draft = previous.clone();
        draft.request_id = 2;
        draft.requested.clock = wire::ClockValue::External;
        draft.requested.enable_external_trigger = false;
        draft.requested.rate_limiter = Some(RateLimiter {
            reference_period_us: 31,
            maximum_events_per_period: 4_000_000,
        });
        let failed = failed_state(draft.clone(), &previous, "configured open failed".into());
        assert_eq!(failed.apply_status, wire::ApplyStatus::Failed);
        assert_eq!(failed.requested, draft.requested);
        assert_eq!(failed.applied, previous.applied);
        assert_eq!(failed.current, previous.current);
        assert_eq!(
            failed.acknowledged_request_id,
            previous.acknowledged_request_id
        );
        assert_eq!(failed.readback_mode, wire::ReadbackMode::Unavailable);

        let mut display_draft = previous.clone();
        display_draft.request_id = 3;
        display_draft.visualization.accumulation_ms = 25;
        let rejected = rejected_state(display_draft, &previous, "bad display".into());
        assert_eq!(rejected.apply_status, wire::ApplyStatus::Rejected);
        assert_eq!(rejected.visualization, previous.visualization);
        assert_eq!(rejected.requested, previous.requested);

        let mut sensor_draft = previous.clone();
        sensor_draft.request_id = 4;
        sensor_draft.requested.biases.fo = 84;
        let pending = pending_state(sensor_draft, &previous);
        assert_eq!(pending.apply_status, wire::ApplyStatus::Pending);
        assert_eq!(pending.current, previous.current);
        let returned = driver_call_returned_state(pending, &previous);
        assert_eq!(returned.apply_status, wire::ApplyStatus::DriverCallReturned);
        assert_eq!(returned.acknowledged_request_id, 1);
        assert_eq!(returned.applied, previous.applied);
        assert!(
            !configuration::encode_configuration_state(&returned)
                .unwrap()
                .is_empty()
        );
        let decoded = capture_protocol_core::configuration::decode_configuration_state(
            &capture_protocol_core::configuration::encode_configuration_state(&returned).unwrap(),
            Some(73),
            Some(1),
            None,
        )
        .unwrap();
        assert_eq!(decoded, returned);
    }

    #[test]
    fn unchanged_sensor_tracks_request_and_visualization_only() {
        let mut previous = baseline_state();
        previous.recording.phase = wire::RecordingPhase::Recording;
        previous.recording.output_path = Some("trial.mcap".into());
        let mut requested = previous.clone();
        requested.request_id = 2;
        requested.visualization.display_mode = wire::DisplayMode::Automatic;
        requested.visualization.display_preset = wire::DisplayPreset::Detail;
        validate_visualization_settings(&requested.visualization).unwrap();
        let expected_visualization = requested.visualization.clone();
        let response = unchanged_sensor_state(requested, &previous);
        assert_eq!(response.acknowledged_request_id, 2);
        assert_eq!(response.readback_mode, wire::ReadbackMode::Unavailable);
        assert_eq!(response.apply_status, wire::ApplyStatus::AppliedUnverified);
        assert_eq!(response.visualization, expected_visualization);
        assert_eq!(response.recording, previous.recording);
        assert_eq!(response.requested, previous.requested);
        assert_eq!(response.transport, native_transport_options());
    }

    #[test]
    fn visualization_validation_rejects_invalid_targets_and_sampling() {
        let mut settings = VisualizationSettings {
            target_fps: 0,
            ..VisualizationSettings::default()
        };
        assert_eq!(
            validate_visualization_settings(&settings),
            Err(ConfigurationError::TargetFpsOutOfRange { actual: 0 })
        );
        settings.target_fps = 241;
        assert!(matches!(
            validate_visualization_settings(&settings),
            Err(ConfigurationError::TargetFpsOutOfRange { .. })
        ));
        settings.target_fps = 30;
        settings.accumulation_ms = 0;
        assert_eq!(
            validate_visualization_settings(&settings),
            Err(ConfigurationError::AccumulationMsOutOfRange { actual: 0 })
        );
        settings.accumulation_ms = 25;
        settings.sampling_policy = wire::VisualizationSamplingPolicy::FixedRate;
        assert_eq!(
            validate_visualization_settings(&settings),
            Err(ConfigurationError::UnknownSamplingPolicy)
        );
    }
}
