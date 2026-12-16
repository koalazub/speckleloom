use crate::configuration::{
    self, BiasBounds, BiasField, Biases, ConfigurationState, DeviceSensorConfiguration,
    RateLimiter, RecordingState, TransportOptions, VisualizationSettings,
};
use crate::wire;
use native_camera::{
    NativeCamera, NativeRateLimiter, NativeSensorBiases, NativeSensorClock,
    NativeSensorConfiguration,
};
use std::{
    fmt,
    time::{SystemTime, UNIX_EPOCH},
};

#[path = "device_profile.rs"]
mod device_profile;

use device_profile::{
    DRIVER_NAME, DRIVER_VERSION, MAX_RATE_LIMITER_EVENTS, MAX_RATE_LIMITER_PERIOD_US,
    MIN_RATE_LIMITER_PERIOD_US, PIXEL_MASK_WORDS, X_MASK_WORDS, Y_MASK_WORDS,
};

const MIN_DISPLAY_TARGET_FPS: u16 = 1;
const MAX_DISPLAY_TARGET_FPS: u16 = 240;
const MIN_DISPLAY_ACCUMULATION_MS: u32 = 1;
const MAX_DISPLAY_ACCUMULATION_MS: u32 = native_preview::MAX_ACCUMULATION_MS;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigurationError {
    InvalidSensorConfiguration(configuration::ConfigurationError),
    RegisterOutOfRange {
        field: BiasField,
    },
    MaskWordCount {
        field: &'static str,
        expected: usize,
    },
    RateLimiterExceedsRegister,
    UnknownClockValue,
    Evk4Capabilities(configuration::ConfigurationError),
    Evk3HdCapabilities(configuration::ConfigurationError),
    TargetFpsOutOfRange {
        actual: u16,
    },
    AccumulationMsOutOfRange {
        actual: u32,
    },
    UnknownSamplingPolicy,
    UnknownDisplayMode,
    DisplayPresetUnsupported(String),
    InitialState(configuration::ConfigurationError),
    MissingInitialSensorConfiguration,
    SessionGenerationExhausted,
    SessionGenerationZero,
    ReopenGenerationNotFresh,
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
            Self::MaskWordCount { field, expected } => {
                write!(formatter, "{field} requires exactly {expected} 64-bit words")
            }
            Self::RateLimiterExceedsRegister => formatter.write_str(
                "invalid native sensor configuration: rate_limiter.maximum_events_per_period must fit 22 bits",
            ),
            Self::UnknownClockValue => formatter.write_str("unknown EVK4 clock value"),
            Self::Evk4Capabilities(error) => {
                write!(
                    formatter,
                    "could not describe native EVK4 capabilities: {error}"
                )
            }
            Self::Evk3HdCapabilities(error) => {
                write!(
                    formatter,
                    "could not describe native EVK3 HD capabilities: {error}"
                )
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
            Self::DisplayPresetUnsupported(error) => formatter.write_str(error),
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
        }
    }
}

impl std::error::Error for ConfigurationError {}

impl From<ConfigurationError> for String {
    fn from(error: ConfigurationError) -> Self {
        error.to_string()
    }
}

pub fn session_generation() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos().min(u64::MAX as u128) as u64)
        .unwrap_or(1)
        .max(1)
}

fn next_session_generation_checked(previous: u64) -> Result<u64, ConfigurationError> {
    let minimum = previous
        .checked_add(1)
        .ok_or(ConfigurationError::SessionGenerationExhausted)?;
    Ok(session_generation().max(minimum))
}

pub fn next_session_generation(previous: u64) -> Result<u64, String> {
    next_session_generation_checked(previous).map_err(String::from)
}

fn register_value(field: BiasField, value: i16) -> Result<u8, ConfigurationError> {
    if !BiasBounds::unsigned_byte().contains(value) {
        return Err(ConfigurationError::RegisterOutOfRange { field });
    }
    match u8::try_from(value) {
        Ok(register) => Ok(register),
        Err(_) => Err(ConfigurationError::RegisterOutOfRange { field }),
    }
}

