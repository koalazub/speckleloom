use std::collections::BTreeMap;

use flatbuffers::FlatBufferBuilder;

use crate::configuration::capabilities::{
    NATIVE_DRIVER_VERSION, build_attribute, capability_default_matches,
    capability_profile_supported, capability_value_matches, evk3_hd_device_capabilities,
    evk4_device_capabilities, validate_device_capabilities,
};
use crate::configuration::model::{
    Biases, CONFIGURATION_SCHEMA_VERSION, ConfigurationError, ConfigurationState,
    DeviceSensorConfiguration, Evk4DeviceCapabilities, RateLimiter, RecordingState,
    RingConfiguration, TransportOptions, VisualizationSettings,
};
use crate::configuration::validation::{
    ConfigurationValidation, bias_attribute_name, validate_configuration_state,
    validate_configuration_state_for,
};
use crate::envelope;
use crate::pixel_profile::{self, HotPixelProfileState};
use crate::{ProtocolError, wire};

fn map_envelope_error(error: ProtocolError) -> ConfigurationError {
    match error {
        ProtocolError::InvalidLength | ProtocolError::LengthMismatch => {
            ConfigurationError::InvalidLength
        }
        ProtocolError::TooLarge => ConfigurationError::TooLarge,
        ProtocolError::InvalidFlatbuffer(message) => ConfigurationError::InvalidFlatbuffer(message),
        ProtocolError::UnsupportedVersion(version) => {
            ConfigurationError::UnsupportedProtocolVersion(version)
        }
        other => ConfigurationError::InvalidFlatbuffer(other.to_string()),
    }
}

fn map_encode_error(error: ProtocolError) -> ConfigurationError {
    match error {
        ProtocolError::TooLarge => ConfigurationError::TooLarge,
        other => ConfigurationError::InvalidFlatbuffer(other.to_string()),
    }
}

fn decode_configuration_envelope(
    packet: &[u8],
    expected_payload: wire::Payload,
) -> Result<wire::Envelope<'_>, ConfigurationError> {
    let envelope = envelope::decode_envelope_bounded(packet, crate::MAX_ENVELOPE_BYTES)
        .map_err(map_envelope_error)?;
    if envelope.payload_type() != expected_payload {
        return Err(ConfigurationError::WrongPayloadType);
    }
    Ok(envelope)
}

fn build_sensor<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    config: &DeviceSensorConfiguration,
) -> flatbuffers::WIPOffset<wire::DeviceSensorConfiguration<'a>> {
    let biases = wire::Biases::create(
        builder,
        &wire::BiasesArgs {
            pr: config.biases.pr,
            fo: config.biases.fo,
            hpf: config.biases.hpf,
            diff_on: config.biases.diff_on,
            diff: config.biases.diff,
            diff_off: config.biases.diff_off,
            inv: config.biases.inv,
            refr: config.biases.refr,
            reqpuy: config.biases.reqpuy,
            reqpux: config.biases.reqpux,
            sendreqpdy: config.biases.sendreqpdy,
            unknown_1: config.biases.unknown_1,
            unknown_2: config.biases.unknown_2,
        },
    );
    let x_mask = builder.create_vector(&config.x_mask);
    let y_mask = builder.create_vector(&config.y_mask);
    let pixel_mask = builder.create_vector(&config.pixel_mask);
    let limiter = config.rate_limiter.as_ref().map(|item| {
        wire::RateLimiterConfiguration::create(
            builder,
            &wire::RateLimiterConfigurationArgs {
                reference_period_us: item.reference_period_us,
                maximum_events_per_period: item.maximum_events_per_period,
            },
        )
    });
    wire::DeviceSensorConfiguration::create(
        builder,
        &wire::DeviceSensorConfigurationArgs {
            biases: Some(biases),
            x_mask: Some(x_mask),
            y_mask: Some(y_mask),
            pixel_mask: Some(pixel_mask),
            mask_intersection_only: config.mask_intersection_only,
            enable_external_trigger: config.enable_external_trigger,
            clock: config.clock,
            rate_limiter: limiter,
            enable_output: config.enable_output,
        },
    )
}

