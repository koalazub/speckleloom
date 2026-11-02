use crate::configuration::{
    self, Biases, ConfigurationState, DeviceSensorConfiguration, RateLimiter, RecordingState,
    TransportOptions, VisualizationSettings,
};
use crate::wire;
use native_camera::{
    NativeCamera, NativeRateLimiter, NativeSensorBiases, NativeSensorClock,
    NativeSensorConfiguration,
};
use std::time::{SystemTime, UNIX_EPOCH};

const DRIVER_VERSION: &str = "0.17.0";

pub fn session_generation() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos().min(u64::MAX as u128) as u64)
        .unwrap_or(1)
        .max(1)
}

pub fn next_session_generation(previous: u64) -> Result<u64, String> {
    let minimum = previous
        .checked_add(1)
        .ok_or_else(|| "native camera session generation is exhausted".to_owned())?;
    Ok(session_generation().max(minimum))
}

fn register_value(name: &str, value: i16) -> Result<u8, String> {
    u8::try_from(value).map_err(|_| {
        format!(
            "invalid native sensor configuration: {name} raw register value must fit u8 (0..=255)"
        )
    })
}

fn fixed_words<const N: usize>(name: &str, words: &[u64]) -> Result<[u64; N], String> {
    words
        .try_into()
        .map_err(|_| format!("{name} requires exactly {N} 64-bit words"))
}