fn fixed_words<const N: usize>(
    name: &'static str,
    words: &[u64],
) -> Result<[u64; N], ConfigurationError> {
    words
        .try_into()
        .map_err(|_| ConfigurationError::MaskWordCount {
            field: name,
            expected: N,
        })
}

fn native_bias_value(biases: &NativeSensorBiases, field: BiasField) -> u8 {
    match field {
        BiasField::Pr => biases.pr,
        BiasField::Fo => biases.fo,
        BiasField::Hpf => biases.hpf,
        BiasField::DiffOn => biases.diff_on,
        BiasField::Diff => biases.diff,
        BiasField::DiffOff => biases.diff_off,
        BiasField::Inv => biases.inv,
        BiasField::Refr => biases.refr,
        BiasField::Reqpuy => biases.reqpuy,
        BiasField::Reqpux => biases.reqpux,
        BiasField::Sendreqpdy => biases.sendreqpdy,
        BiasField::Unknown1 => biases.unknown_1,
        BiasField::Unknown2 => biases.unknown_2,
    }
}

fn set_native_bias(biases: &mut NativeSensorBiases, field: BiasField, value: u8) {
    match field {
        BiasField::Pr => biases.pr = value,
        BiasField::Fo => biases.fo = value,
        BiasField::Hpf => biases.hpf = value,
        BiasField::DiffOn => biases.diff_on = value,
        BiasField::Diff => biases.diff = value,
        BiasField::DiffOff => biases.diff_off = value,
        BiasField::Inv => biases.inv = value,
        BiasField::Refr => biases.refr = value,
        BiasField::Reqpuy => biases.reqpuy = value,
        BiasField::Reqpux => biases.reqpux = value,
        BiasField::Sendreqpdy => biases.sendreqpdy = value,
        BiasField::Unknown1 => biases.unknown_1 = value,
        BiasField::Unknown2 => biases.unknown_2 = value,
    }
}

fn application_biases(biases: &NativeSensorBiases) -> Biases {
    let mut application = Biases::default();
    for field in BiasField::ALL {
        field.set(
            &mut application,
            i16::from(native_bias_value(biases, field)),
        );
    }
    application
}

fn native_sensor_configuration_checked(
    configuration: &DeviceSensorConfiguration,
) -> Result<NativeSensorConfiguration, ConfigurationError> {
    configuration::validate_sensor_configuration(configuration, None)
        .map_err(ConfigurationError::InvalidSensorConfiguration)?;
    if configuration.rate_limiter.as_ref().is_some_and(|limiter| {
        !(MIN_RATE_LIMITER_PERIOD_US..=MAX_RATE_LIMITER_PERIOD_US)
            .contains(&limiter.reference_period_us)
    }) {
        return Err(ConfigurationError::InvalidSensorConfiguration(
            configuration::ConfigurationError::BoundsViolation("rate_limiter.reference_period_us"),
        ));
    }
    if configuration
        .rate_limiter
        .as_ref()
        .is_some_and(|limiter| limiter.maximum_events_per_period > MAX_RATE_LIMITER_EVENTS)
    {
        return Err(ConfigurationError::RateLimiterExceedsRegister);
    }
    let mut native_biases = NativeSensorConfiguration::evk4_default().biases;
    for field in BiasField::ALL {
        let value = register_value(field, field.value(&configuration.biases))?;
        set_native_bias(&mut native_biases, field, value);
    }
    Ok(NativeSensorConfiguration {
        biases: native_biases,
        x_mask: fixed_words::<X_MASK_WORDS>("x_mask", &configuration.x_mask)?,
        y_mask: fixed_words::<Y_MASK_WORDS>("y_mask", &configuration.y_mask)?,
        pixel_mask: fixed_words::<PIXEL_MASK_WORDS>("pixel_mask", &configuration.pixel_mask)?,
        mask_intersection_only: configuration.mask_intersection_only,
        enable_external_trigger: configuration.enable_external_trigger,
        clock: match configuration.clock {
            wire::ClockValue::Internal => NativeSensorClock::Internal,
            wire::ClockValue::InternalWithOutputEnabled => {
                NativeSensorClock::InternalWithOutputEnabled
            }
            wire::ClockValue::External => NativeSensorClock::External,
        },
        rate_limiter: configuration
            .rate_limiter
            .as_ref()
            .map(|rate_limiter| NativeRateLimiter {
                reference_period_us: rate_limiter.reference_period_us,
                maximum_events_per_period: rate_limiter.maximum_events_per_period,
            }),
        enable_output: configuration.enable_output,
    })
}