fn build_state<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    state: &ConfigurationState,
    schema_version: u16,
) -> flatbuffers::WIPOffset<wire::ConfigurationState<'a>> {
    let requested = build_sensor(builder, &state.requested);
    let current = state
        .current
        .as_ref()
        .map(|item| build_sensor(builder, item));
    let applied = state
        .applied
        .as_ref()
        .map(|item| build_sensor(builder, item));
    let serial = state
        .transport
        .serial_selector
        .as_deref()
        .map(|value| builder.create_string(value));
    let address = state
        .transport
        .address_selector
        .as_deref()
        .map(|value| builder.create_string(value));
    let ring = wire::RingConfiguration::create(
        builder,
        &wire::RingConfigurationArgs {
            buffer_length: state.transport.ring.buffer_length,
            ring_length: state.transport.ring.ring_length,
            parallel_submissions: state.transport.ring.parallel_submissions,
        },
    );
    let transport = wire::TransportOptions::create(
        builder,
        &wire::TransportOptionsArgs {
            iterator_timeout_seconds_present: state.transport.iterator_timeout_seconds.is_some(),
            iterator_timeout_seconds: state.transport.iterator_timeout_seconds.unwrap_or(0.0),
            raw: state.transport.raw,
            serial_selector: serial,
            address_selector: address,
            ring: Some(ring),
            iterator_maximum_raw_packets: state.transport.iterator_maximum_raw_packets,
        },
    );
    let visualization = wire::VisualizationSettings::create(
        builder,
        &wire::VisualizationSettingsArgs {
            target_fps: state.visualization.target_fps,
            accumulation_ms: state.visualization.accumulation_ms,
            sampling_policy: state.visualization.sampling_policy,
            display_mode: state.visualization.display_mode,
            display_preset: state.visualization.display_preset,
        },
    );
    let output_path = state
        .recording
        .output_path
        .as_deref()
        .map(|value| builder.create_string(value));
    let recording = wire::RecordingState::create(
        builder,
        &wire::RecordingStateArgs {
            phase: state.recording.phase,
            output_path,
            session_generation: state.recording.session_generation,
            sensor_configuration_policy: state.recording.sensor_configuration_policy,
        },
    );
    let error = state
        .error
        .as_deref()
        .map(|value| builder.create_string(value));
    wire::ConfigurationState::create(
        builder,
        &wire::ConfigurationStateArgs {
            model: wire::DeviceModel::PropheseeEvk4,
            configuration_schema_version: schema_version,
            session_generation: state.session_generation,
            request_id: state.request_id,
            requested: Some(requested),
            current,
            current_origin: state.current_origin,
            applied,
            applied_origin: state.applied_origin,
            apply_status: state.apply_status,
            readback_mode: state.readback_mode,
            acknowledged_request_id: state.acknowledged_request_id,
            transport: Some(transport),
            visualization: Some(visualization),
            recording: Some(recording),
            error,
        },
    )
}

pub fn encode_configuration_state(
    state: &ConfigurationState,
) -> Result<Vec<u8>, ConfigurationError> {
    validate_configuration_state(state, None, None, None)?;
    encode_configuration_state_with_versions(
        state,
        crate::PROTOCOL_VERSION,
        CONFIGURATION_SCHEMA_VERSION,
    )
}

pub fn encode_camera_reconnect_request(
    state: &ConfigurationState,
) -> Result<Vec<u8>, ConfigurationError> {
    validate_configuration_state(state, None, None, None)?;
    let mut builder = FlatBufferBuilder::new();
    let configuration = build_state(&mut builder, state, CONFIGURATION_SCHEMA_VERSION);
    let payload = wire::CameraReconnectRequest::create(
        &mut builder,
        &wire::CameraReconnectRequestArgs {
            configuration: Some(configuration),
        },
    );
    envelope::encode_packet_versioned_with_limit(
        &mut builder,
        crate::PROTOCOL_VERSION,
        wire::Payload::CameraReconnectRequest,
        payload.as_union_value(),
        crate::MAX_ENVELOPE_BYTES,
    )
    .map_err(map_encode_error)
}

