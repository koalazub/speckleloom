#[cfg(test)]
use crate::configuration::TransportOptions;
use crate::configuration::{
    self, ConfigurationState, DeviceSensorConfiguration, SensorMaskField, VisualizationSettings,
};
use native_camera::{NativeCamera, NativeConfigurationValidationError, NativeSensorConfiguration};
use std::time::{SystemTime, UNIX_EPOCH};

pub use native_acquisition::ConfigurationError;

#[cfg(test)]
const MAX_DISPLAY_TARGET_FPS: u16 = 240;

pub fn session_generation() -> u64 {
    let unix_ns = match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_nanos().min(u64::MAX as u128) as u64,
        Err(_before_epoch) => 1,
    };
    native_acquisition::session_generation_from_nanoseconds(unix_ns)
}

#[cfg(test)]
fn next_session_generation_checked(previous: u64) -> Result<u64, ConfigurationError> {
    native_acquisition::next_session_generation(previous, session_generation())
}

#[cfg(test)]
pub fn next_session_generation(previous: u64) -> Result<u64, String> {
    next_session_generation_checked(previous).map_err(String::from)
}

fn conversion_error(error: NativeConfigurationValidationError) -> ConfigurationError {
    match error {
        NativeConfigurationValidationError::InitialState(error) => error,
        NativeConfigurationValidationError::BiasRegisterOutOfRange { field, .. } => {
            ConfigurationError::RegisterOutOfRange { field }
        }
        NativeConfigurationValidationError::BiasOutOfBounds { field } => {
            ConfigurationError::BiasOutOfBounds { field }
        }
        NativeConfigurationValidationError::BiasNotWritable { field } => {
            ConfigurationError::BiasNotWritable { field }
        }
        NativeConfigurationValidationError::RequiresReopen => ConfigurationError::RequiresReopen,
        NativeConfigurationValidationError::MaskWordCount { mask, .. } => {
            ConfigurationError::InvalidSensorConfiguration(
                configuration::ConfigurationError::InvalidMaskLength(mask.name()),
            )
        }
        NativeConfigurationValidationError::RateLimiterEventCount => {
            ConfigurationError::RateLimiterExceedsRegister
        }
        NativeConfigurationValidationError::RateLimiterPeriod => {
            ConfigurationError::InvalidSensorConfiguration(
                configuration::ConfigurationError::BoundsViolation(
                    "rate_limiter.reference_period_us",
                ),
            )
        }
        NativeConfigurationValidationError::PixelMaskEntryUnreadable { offset } => {
            ConfigurationError::InvalidSensorConfiguration(
                configuration::ConfigurationError::PixelMaskEntryUnreadable { offset },
            )
        }
        NativeConfigurationValidationError::PixelMaskEntryInvalid { offset } => {
            ConfigurationError::InvalidSensorConfiguration(
                configuration::ConfigurationError::PixelMaskEntryInvalid { offset },
            )
        }
        NativeConfigurationValidationError::YMaskBeyondGeometry => {
            ConfigurationError::InvalidSensorConfiguration(
                configuration::ConfigurationError::BoundsViolation("y_mask.sensor_geometry"),
            )
        }
        NativeConfigurationValidationError::MaskTrailingBits { mask } => {
            ConfigurationError::InvalidSensorConfiguration(
                configuration::ConfigurationError::BoundsViolation(match mask {
                    SensorMaskField::X => "x_mask.sensor_geometry",
                    SensorMaskField::Y => "y_mask.sensor_geometry",
                    SensorMaskField::Pixel => "pixel_mask.sensor_geometry",
                }),
            )
        }
        NativeConfigurationValidationError::PixelMaskBeyondGeometry { .. }
        | NativeConfigurationValidationError::PixelMaskProfileInvalid => {
            ConfigurationError::InvalidSensorConfiguration(
                configuration::ConfigurationError::BoundsViolation("pixel_mask.entry"),
            )
        }
        NativeConfigurationValidationError::UnsupportedClock { clock } => {
            ConfigurationError::UnsupportedClock { clock }
        }
    }
}