pub fn native_sensor_configuration(
    configuration: &DeviceSensorConfiguration,
) -> Result<NativeSensorConfiguration, String> {
    native_sensor_configuration_checked(configuration).map_err(String::from)
}

fn application_rate_limiter(rate_limiter: &NativeRateLimiter) -> RateLimiter {
    RateLimiter {
        reference_period_us: rate_limiter.reference_period_us,
        maximum_events_per_period: rate_limiter.maximum_events_per_period,
    }
}

pub fn application_sensor_configuration(
    configuration: &NativeSensorConfiguration,
) -> DeviceSensorConfiguration {
    DeviceSensorConfiguration {
        biases: application_biases(&configuration.biases),
        x_mask: configuration.x_mask.to_vec(),
        y_mask: configuration.y_mask.to_vec(),
        pixel_mask: configuration.pixel_mask.to_vec(),
        mask_intersection_only: configuration.mask_intersection_only,
        enable_external_trigger: configuration.enable_external_trigger,
        clock: match &configuration.clock {
            NativeSensorClock::Internal => wire::ClockValue::Internal,
            NativeSensorClock::InternalWithOutputEnabled => {
                wire::ClockValue::InternalWithOutputEnabled
            }
            NativeSensorClock::External => wire::ClockValue::External,
        },
        rate_limiter: configuration
            .rate_limiter
            .as_ref()
            .map(application_rate_limiter),
        enable_output: configuration.enable_output,
    }
}

fn evk4_capabilities_checked() -> Result<configuration::Evk4DeviceCapabilities, ConfigurationError>
{
    let defaults = NativeSensorConfiguration::evk4_default();
    let capabilities = configuration::evk4_device_capabilities_with_bias_defaults(
        DRIVER_VERSION,
        None,
        &application_biases(&defaults.biases),
    )
    .map_err(ConfigurationError::Evk4Capabilities)?;
    if capabilities.model != wire::DeviceModel::PropheseeEvk4
        || capabilities.driver_name != DRIVER_NAME
        || capabilities.driver_version != DRIVER_VERSION
    {
        return Err(ConfigurationError::Evk4Capabilities(
            configuration::ConfigurationError::UnsupportedModel,
        ));
    }
    Ok(capabilities)
}

pub fn evk4_capabilities() -> Result<configuration::Evk4DeviceCapabilities, String> {
    evk4_capabilities_checked().map_err(String::from)
}

fn evk3_hd_capabilities_checked() -> Result<configuration::DeviceCapabilities, ConfigurationError> {
    configuration::evk3_hd_device_capabilities(DRIVER_VERSION)
        .map_err(ConfigurationError::Evk3HdCapabilities)
}

pub fn evk3_hd_capabilities() -> Result<configuration::DeviceCapabilities, String> {
    evk3_hd_capabilities_checked().map_err(String::from)
}

pub fn native_transport_options() -> TransportOptions {
    TransportOptions {
        iterator_timeout_seconds: Some(0.1),
        raw: false,
        serial_selector: None,
        address_selector: None,
        ring: configuration::RingConfiguration {
            buffer_length: 32 * 1024,
            ring_length: 4096,
            parallel_submissions: 32,
        },
        iterator_maximum_raw_packets: 0,
    }
}

fn validate_visualization_settings_checked(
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
    crate::native_display_policy::DisplayPolicy::for_preset(settings.display_preset)
        .map_err(ConfigurationError::DisplayPresetUnsupported)?;
    Ok(())
}

pub fn validate_visualization_settings(settings: &VisualizationSettings) -> Result<(), String> {
    validate_visualization_settings_checked(settings).map_err(String::from)
}

fn initial_configuration_state_checked(
    camera: &NativeCamera,
    generation: u64,
    accumulation_ms: u32,
    target_fps: u16,
) -> Result<ConfigurationState, ConfigurationError> {
    let sensor = camera
        .initial_sensor_configuration()
        .ok_or(ConfigurationError::MissingInitialSensorConfiguration)?;
    initial_state_from_sensor(&sensor, generation, accumulation_ms, target_fps)
}