pub fn encode_configuration_state_with_versions(
    state: &ConfigurationState,
    protocol: u16,
    schema: u16,
) -> Result<Vec<u8>, ConfigurationError> {
    let mut builder = FlatBufferBuilder::new();
    let payload = build_state(&mut builder, state, schema);
    envelope::encode_packet_versioned_with_limit(
        &mut builder,
        protocol,
        wire::Payload::ConfigurationState,
        payload.as_union_value(),
        crate::MAX_ENVELOPE_BYTES,
    )
    .map_err(map_encode_error)
}

fn decode_sensor(
    table: wire::DeviceSensorConfiguration<'_>,
) -> Result<DeviceSensorConfiguration, ConfigurationError> {
    let biases = table
        .biases()
        .ok_or(ConfigurationError::InvalidField("missing biases"))?;
    let config = DeviceSensorConfiguration {
        biases: Biases {
            pr: biases.pr(),
            fo: biases.fo(),
            hpf: biases.hpf(),
            diff_on: biases.diff_on(),
            diff: biases.diff(),
            diff_off: biases.diff_off(),
            inv: biases.inv(),
            refr: biases.refr(),
            reqpuy: biases.reqpuy(),
            reqpux: biases.reqpux(),
            sendreqpdy: biases.sendreqpdy(),
            unknown_1: biases.unknown_1(),
            unknown_2: biases.unknown_2(),
        },
        x_mask: table
            .x_mask()
            .ok_or(ConfigurationError::InvalidField("missing x_mask"))?
            .iter()
            .collect(),
        y_mask: table
            .y_mask()
            .ok_or(ConfigurationError::InvalidField("missing y_mask"))?
            .iter()
            .collect(),
        pixel_mask: table
            .pixel_mask()
            .ok_or(ConfigurationError::InvalidField("missing pixel_mask"))?
            .iter()
            .collect(),
        mask_intersection_only: table.mask_intersection_only(),
        enable_external_trigger: table.enable_external_trigger(),
        clock: table.clock(),
        rate_limiter: table.rate_limiter().map(|item| RateLimiter {
            reference_period_us: item.reference_period_us(),
            maximum_events_per_period: item.maximum_events_per_period(),
        }),
        enable_output: table.enable_output(),
    };
    Ok(config)
}

pub fn decode_configuration_state(
    packet: &[u8],
    expected_generation: Option<u64>,
    last_request_id: Option<u64>,
    bias_bounds: Option<&BTreeMap<&'static str, (i16, i16)>>,
) -> Result<ConfigurationState, ConfigurationError> {
    let envelope = decode_configuration_envelope(packet, wire::Payload::ConfigurationState)?;
    let table = envelope
        .payload_as_configuration_state()
        .ok_or(ConfigurationError::WrongPayloadType)?;
    decode_configuration_state_table(
        table,
        ConfigurationValidation::State {
            expected_generation,
            last_request_id,
            bias_bounds,
        },
    )
}

pub fn decode_configuration_state_request(
    packet: &[u8],
) -> Result<ConfigurationState, ConfigurationError> {
    let envelope = decode_configuration_envelope(packet, wire::Payload::ConfigurationState)?;
    let table = envelope
        .payload_as_configuration_state()
        .ok_or(ConfigurationError::WrongPayloadType)?;
    decode_configuration_state_table(table, ConfigurationValidation::Request)
}

pub fn decode_camera_reconnect_request(
    packet: &[u8],
) -> Result<ConfigurationState, ConfigurationError> {
    let envelope = decode_configuration_envelope(packet, wire::Payload::CameraReconnectRequest)?;
    let table = envelope
        .payload_as_camera_reconnect_request()
        .ok_or(ConfigurationError::WrongPayloadType)?
        .configuration();
    decode_configuration_state_table(table, ConfigurationValidation::Request)
}