fn native_sensor_configuration_checked(
    configuration: &DeviceSensorConfiguration,
) -> Result<NativeSensorConfiguration, ConfigurationError> {
    NativeSensorConfiguration::from_application_configuration(configuration)
        .map_err(conversion_error)
}

pub fn native_sensor_configuration(
    configuration: &DeviceSensorConfiguration,
) -> Result<NativeSensorConfiguration, String> {
    native_sensor_configuration_checked(configuration).map_err(String::from)
}

pub fn application_sensor_configuration(
    configuration: &NativeSensorConfiguration,
) -> DeviceSensorConfiguration {
    configuration.to_application_configuration()
}

fn evk4_capabilities_checked() -> Result<configuration::Evk4DeviceCapabilities, ConfigurationError>
{
    native_acquisition::evk4_capabilities()
}

pub fn evk4_capabilities() -> Result<configuration::Evk4DeviceCapabilities, String> {
    evk4_capabilities_checked().map_err(String::from)
}

fn evk3_hd_capabilities_checked() -> Result<configuration::DeviceCapabilities, ConfigurationError> {
    native_acquisition::evk3_hd_capabilities()
}

pub fn evk3_hd_capabilities() -> Result<configuration::DeviceCapabilities, String> {
    evk3_hd_capabilities_checked().map_err(String::from)
}

#[cfg(test)]
pub fn native_transport_options() -> TransportOptions {
    native_acquisition::native_transport_options()
}

#[cfg(test)]
fn validate_visualization_settings_checked(
    settings: &VisualizationSettings,
) -> Result<(), ConfigurationError> {
    native_acquisition::validate_visualization_settings(settings)
}

pub fn validate_visualization_settings(settings: &VisualizationSettings) -> Result<(), String> {
    native_acquisition::validate_visualization_settings(settings).map_err(String::from)
}

fn initial_configuration_state_checked(
    camera: &NativeCamera,
    generation: u64,
    accumulation_ms: u32,
    target_fps: u16,
) -> Result<ConfigurationState, ConfigurationError> {
    let sensor = camera
        .initial_sensor_configuration()
        .map_err(conversion_error)?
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
    let configuration = application_sensor_configuration(sensor);
    native_acquisition::initial_state_from_sensor(
        &configuration,
        generation,
        accumulation_ms,
        target_fps,
    )
}

pub fn reopened_configuration_state(
    camera: &NativeCamera,
    previous: &ConfigurationState,
    generation: u64,
) -> Result<ConfigurationState, ConfigurationError> {
    let sensor = camera
        .initial_sensor_configuration()
        .map_err(conversion_error)?
        .ok_or(ConfigurationError::MissingInitialSensorConfiguration)?;
    let configuration = application_sensor_configuration(&sensor);
    native_acquisition::reopened_state_from_sensor(&configuration, previous, generation)
}

#[cfg(test)]
pub use native_acquisition::{driver_call_returned_state, unchanged_sensor_state};
pub use native_acquisition::{failed_state, pending_state, rejected_state};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::configuration::{BiasField, RateLimiter, RecordingState};
    use crate::wire;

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
                maximum_events_per_period: configuration::MAX_RATE_LIMITER_EVENTS + 1,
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
    fn native_configuration_conversion_preserves_initial_state_and_clock_causes() {
        let clock = wire::ClockValue::External;
        assert_eq!(
            conversion_error(NativeConfigurationValidationError::UnsupportedClock { clock }),
            ConfigurationError::UnsupportedClock { clock }
        );
        let initial = ConfigurationError::TargetFpsOutOfRange { actual: 0 };
        assert_eq!(
            conversion_error(NativeConfigurationValidationError::InitialState(
                initial.clone()
            )),
            initial
        );
        let bias = conversion_error(NativeConfigurationValidationError::BiasOutOfBounds {
            field: BiasField::Fo,
        });
        assert_eq!(
            bias,
            ConfigurationError::BiasOutOfBounds {
                field: BiasField::Fo
            }
        );
        assert!(
            std::error::Error::source(&ConfigurationError::InvalidSensorConfiguration(
                configuration::ConfigurationError::InvalidField("probe")
            ))
            .is_some()
        );
        assert_eq!(
            conversion_error(NativeConfigurationValidationError::RequiresReopen),
            ConfigurationError::RequiresReopen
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