pub fn initial_configuration_state(
    camera: &NativeCamera,
    generation: u64,
    accumulation_ms: u32,
    target_fps: u16,
) -> Result<ConfigurationState, String> {
    initial_configuration_state_checked(camera, generation, accumulation_ms, target_fps)
        .map_err(String::from)
}

fn initial_state_from_sensor(
    sensor: &NativeSensorConfiguration,
    generation: u64,
    accumulation_ms: u32,
    target_fps: u16,
) -> Result<ConfigurationState, ConfigurationError> {
    if generation == 0 {
        return Err(ConfigurationError::SessionGenerationZero);
    }
    let configuration = application_sensor_configuration(sensor);
    let state = ConfigurationState {
        session_generation: generation,
        request_id: 1,
        requested: configuration.clone(),
        current: Some(configuration.clone()),
        current_origin: wire::ValueOrigin::ApplicationShadow,
        applied: Some(configuration),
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
    validate_visualization_settings_checked(&state.visualization)?;
    configuration::validate_configuration_state(&state, None, None, None)
        .map_err(ConfigurationError::InitialState)?;
    Ok(state)
}

pub fn reopened_configuration_state(
    camera: &NativeCamera,
    previous: &ConfigurationState,
    generation: u64,
) -> Result<ConfigurationState, ConfigurationError> {
    if generation <= previous.session_generation {
        return Err(ConfigurationError::ReopenGenerationNotFresh);
    }
    let mut state = initial_configuration_state_checked(
        camera,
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
        let ConfigurationState {
            session_generation: _,
            request_id: _,
            requested: _,
            current,
            current_origin,
            applied,
            applied_origin,
            apply_status: _,
            readback_mode: _,
            acknowledged_request_id: _,
            transport: _,
            visualization: _,
            recording,
            error: _,
        } = previous;
        Self {
            current: current.clone(),
            current_origin: *current_origin,
            applied: applied.clone(),
            applied_origin: *applied_origin,
            recording: recording.clone(),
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
    use super::*;

    fn baseline_state() -> ConfigurationState {
        let sensor = DeviceSensorConfiguration::default();
        ConfigurationState {
            session_generation: 73,
            request_id: 1,
            requested: sensor.clone(),
            current: Some(sensor.clone()),
            current_origin: wire::ValueOrigin::ApplicationShadow,
            applied: Some(sensor),
            applied_origin: wire::ValueOrigin::ApplicationShadow,
            apply_status: wire::ApplyStatus::AppliedUnverified,
            readback_mode: wire::ReadbackMode::Unavailable,
            acknowledged_request_id: 1,
            transport: native_transport_options(),
            visualization: VisualizationSettings::default(),
            recording: RecordingState {
                phase: wire::RecordingPhase::Idle,
                output_path: None,
                session_generation: 73,
                sensor_configuration_policy: wire::SensorConfigurationPolicy::FreezeDuringRecording,
            },
            error: None,
        }
    }

    #[test]
    fn native_configuration_conversion_roundtrips_valid_ev4_registers_and_masks() {
        let mut application = DeviceSensorConfiguration::default();
        application.biases.fo = 83;
        application.x_mask[0] = 5;
        application.y_mask[0] = 9;
        application.pixel_mask[0] = 7;
        application.mask_intersection_only = true;
        let native = native_sensor_configuration(&application).unwrap();
        assert_eq!(application_sensor_configuration(&native), application);
    }

    #[test]
    fn native_configuration_conversion_rejects_invalid_register_and_mask_shapes() {
        let mut invalid_register = DeviceSensorConfiguration::default();
        invalid_register.biases.fo = -1;
        assert_eq!(
            native_sensor_configuration_checked(&invalid_register),
            Err(ConfigurationError::RegisterOutOfRange {
                field: BiasField::Fo
            })
        );
        assert!(
            native_sensor_configuration(&invalid_register)
                .unwrap_err()
                .contains("invalid native sensor configuration")
        );

        let mut oversized_register = DeviceSensorConfiguration::default();
        oversized_register.biases.fo = 256;
        assert!(
            native_sensor_configuration(&oversized_register)
                .unwrap_err()
                .contains("raw register value must fit u8")
        );

        let oversized_rate_limiter = DeviceSensorConfiguration {
            rate_limiter: Some(RateLimiter {
                reference_period_us: 200,
                maximum_events_per_period: MAX_RATE_LIMITER_EVENTS + 1,
            }),
            ..Default::default()
        };
        assert!(
            native_sensor_configuration(&oversized_rate_limiter)
                .unwrap_err()
                .contains("maximum_events_per_period must fit 22 bits")
        );

        let mut invalid_mask = DeviceSensorConfiguration::default();
        invalid_mask.x_mask.pop();
        assert!(
            native_sensor_configuration(&invalid_mask)
                .unwrap_err()
                .contains("x_mask mask has an unexpected length")
        );
    }

    #[test]
    fn reopen_generation_is_new_and_failed_open_preserves_the_applied_shadow() {
        assert!(next_session_generation(73).unwrap() > 73);
        assert!(matches!(
            next_session_generation_checked(u64::MAX),
            Err(ConfigurationError::SessionGenerationExhausted)
        ));
        assert!(next_session_generation(u64::MAX).is_err());

        let previous = baseline_state();
        let mut draft = previous.clone();
        draft.request_id = 2;
        draft.requested.clock = wire::ClockValue::External;
        draft.requested.enable_external_trigger = false;
        draft.requested.rate_limiter = Some(RateLimiter {
            reference_period_us: 31,
            maximum_events_per_period: 4_000_000,
        });
        let failed = failed_state(
            draft.clone(),
            &previous,
            "configured camera open failed".into(),
        );

        assert_eq!(failed.apply_status, wire::ApplyStatus::Failed);
        assert_eq!(failed.requested, draft.requested);
        assert_eq!(failed.applied, previous.applied);
        assert_eq!(failed.current, previous.current);
        assert_eq!(
            failed.acknowledged_request_id,
            previous.acknowledged_request_id
        );
        assert_eq!(failed.readback_mode, wire::ReadbackMode::Unavailable);
        assert!(failed.error.unwrap().contains("open failed"));
    }

    #[test]
    fn returned_driver_call_roundtrips_without_claiming_applied_or_readback() {
        let previous = baseline_state();
        let mut requested = previous.clone();
        requested.request_id = 2;
        requested.requested.biases.fo = 84;
        let pending = pending_state(requested, &previous);
        let returned = driver_call_returned_state(pending, &previous);

        assert_eq!(returned.apply_status, wire::ApplyStatus::DriverCallReturned);
        assert_eq!(
            returned.acknowledged_request_id,
            previous.acknowledged_request_id
        );
        assert_eq!(returned.current, previous.current);
        assert_eq!(returned.current_origin, previous.current_origin);
        assert_eq!(returned.applied, previous.applied);
        assert_eq!(returned.applied_origin, previous.applied_origin);
        assert_eq!(returned.readback_mode, wire::ReadbackMode::Unavailable);
        assert_ne!(returned.requested, previous.requested);

        let packet = configuration::encode_configuration_state(&returned).unwrap();
        let decoded =
            configuration::decode_configuration_state(&packet, Some(73), Some(1), None).unwrap();
        assert_eq!(decoded, returned);
    }

    #[test]
    fn evk3_capabilities_roundtrip_as_read_only_without_evk4_state_aliasing() {
        let capabilities = evk3_hd_capabilities().unwrap();
        assert_eq!(capabilities.model, wire::DeviceModel::PropheseeEvk3Hd);
        assert!(
            capabilities
                .attributes
                .iter()
                .all(|attribute| !attribute.writable)
        );
        let packet = configuration::encode_device_capabilities(&capabilities).unwrap();
        assert_eq!(
            configuration::decode_device_capabilities(&packet).unwrap(),
            capabilities
        );
    }

    #[test]
    fn native_evk4_capabilities_do_not_claim_unavailable_system_time_readback() {
        let capabilities = evk4_capabilities().unwrap();
        let system_time = capabilities
            .attributes
            .iter()
            .find(|attribute| attribute.id == wire::AttributeId::SystemTime)
            .unwrap();
        assert!(!system_time.readable);
        assert!(!system_time.writable);
        assert_eq!(system_time.readback_mode, wire::ReadbackMode::Unavailable);
    }

    #[test]
    fn initial_display_state_uses_the_actual_cli_accumulation_and_display_rate() {
        let state =
            initial_state_from_sensor(&NativeSensorConfiguration::evk4_default(), 73, 20, 120)
                .unwrap();
        assert_eq!(state.visualization.accumulation_ms, 20);
        assert_eq!(state.visualization.target_fps, 120);
        assert_eq!(state.applied, Some(state.requested.clone()));
        assert_eq!(state.readback_mode, wire::ReadbackMode::Unavailable);
        assert!(matches!(
            initial_state_from_sensor(&NativeSensorConfiguration::evk4_default(), 73, 0, 120),
            Err(ConfigurationError::AccumulationMsOutOfRange { actual: 0 })
        ));
        assert!(matches!(
            initial_state_from_sensor(&NativeSensorConfiguration::evk4_default(), 73, 20, 0),
            Err(ConfigurationError::TargetFpsOutOfRange { actual: 0 })
        ));
    }

    #[test]
    fn unsupported_display_policies_are_rejected_without_changing_the_shadow() {
        let previous = baseline_state();
        let mut requested = previous.clone();
        requested.request_id += 1;
        requested.visualization.accumulation_ms = 0;
        let error = validate_visualization_settings(&requested.visualization).unwrap_err();
        let rejected = rejected_state(requested, &previous, error);
        assert_eq!(rejected.visualization, previous.visualization);
        assert_eq!(rejected.apply_status, wire::ApplyStatus::Rejected);
        let mut settings = VisualizationSettings {
            target_fps: 0,
            ..Default::default()
        };
        assert_eq!(
            validate_visualization_settings_checked(&settings),
            Err(ConfigurationError::TargetFpsOutOfRange { actual: 0 })
        );
        settings.target_fps = MAX_DISPLAY_TARGET_FPS + 1;
        assert!(matches!(
            validate_visualization_settings_checked(&settings),
            Err(ConfigurationError::TargetFpsOutOfRange { .. })
        ));
        settings.target_fps = 30;
        settings.sampling_policy = wire::VisualizationSamplingPolicy::FixedRate;
        assert_eq!(
            validate_visualization_settings_checked(&settings),
            Err(ConfigurationError::UnknownSamplingPolicy)
        );
    }

    #[test]
    fn native_configuration_admits_all_display_modes_and_presets_during_recording() {
        for mode in [wire::DisplayMode::Manual, wire::DisplayMode::Automatic] {
            for preset in [
                wire::DisplayPreset::Balanced,
                wire::DisplayPreset::Detail,
                wire::DisplayPreset::Context,
            ] {
                let mut previous = baseline_state();
                previous.recording.phase = wire::RecordingPhase::Recording;
                previous.recording.output_path = Some("trial.mcap".into());
                let mut requested = previous.clone();
                requested.request_id += 1;
                requested.visualization.display_mode = mode;
                requested.visualization.display_preset = preset;
                validate_visualization_settings(&requested.visualization).unwrap();
                let response = unchanged_sensor_state(requested.clone(), &previous);
                let packet = configuration::encode_configuration_state(&response).unwrap();
                let decoded =
                    configuration::decode_configuration_state(&packet, Some(73), Some(1), None)
                        .unwrap();
                assert_eq!(decoded.visualization, requested.visualization);
                assert_eq!(decoded.recording, previous.recording);
                assert_eq!(decoded.requested, previous.requested);
                assert_eq!(decoded.current, previous.current);
                assert_eq!(decoded.current_origin, previous.current_origin);
                assert_eq!(decoded.applied, previous.applied);
                assert_eq!(decoded.applied_origin, previous.applied_origin);
                assert_eq!(decoded.readback_mode, wire::ReadbackMode::Unavailable);
                assert_eq!(decoded.acknowledged_request_id, requested.request_id);
            }
        }
    }
}