fn decode_configuration_state_table(
    table: wire::ConfigurationState<'_>,
    validation: ConfigurationValidation<'_>,
) -> Result<ConfigurationState, ConfigurationError> {
    if table.model() != wire::DeviceModel::PropheseeEvk4 {
        return Err(ConfigurationError::UnsupportedModel);
    }
    if table.configuration_schema_version() != CONFIGURATION_SCHEMA_VERSION {
        return Err(ConfigurationError::UnsupportedSchemaVersion(
            table.configuration_schema_version(),
        ));
    }
    let requested = decode_sensor(
        table
            .requested()
            .ok_or(ConfigurationError::InvalidField("missing requested"))?,
    )?;
    let current = table.current().map(decode_sensor).transpose()?;
    let applied = table.applied().map(decode_sensor).transpose()?;
    let transport_table = table
        .transport()
        .ok_or(ConfigurationError::InvalidField("missing transport"))?;
    let ring = transport_table
        .ring()
        .ok_or(ConfigurationError::InvalidField("missing ring"))?;
    let recording_table = table
        .recording()
        .ok_or(ConfigurationError::InvalidField("missing recording"))?;
    let visualization_table = table
        .visualization()
        .ok_or(ConfigurationError::InvalidField("missing visualization"))?;
    let state = ConfigurationState {
        session_generation: table.session_generation(),
        request_id: table.request_id(),
        requested,
        current,
        current_origin: table.current_origin(),
        applied,
        applied_origin: table.applied_origin(),
        apply_status: table.apply_status(),
        readback_mode: table.readback_mode(),
        acknowledged_request_id: table.acknowledged_request_id(),
        transport: TransportOptions {
            iterator_timeout_seconds: transport_table
                .iterator_timeout_seconds_present()
                .then(|| transport_table.iterator_timeout_seconds()),
            raw: transport_table.raw(),
            serial_selector: transport_table.serial_selector().map(str::to_owned),
            address_selector: transport_table.address_selector().map(str::to_owned),
            ring: RingConfiguration {
                buffer_length: ring.buffer_length(),
                ring_length: ring.ring_length(),
                parallel_submissions: ring.parallel_submissions(),
            },
            iterator_maximum_raw_packets: transport_table.iterator_maximum_raw_packets(),
        },
        visualization: VisualizationSettings {
            target_fps: visualization_table.target_fps(),
            accumulation_ms: visualization_table.accumulation_ms(),
            sampling_policy: visualization_table.sampling_policy(),
            display_mode: visualization_table.display_mode(),
            display_preset: visualization_table.display_preset(),
        },
        recording: RecordingState {
            phase: recording_table.phase(),
            output_path: recording_table.output_path().map(str::to_owned),
            session_generation: recording_table.session_generation(),
            sensor_configuration_policy: recording_table.sensor_configuration_policy(),
        },
        error: table.error().map(str::to_owned),
    };
    validate_configuration_state_for(&state, validation)?;
    Ok(state)
}

pub fn encode_device_capabilities(
    descriptor: &Evk4DeviceCapabilities,
) -> Result<Vec<u8>, ConfigurationError> {
    encode_device_capabilities_with_versions(
        descriptor,
        crate::PROTOCOL_VERSION,
        CONFIGURATION_SCHEMA_VERSION,
    )
}

pub fn encode_device_capabilities_with_versions(
    descriptor: &Evk4DeviceCapabilities,
    protocol_version: u16,
    schema_version: u16,
) -> Result<Vec<u8>, ConfigurationError> {
    validate_device_capabilities(descriptor)?;
    let mut builder = FlatBufferBuilder::new();
    let driver_name = builder.create_string(&descriptor.driver_name);
    let driver_version = builder.create_string(&descriptor.driver_version);
    let mut attributes = Vec::with_capacity(descriptor.attributes.len());
    for attribute in &descriptor.attributes {
        attributes.push(build_attribute(&mut builder, attribute)?);
    }
    let attribute_vector = builder.create_vector(&attributes);
    let mut features = Vec::with_capacity(descriptor.features.len());
    for (id, support) in &descriptor.features {
        features.push(wire::FeatureCapability::create(
            &mut builder,
            &wire::FeatureCapabilityArgs {
                id: *id,
                support: *support,
            },
        ));
    }
    let feature_vector = builder.create_vector(&features);
    let (mask_profile, detection_profile) =
        pixel_profile::build_profile_tables(&mut builder, descriptor.hot_pixel_profile)
            .map_err(|_| ConfigurationError::InvalidField("hot-pixel profile"))?;
    let payload = wire::DeviceCapabilities::create(
        &mut builder,
        &wire::DeviceCapabilitiesArgs {
            model: descriptor.model,
            configuration_schema_version: schema_version,
            driver_name: Some(driver_name),
            driver_version: Some(driver_version),
            width: descriptor.width,
            height: descriptor.height,
            readback_mode: descriptor.readback_mode,
            attributes: Some(attribute_vector),
            features: Some(feature_vector),
            mask_profile: Some(mask_profile),
            detection_profile: Some(detection_profile),
        },
    );
    envelope::encode_packet_versioned_with_limit(
        &mut builder,
        protocol_version,
        wire::Payload::DeviceCapabilities,
        payload.as_union_value(),
        crate::MAX_ENVELOPE_BYTES,
    )
    .map_err(map_encode_error)
}