pub fn native_sensor_configuration(
    configuration: &DeviceSensorConfiguration,
) -> Result<NativeSensorConfiguration, String> {
    configuration::validate_sensor_configuration(configuration, None)
        .map_err(|error| format!("invalid native sensor configuration: {error:?}"))?;
    if configuration
        .rate_limiter
        .as_ref()
        .is_some_and(|limiter| limiter.maximum_events_per_period > ((1u32 << 22) - 1))
    {
        return Err(
            "invalid native sensor configuration: rate_limiter.maximum_events_per_period must fit 22 bits"
                .into(),
        );
    }
    Ok(NativeSensorConfiguration {
        biases: NativeSensorBiases {
            pr: register_value("biases.pr", configuration.biases.pr)?,
            fo: register_value("biases.fo", configuration.biases.fo)?,
            hpf: register_value("biases.hpf", configuration.biases.hpf)?,
            diff_on: register_value("biases.diff_on", configuration.biases.diff_on)?,
            diff: register_value("biases.diff", configuration.biases.diff)?,
            diff_off: register_value("biases.diff_off", configuration.biases.diff_off)?,
            inv: register_value("biases.inv", configuration.biases.inv)?,
            refr: register_value("biases.refr", configuration.biases.refr)?,
            reqpuy: register_value("biases.reqpuy", configuration.biases.reqpuy)?,
            reqpux: register_value("biases.reqpux", configuration.biases.reqpux)?,
            sendreqpdy: register_value("biases.sendreqpdy", configuration.biases.sendreqpdy)?,
            unknown_1: register_value("biases.unknown_1", configuration.biases.unknown_1)?,
            unknown_2: register_value("biases.unknown_2", configuration.biases.unknown_2)?,
        },
        x_mask: fixed_words("x_mask", &configuration.x_mask)?,
        y_mask: fixed_words("y_mask", &configuration.y_mask)?,
        pixel_mask: fixed_words("pixel_mask", &configuration.pixel_mask)?,
        mask_intersection_only: configuration.mask_intersection_only,
        enable_external_trigger: configuration.enable_external_trigger,
        clock: match configuration.clock {
            wire::ClockValue::Internal => NativeSensorClock::Internal,
            wire::ClockValue::InternalWithOutputEnabled => {
                NativeSensorClock::InternalWithOutputEnabled
            }
            wire::ClockValue::External => NativeSensorClock::External,
            _ => return Err("unknown EVK4 clock value".into()),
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

pub fn application_sensor_configuration(
    configuration: &NativeSensorConfiguration,
) -> DeviceSensorConfiguration {
    DeviceSensorConfiguration {
        biases: Biases {
            pr: configuration.biases.pr as i16,
            fo: configuration.biases.fo as i16,
            hpf: configuration.biases.hpf as i16,
            diff_on: configuration.biases.diff_on as i16,
            diff: configuration.biases.diff as i16,
            diff_off: configuration.biases.diff_off as i16,
            inv: configuration.biases.inv as i16,
            refr: configuration.biases.refr as i16,
            reqpuy: configuration.biases.reqpuy as i16,
            reqpux: configuration.biases.reqpux as i16,
            sendreqpdy: configuration.biases.sendreqpdy as i16,
            unknown_1: configuration.biases.unknown_1 as i16,
            unknown_2: configuration.biases.unknown_2 as i16,
        },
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
            .map(|rate_limiter| RateLimiter {
                reference_period_us: rate_limiter.reference_period_us,
                maximum_events_per_period: rate_limiter.maximum_events_per_period,
            }),
        enable_output: configuration.enable_output,
    }
}

fn driver_bias_profile(configuration: &NativeSensorConfiguration) -> Biases {
    Biases {
        pr: configuration.biases.pr as i16,
        fo: configuration.biases.fo as i16,
        hpf: configuration.biases.hpf as i16,
        diff_on: configuration.biases.diff_on as i16,
        diff: configuration.biases.diff as i16,
        diff_off: configuration.biases.diff_off as i16,
        inv: configuration.biases.inv as i16,
        refr: configuration.biases.refr as i16,
        reqpuy: configuration.biases.reqpuy as i16,
        reqpux: configuration.biases.reqpux as i16,
        sendreqpdy: configuration.biases.sendreqpdy as i16,
        unknown_1: configuration.biases.unknown_1 as i16,
        unknown_2: configuration.biases.unknown_2 as i16,
    }
}

pub fn evk4_capabilities() -> Result<configuration::Evk4DeviceCapabilities, String> {
    let defaults = NativeSensorConfiguration::evk4_default();
    configuration::evk4_device_capabilities_with_bias_defaults(
        DRIVER_VERSION,
        None,
        &driver_bias_profile(&defaults),
    )
    .map_err(|error| format!("could not describe native EVK4 capabilities: {error:?}"))
}

pub fn evk3_hd_capabilities() -> Result<configuration::DeviceCapabilities, String> {
    configuration::evk3_hd_device_capabilities(DRIVER_VERSION)
        .map_err(|error| format!("could not describe native EVK3 HD capabilities: {error:?}"))
}

pub fn native_transport_options() -> TransportOptions {
    TransportOptions {
        iterator_timeout_seconds: Some(0.1),
        raw: false,
        serial_selector: None,
        address_selector: None,
        ring: configuration::RingConfiguration {
            buffer_length: 32 * 1024,
            ring_length: 128,
            parallel_submissions: 16,
        },
        iterator_maximum_raw_packets: 0,
    }
}

pub fn validate_visualization_settings(settings: &VisualizationSettings) -> Result<(), String> {
    if !(1..=240).contains(&settings.target_fps) {
        return Err("native display target FPS must be between 1 and 240".into());
    }
    if !(1..=native_preview::MAX_ACCUMULATION_MS).contains(&settings.accumulation_ms) {
        return Err("native display accumulation must be between 1 and 10000 ms".into());
    }
    if settings.sampling_policy != wire::VisualizationSamplingPolicy::ReplaceLatest {
        return Err("native display only supports replace-latest sampling".into());
    }
    if !matches!(
        settings.display_mode,
        wire::DisplayMode::Manual | wire::DisplayMode::Automatic
    ) {
        return Err("unknown native display mode".into());
    }
    crate::native_display_policy::DisplayPolicy::for_preset(settings.display_preset)?;
    Ok(())
}

pub fn initial_configuration_state(
    camera: &NativeCamera,
    generation: u64,
    accumulation_ms: u32,
    target_fps: u16,
) -> Result<ConfigurationState, String> {
    let sensor = camera.initial_sensor_configuration().ok_or_else(|| {
        "this native camera model has no shared EVK4 configuration schema".to_owned()
    })?;
    initial_state_from_sensor(&sensor, generation, accumulation_ms, target_fps)
}

fn initial_state_from_sensor(
    sensor: &NativeSensorConfiguration,
    generation: u64,
    accumulation_ms: u32,
    target_fps: u16,
) -> Result<ConfigurationState, String> {
    if generation == 0 {
        return Err("native camera session generation must be nonzero".into());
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
    validate_visualization_settings(&state.visualization)?;
    configuration::validate_configuration_state(&state, None, None, None)
        .map_err(|error| format!("invalid initial native camera state: {error:?}"))?;
    Ok(state)
}

pub fn reopened_configuration_state(
    camera: &NativeCamera,
    previous: &ConfigurationState,
    generation: u64,
) -> Result<ConfigurationState, String> {
    if generation <= previous.session_generation {
        return Err("reopened camera session generation must be fresh".into());
    }
    let mut state = initial_configuration_state(
        camera,
        generation,
        previous.visualization.accumulation_ms,
        previous.visualization.target_fps,
    )?;
    state.transport = previous.transport.clone();
    state.visualization = previous.visualization.clone();
    Ok(state)
}

pub fn rejected_state(
    mut requested: ConfigurationState,
    previous: &ConfigurationState,
    error: String,
) -> ConfigurationState {
    requested.requested = previous.requested.clone();
    requested.current = previous.current.clone();
    requested.current_origin = previous.current_origin;
    requested.applied = previous.applied.clone();
    requested.applied_origin = previous.applied_origin;
    requested.readback_mode = previous.readback_mode;
    requested.acknowledged_request_id = previous.acknowledged_request_id;
    requested.recording = previous.recording.clone();
    requested.transport = previous.transport.clone();
    requested.visualization = previous.visualization.clone();
    requested.apply_status = wire::ApplyStatus::Rejected;
    requested.error = Some(error);
    requested
}

pub fn pending_state(
    mut requested: ConfigurationState,
    previous: &ConfigurationState,
) -> ConfigurationState {
    requested.current = previous.current.clone();
    requested.current_origin = previous.current_origin;
    requested.applied = previous.applied.clone();
    requested.applied_origin = previous.applied_origin;
    requested.readback_mode = wire::ReadbackMode::Unavailable;
    requested.acknowledged_request_id = previous.acknowledged_request_id;
    requested.recording = previous.recording.clone();
    requested.apply_status = wire::ApplyStatus::Pending;
    requested.error = None;
    requested
}

pub fn failed_state(
    mut requested: ConfigurationState,
    previous: &ConfigurationState,
    error: String,
) -> ConfigurationState {
    requested.current = previous.current.clone();
    requested.current_origin = previous.current_origin;
    requested.applied = previous.applied.clone();
    requested.applied_origin = previous.applied_origin;
    requested.readback_mode = wire::ReadbackMode::Unavailable;
    requested.acknowledged_request_id = previous.acknowledged_request_id;
    requested.recording = previous.recording.clone();
    requested.apply_status = wire::ApplyStatus::Failed;
    requested.error = Some(error);
    requested
}

pub fn driver_call_returned_state(
    mut requested: ConfigurationState,
    previous: &ConfigurationState,
) -> ConfigurationState {
    requested.current = previous.current.clone();
    requested.current_origin = previous.current_origin;
    requested.applied = previous.applied.clone();
    requested.applied_origin = previous.applied_origin;
    requested.readback_mode = wire::ReadbackMode::Unavailable;
    requested.acknowledged_request_id = previous.acknowledged_request_id;
    requested.recording = previous.recording.clone();
    requested.apply_status = wire::ApplyStatus::DriverCallReturned;
    requested.error = None;
    requested
}

pub fn unchanged_sensor_state(
    mut requested: ConfigurationState,
    previous: &ConfigurationState,
) -> ConfigurationState {
    requested.requested = previous.requested.clone();
    requested.current = previous.current.clone();
    requested.current_origin = previous.current_origin;
    requested.applied = previous.applied.clone();
    requested.applied_origin = previous.applied_origin;
    requested.readback_mode = previous.readback_mode;
    requested.acknowledged_request_id = requested.request_id;
    requested.recording = previous.recording.clone();
    requested.apply_status = wire::ApplyStatus::AppliedUnverified;
    requested.error = None;
    requested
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
                maximum_events_per_period: 1 << 22,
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
                .contains("InvalidMaskLength")
        );
    }

    #[test]
    fn reopen_generation_is_new_and_failed_open_preserves_the_applied_shadow() {
        assert!(next_session_generation(73).unwrap() > 73);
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
        assert!(
            initial_state_from_sensor(&NativeSensorConfiguration::evk4_default(), 73, 0, 120)
                .is_err()
        );
    }

    #[test]
    fn unsupported_display_policies_are_rejected_without_changing_the_shadow() {
        let previous = baseline_state();
        let mut requested = previous.clone();
        requested.request_id += 1;
        requested.visualization.display_mode = wire::DisplayMode(255);
        let error = validate_visualization_settings(&requested.visualization).unwrap_err();
        let rejected = rejected_state(requested, &previous, error);
        assert_eq!(rejected.visualization, previous.visualization);
        assert_eq!(rejected.apply_status, wire::ApplyStatus::Rejected);
        let mut settings = VisualizationSettings {
            target_fps: 0,
            ..Default::default()
        };
        assert!(validate_visualization_settings(&settings).is_err());
        settings.target_fps = 30;
        settings.display_preset = wire::DisplayPreset(255);
        assert!(validate_visualization_settings(&settings).is_err());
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