pub fn decode_device_capabilities(
    packet: &[u8],
) -> Result<Evk4DeviceCapabilities, ConfigurationError> {
    let envelope = decode_configuration_envelope(packet, wire::Payload::DeviceCapabilities)?;
    let table = envelope
        .payload_as_device_capabilities()
        .ok_or(ConfigurationError::WrongPayloadType)?;
    if !matches!(
        table.model(),
        wire::DeviceModel::PropheseeEvk4 | wire::DeviceModel::PropheseeEvk3Hd
    ) {
        return Err(ConfigurationError::UnsupportedModel);
    }
    if table.configuration_schema_version() != CONFIGURATION_SCHEMA_VERSION {
        return Err(ConfigurationError::UnsupportedSchemaVersion(
            table.configuration_schema_version(),
        ));
    }
    let mut reported = BTreeMap::new();
    let raw_attributes = table
        .attributes()
        .ok_or(ConfigurationError::InvalidField("missing attributes"))?;
    if raw_attributes.len() != 43 {
        return Err(ConfigurationError::InvalidField("attribute count"));
    }
    for item in raw_attributes.iter() {
        if (1..=13).contains(&item.id().0) {
            let bounds = item
                .bounds()
                .ok_or(ConfigurationError::InvalidField("missing bias bounds"))?;
            let native_threshold_representation = table.model() == wire::DeviceModel::PropheseeEvk4
                && table.driver_version() == Some(NATIVE_DRIVER_VERSION)
                && matches!(
                    item.id(),
                    wire::AttributeId::BiasDiffOn | wire::AttributeId::BiasDiffOff
                );
            if native_threshold_representation {
                continue;
            }
            if bounds.knowledge() == wire::ConstraintKnowledge::Known {
                if bounds.provenance() != wire::ConstraintProvenance::DeviceReadback
                    || bounds.minimum_provenance() != wire::ConstraintProvenance::DeviceReadback
                    || bounds.maximum_provenance() != wire::ConstraintProvenance::DeviceReadback
                    || bounds.tuple_length() != 0
                {
                    return Err(ConfigurationError::InvalidField("bias bounds provenance"));
                }
                if bounds.minimum_type() != wire::AttributeValue::Int16Value
                    || bounds.maximum_type() != wire::AttributeValue::Int16Value
                {
                    return Err(ConfigurationError::InvalidField("bias bounds union type"));
                }
                let minimum = bounds
                    .minimum_as_int_16_value()
                    .ok_or(ConfigurationError::InvalidField("missing bias minimum"))?
                    .value();
                let maximum = bounds
                    .maximum_as_int_16_value()
                    .ok_or(ConfigurationError::InvalidField("missing bias maximum"))?
                    .value();
                if minimum > maximum {
                    return Err(ConfigurationError::InvalidField("bias bounds order"));
                }
                let name = bias_attribute_name(item.id().0)?;
                if reported.insert(name, (minimum, maximum)).is_some() {
                    return Err(ConfigurationError::InvalidField("duplicate bias bounds"));
                }
            } else if bounds.minimum().is_some() || bounds.maximum().is_some() {
                return Err(ConfigurationError::InvalidField(
                    "unknown bias bounds contain limits",
                ));
            }
        }
    }
    let driver_name = table
        .driver_name()
        .ok_or(ConfigurationError::InvalidField("missing driver name"))?;
    let driver_version = table
        .driver_version()
        .ok_or(ConfigurationError::InvalidField("missing driver version"))?;
    if !capability_profile_supported(table.model(), driver_name, driver_version) {
        return Err(ConfigurationError::InvalidField(
            "unsupported device capability profile",
        ));
    }
    let profile_state =
        pixel_profile::decode_profile_state(table.mask_profile(), table.detection_profile())
            .map_err(|_| ConfigurationError::InvalidField("hot-pixel profile"))?;
    if let HotPixelProfileState::Active(profile) = profile_state
        && (profile.mask.sensor_width != u32::from(table.width())
            || profile.mask.sensor_height != u32::from(table.height()))
    {
        return Err(ConfigurationError::InvalidField(
            "hot-pixel profile geometry",
        ));
    }
    let mut expected = match table.model() {
        wire::DeviceModel::PropheseeEvk4 => {
            evk4_device_capabilities(driver_version, Some(&reported))?
        }
        wire::DeviceModel::PropheseeEvk3Hd => evk3_hd_device_capabilities(driver_version)?,
        _ => return Err(ConfigurationError::UnsupportedModel),
    };
    if !matches!(profile_state, HotPixelProfileState::Legacy)
        && profile_state != expected.hot_pixel_profile
    {
        return Err(ConfigurationError::InvalidField(
            "hot-pixel profile mismatch",
        ));
    }
    if driver_name != expected.driver_name
        || table.width() != expected.width
        || table.height() != expected.height
        || table.readback_mode() != expected.readback_mode
    {
        return Err(ConfigurationError::InvalidField(
            "device capability header mismatch",
        ));
    }
    for (index, actual) in raw_attributes.iter().enumerate() {
        let wanted = &expected.attributes[index];
        let path = actual
            .field_path()
            .ok_or(ConfigurationError::InvalidField("missing field path"))?;
        let bounds = actual
            .bounds()
            .ok_or(ConfigurationError::InvalidField("missing attribute bounds"))?;
        if actual.id() != wanted.id
            || path != wanted.field_path
            || actual.value_type() != wanted.value_type
            || actual.unit() != wanted.unit
            || actual.readable() != wanted.readable
            || actual.writable() != wanted.writable
            || actual.default_provenance() != wanted.default_provenance
            || actual.default_is_absent() != wanted.default_is_absent
            || actual.change_mode() != wanted.change_mode
            || actual.readback_mode() != wanted.readback_mode
            || actual.dependency() != wanted.dependency.as_deref()
        {
            return Err(ConfigurationError::InvalidField(
                "attribute descriptive metadata mismatch",
            ));
        }
        if !capability_default_matches(actual, wanted.default_value.as_ref()) {
            return Err(ConfigurationError::InvalidField(
                "attribute default value mismatch",
            ));
        }
        if bounds.knowledge() != wanted.bounds.knowledge
            || bounds.provenance() != wanted.bounds.provenance
            || bounds.tuple_length() != wanted.bounds.tuple_length
            || bounds.minimum_provenance() != wanted.bounds.minimum_provenance
            || bounds.maximum_provenance() != wanted.bounds.maximum_provenance
        {
            return Err(ConfigurationError::InvalidField(
                "attribute constraint metadata mismatch",
            ));
        }
        if wanted.bounds.minimum.is_none()
            && (bounds.minimum().is_some() || bounds.maximum().is_some())
        {
            return Err(ConfigurationError::InvalidField(
                "unexpected attribute bounds",
            ));
        }
        if let (Some(expected_min), Some(expected_max)) = (
            wanted.bounds.minimum.as_ref(),
            wanted.bounds.maximum.as_ref(),
        ) && (!capability_value_matches(bounds.minimum_type(), bounds.minimum(), expected_min)
            || !capability_value_matches(bounds.maximum_type(), bounds.maximum(), expected_max))
        {
            return Err(ConfigurationError::InvalidField(
                "attribute bounds value mismatch",
            ));
        }
    }
    let raw_features = table
        .features()
        .ok_or(ConfigurationError::InvalidField("missing features"))?;
    if raw_features.len() != 3 {
        return Err(ConfigurationError::InvalidField("feature count"));
    }
    let mut received_features = raw_features
        .iter()
        .map(|feature| (feature.id(), feature.support()))
        .collect::<Vec<_>>();
    received_features.sort_by_key(|(id, _)| id.0);
    expected.features.sort_by_key(|(id, _)| id.0);
    if received_features != expected.features {
        return Err(ConfigurationError::InvalidField(
            "feature metadata mismatch",
        ));
    }
    validate_device_capabilities(&expected)?;
    expected.hot_pixel_profile = profile_state;
    Ok(expected)
}
