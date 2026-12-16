use std::collections::BTreeMap;

use flatbuffers::FlatBufferBuilder;

use crate::configuration::capabilities::{
    NATIVE_DRIVER_VERSION, build_attribute, capability_default_matches,
    capability_profile_supported, decode_capability_value_expected, evk3_hd_device_capabilities,
    evk4_device_capabilities, validate_absent_bounds_tags, validate_device_capabilities,
};
use crate::configuration::model::{
    Biases, CONFIGURATION_SCHEMA_VERSION, CapabilityValue, CapabilityValueKind, ConfigurationError,
    ConfigurationState, DeviceSensorConfiguration, Evk4DeviceCapabilities, FieldError,
    FieldIdentity, FieldProblem, RateLimiter, RecordingState, RingConfiguration, TransportOptions,
    VisualizationSettings,
};
use crate::configuration::validation::{
    bias_attribute_name, validate_configuration_header, validate_configuration_request,
    validate_configuration_response, validate_configuration_state,
};
use crate::envelope;
use crate::pixel_profile::{self, HotPixelProfileState};
use crate::{ProtocolError, UnknownWireEnum, wire};

fn enum_field<T, W>(field: FieldIdentity, value: W) -> Result<T, ConfigurationError>
where
    T: TryFrom<W, Error = UnknownWireEnum>,
{
    T::try_from(value).map_err(|error| {
        ConfigurationError::Field(FieldError::new(field, FieldProblem::UnknownEnum(error)))
    })
}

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
    envelope::validate_packet_size(packet).map_err(map_envelope_error)?;
    let envelope = envelope::decode_envelope(packet).map_err(map_envelope_error)?;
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
            clock: config.clock.into(),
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
            sampling_policy: state.visualization.sampling_policy.into(),
            display_mode: state.visualization.display_mode.into(),
            display_preset: state.visualization.display_preset.into(),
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
            phase: state.recording.phase.into(),
            output_path,
            session_generation: state.recording.session_generation,
            sensor_configuration_policy: state.recording.sensor_configuration_policy.into(),
        },
    );
    let error = state
        .error
        .as_deref()
        .map(|value| builder.create_string(value));
    wire::ConfigurationState::create(
        builder,
        &wire::ConfigurationStateArgs {
            model: wire::DeviceModel::PropheseeEvk4.into(),
            configuration_schema_version: schema_version,
            session_generation: state.session_generation,
            request_id: state.request_id,
            requested: Some(requested),
            current,
            current_origin: state.current_origin.into(),
            applied,
            applied_origin: state.applied_origin.into(),
            apply_status: state.apply_status.into(),
            readback_mode: state.readback_mode.into(),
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
    envelope::encode_packet_versioned(
        &mut builder,
        crate::PROTOCOL_VERSION,
        wire::Payload::CameraReconnectRequest,
        payload.as_union_value(),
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
    envelope::encode_packet_versioned(
        &mut builder,
        protocol,
        wire::Payload::ConfigurationState,
        payload.as_union_value(),
    )
    .map_err(map_encode_error)
}

fn required<T>(value: Option<T>, field: &'static str) -> Result<T, ConfigurationError> {
    value.ok_or(ConfigurationError::InvalidField(field))
}

fn decode_biases(table: wire::Biases<'_>) -> Biases {
    Biases {
        pr: table.pr(),
        fo: table.fo(),
        hpf: table.hpf(),
        diff_on: table.diff_on(),
        diff: table.diff(),
        diff_off: table.diff_off(),
        inv: table.inv(),
        refr: table.refr(),
        reqpuy: table.reqpuy(),
        reqpux: table.reqpux(),
        sendreqpdy: table.sendreqpdy(),
        unknown_1: table.unknown_1(),
        unknown_2: table.unknown_2(),
    }
}

fn decode_sensor(
    table: wire::DeviceSensorConfiguration<'_>,
) -> Result<DeviceSensorConfiguration, ConfigurationError> {
    let biases = required(table.biases(), "missing biases")?;
    let x_mask = required(table.x_mask(), "missing x_mask")?;
    let y_mask = required(table.y_mask(), "missing y_mask")?;
    let pixel_mask = required(table.pixel_mask(), "missing pixel_mask")?;
    let rate_limiter = table.rate_limiter().map(|item| RateLimiter {
        reference_period_us: item.reference_period_us(),
        maximum_events_per_period: item.maximum_events_per_period(),
    });
    Ok(DeviceSensorConfiguration {
        biases: decode_biases(biases),
        x_mask: x_mask.iter().collect(),
        y_mask: y_mask.iter().collect(),
        pixel_mask: pixel_mask.iter().collect(),
        mask_intersection_only: table.mask_intersection_only(),
        enable_external_trigger: table.enable_external_trigger(),
        clock: enum_field(FieldIdentity::ClockValue, table.clock())?,
        rate_limiter,
        enable_output: table.enable_output(),
    })
}

fn decode_ring(table: wire::RingConfiguration<'_>) -> RingConfiguration {
    RingConfiguration {
        buffer_length: table.buffer_length(),
        ring_length: table.ring_length(),
        parallel_submissions: table.parallel_submissions(),
    }
}

fn decode_transport(
    table: wire::TransportOptions<'_>,
) -> Result<TransportOptions, ConfigurationError> {
    let ring = required(table.ring(), "missing ring")?;
    Ok(TransportOptions {
        iterator_timeout_seconds: table
            .iterator_timeout_seconds_present()
            .then(|| table.iterator_timeout_seconds()),
        raw: table.raw(),
        serial_selector: table.serial_selector().map(str::to_owned),
        address_selector: table.address_selector().map(str::to_owned),
        ring: decode_ring(ring),
        iterator_maximum_raw_packets: table.iterator_maximum_raw_packets(),
    })
}

fn decode_visualization(
    table: wire::VisualizationSettings<'_>,
) -> Result<VisualizationSettings, ConfigurationError> {
    Ok(VisualizationSettings {
        target_fps: table.target_fps(),
        accumulation_ms: table.accumulation_ms(),
        sampling_policy: enum_field(FieldIdentity::SamplingPolicy, table.sampling_policy())?,
        display_mode: enum_field(FieldIdentity::DisplayMode, table.display_mode())?,
        display_preset: enum_field(FieldIdentity::DisplayPreset, table.display_preset())?,
    })
}

fn decode_recording(table: wire::RecordingState<'_>) -> Result<RecordingState, ConfigurationError> {
    Ok(RecordingState {
        phase: enum_field(FieldIdentity::RecordingPhase, table.phase())?,
        output_path: table.output_path().map(str::to_owned),
        session_generation: table.session_generation(),
        sensor_configuration_policy: enum_field(
            FieldIdentity::SensorPolicy,
            table.sensor_configuration_policy(),
        )?,
    })
}

struct ConfigurationWireHeader {
    model: wire::DeviceModel,
    schema_version: u16,
}

fn decode_configuration_header(
    table: wire::ConfigurationState<'_>,
) -> Result<ConfigurationWireHeader, ConfigurationError> {
    Ok(ConfigurationWireHeader {
        model: enum_field(FieldIdentity::Model, table.model())?,
        schema_version: table.configuration_schema_version(),
    })
}

fn decode_configuration_state_payload(
    table: wire::ConfigurationState<'_>,
) -> Result<ConfigurationState, ConfigurationError> {
    let requested = required(table.requested(), "missing requested")?;
    let requested = decode_sensor(requested)?;
    let current = table.current().map(decode_sensor).transpose()?;
    let applied = table.applied().map(decode_sensor).transpose()?;
    let transport = required(table.transport(), "missing transport")?;
    let transport = decode_transport(transport)?;
    let recording = required(table.recording(), "missing recording")?;
    let recording = decode_recording(recording)?;
    let visualization = required(table.visualization(), "missing visualization")?;
    let visualization = decode_visualization(visualization)?;
    Ok(ConfigurationState {
        session_generation: table.session_generation(),
        request_id: table.request_id(),
        requested,
        current,
        current_origin: enum_field(FieldIdentity::CurrentOrigin, table.current_origin())?,
        applied,
        applied_origin: enum_field(FieldIdentity::AppliedOrigin, table.applied_origin())?,
        apply_status: enum_field(FieldIdentity::ApplyStatus, table.apply_status())?,
        readback_mode: enum_field(FieldIdentity::ReadbackMode, table.readback_mode())?,
        acknowledged_request_id: table.acknowledged_request_id(),
        transport,
        visualization,
        recording,
        error: table.error().map(str::to_owned),
    })
}

fn decode_configuration_state_envelope<'a>(
    packet: &'a [u8],
    expected_payload: wire::Payload,
) -> Result<wire::ConfigurationState<'a>, ConfigurationError> {
    let envelope = decode_configuration_envelope(packet, expected_payload)?;
    match expected_payload {
        wire::Payload::ConfigurationState => envelope
            .payload_as_configuration_state()
            .ok_or(ConfigurationError::WrongPayloadType),
        wire::Payload::CameraReconnectRequest => Ok(envelope
            .payload_as_camera_reconnect_request()
            .ok_or(ConfigurationError::WrongPayloadType)?
            .configuration()),
        _ => Err(ConfigurationError::WrongPayloadType),
    }
}

enum ConfigurationDecodeContext<'a> {
    Request {
        payload: wire::Payload,
    },
    Response {
        expected_generation: Option<u64>,
        last_request_id: Option<u64>,
        bias_bounds: Option<&'a BTreeMap<&'static str, (i16, i16)>>,
    },
}

impl ConfigurationDecodeContext<'_> {
    const fn expected_payload(&self) -> wire::Payload {
        match self {
            Self::Request { payload } => *payload,
            Self::Response { .. } => wire::Payload::ConfigurationState,
        }
    }
}

fn decode_configuration_state_with_context(
    packet: &[u8],
    context: ConfigurationDecodeContext<'_>,
) -> Result<ConfigurationState, ConfigurationError> {
    let table = decode_configuration_state_envelope(packet, context.expected_payload())?;
    let header = decode_configuration_header(table)?;
    validate_configuration_header(header.model, header.schema_version)?;
    let state = decode_configuration_state_payload(table)?;
    match context {
        ConfigurationDecodeContext::Request { .. } => {
            validate_configuration_request(&state)?;
        }
        ConfigurationDecodeContext::Response {
            expected_generation,
            last_request_id,
            bias_bounds,
        } => {
            validate_configuration_response(
                &state,
                expected_generation,
                last_request_id,
                bias_bounds,
            )?;
        }
    }
    Ok(state)
}

pub fn decode_configuration_state(
    packet: &[u8],
    expected_generation: Option<u64>,
    last_request_id: Option<u64>,
    bias_bounds: Option<&BTreeMap<&'static str, (i16, i16)>>,
) -> Result<ConfigurationState, ConfigurationError> {
    decode_configuration_state_with_context(
        packet,
        ConfigurationDecodeContext::Response {
            expected_generation,
            last_request_id,
            bias_bounds,
        },
    )
}

pub fn decode_configuration_state_request(
    packet: &[u8],
) -> Result<ConfigurationState, ConfigurationError> {
    decode_configuration_state_with_context(
        packet,
        ConfigurationDecodeContext::Request {
            payload: wire::Payload::ConfigurationState,
        },
    )
}

pub fn decode_camera_reconnect_request(
    packet: &[u8],
) -> Result<ConfigurationState, ConfigurationError> {
    decode_configuration_state_with_context(
        packet,
        ConfigurationDecodeContext::Request {
            payload: wire::Payload::CameraReconnectRequest,
        },
    )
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
                id: (*id).into(),
                support: (*support).into(),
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
            model: descriptor.model.into(),
            configuration_schema_version: schema_version,
            driver_name: Some(driver_name),
            driver_version: Some(driver_version),
            width: descriptor.width,
            height: descriptor.height,
            readback_mode: descriptor.readback_mode.into(),
            attributes: Some(attribute_vector),
            features: Some(feature_vector),
            mask_profile: Some(mask_profile),
            detection_profile: Some(detection_profile),
        },
    );
    envelope::encode_packet_versioned(
        &mut builder,
        protocol_version,
        wire::Payload::DeviceCapabilities,
        payload.as_union_value(),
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
    let model = enum_field(FieldIdentity::Model, table.model())?;
    if !matches!(
        model,
        wire::DeviceModel::PropheseeEvk4 | wire::DeviceModel::PropheseeEvk3Hd
    ) {
        return Err(ConfigurationError::UnsupportedModel);
    }
    if table.configuration_schema_version() != CONFIGURATION_SCHEMA_VERSION {
        return Err(ConfigurationError::UnsupportedSchemaVersion(
            table.configuration_schema_version(),
        ));
    }
    let readback_mode: wire::ReadbackMode =
        enum_field(FieldIdentity::ReadbackMode, table.readback_mode())?;
    let mut reported = BTreeMap::new();
    let raw_attributes = table
        .attributes()
        .ok_or(ConfigurationError::InvalidField("missing attributes"))?;
    if raw_attributes.len() != 43 {
        return Err(ConfigurationError::InvalidField("attribute count"));
    }
    for item in raw_attributes.iter() {
        let item_id: wire::AttributeId = enum_field(FieldIdentity::AttributeId, item.id())?;
        if (1..=13).contains(&item_id.raw_value()) {
            let bounds = item
                .bounds()
                .ok_or(ConfigurationError::InvalidField("missing bias bounds"))?;
            let native_threshold_representation = model == wire::DeviceModel::PropheseeEvk4
                && table.driver_version() == Some(NATIVE_DRIVER_VERSION)
                && matches!(
                    item_id,
                    wire::AttributeId::BiasDiffOn | wire::AttributeId::BiasDiffOff
                );
            if native_threshold_representation {
                continue;
            }
            let knowledge: wire::ConstraintKnowledge =
                enum_field(FieldIdentity::ConstraintKnowledge, bounds.knowledge())?;
            if knowledge == wire::ConstraintKnowledge::Known {
                let provenance: wire::ConstraintProvenance =
                    enum_field(FieldIdentity::ConstraintProvenance, bounds.provenance())?;
                let minimum_provenance: wire::ConstraintProvenance = enum_field(
                    FieldIdentity::ConstraintProvenance,
                    bounds.minimum_provenance(),
                )?;
                let maximum_provenance: wire::ConstraintProvenance = enum_field(
                    FieldIdentity::ConstraintProvenance,
                    bounds.maximum_provenance(),
                )?;
                if provenance != wire::ConstraintProvenance::DeviceReadback
                    || minimum_provenance != wire::ConstraintProvenance::DeviceReadback
                    || maximum_provenance != wire::ConstraintProvenance::DeviceReadback
                    || bounds.tuple_length() != 0
                {
                    return Err(ConfigurationError::InvalidField("bias bounds provenance"));
                }
                let minimum = match decode_capability_value_expected(
                    FieldIdentity::BoundsMinimum,
                    CapabilityValueKind::Int16,
                    bounds.minimum_type(),
                    bounds.minimum(),
                )? {
                    CapabilityValue::Int16(value) => value,
                    _ => {
                        return Err(ConfigurationError::Field(FieldError::new(
                            FieldIdentity::BoundsMinimum,
                            FieldProblem::Invalid,
                        )));
                    }
                };
                let maximum = match decode_capability_value_expected(
                    FieldIdentity::BoundsMaximum,
                    CapabilityValueKind::Int16,
                    bounds.maximum_type(),
                    bounds.maximum(),
                )? {
                    CapabilityValue::Int16(value) => value,
                    _ => {
                        return Err(ConfigurationError::Field(FieldError::new(
                            FieldIdentity::BoundsMaximum,
                            FieldProblem::Invalid,
                        )));
                    }
                };
                if minimum > maximum {
                    return Err(ConfigurationError::InvalidField("bias bounds order"));
                }
                let name = bias_attribute_name(item_id.raw_value())?;
                if reported.insert(name, (minimum, maximum)).is_some() {
                    return Err(ConfigurationError::InvalidField("duplicate bias bounds"));
                }
            } else {
                validate_absent_bounds_tags(
                    bounds.minimum_type(),
                    bounds.minimum().is_some(),
                    bounds.maximum_type(),
                    bounds.maximum().is_some(),
                )?;
            }
        }
    }
    let driver_name = table
        .driver_name()
        .ok_or(ConfigurationError::InvalidField("missing driver name"))?;
    let driver_version = table
        .driver_version()
        .ok_or(ConfigurationError::InvalidField("missing driver version"))?;
    if !capability_profile_supported(model, driver_name, driver_version) {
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
    let mut expected = match model {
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
        || readback_mode != expected.readback_mode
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
        let id: wire::AttributeId = enum_field(FieldIdentity::AttributeId, actual.id())?;
        let value_type: wire::AttributeValueType =
            enum_field(FieldIdentity::ValueType, actual.value_type())?;
        let unit: wire::AttributeUnit = enum_field(FieldIdentity::Unit, actual.unit())?;
        let default_provenance: wire::DefaultProvenance = enum_field(
            FieldIdentity::DefaultProvenance,
            actual.default_provenance(),
        )?;
        let change_mode: wire::ChangeMode =
            enum_field(FieldIdentity::ChangeMode, actual.change_mode())?;
        let readback: wire::ReadbackMode =
            enum_field(FieldIdentity::ReadbackMode, actual.readback_mode())?;
        if id != wanted.id
            || path != wanted.field_path
            || value_type != wanted.value_type()
            || unit != wanted.unit
            || actual.readable() != wanted.readable
            || actual.writable() != wanted.writable
            || default_provenance != wanted.default_provenance
            || actual.default_is_absent() != wanted.default_is_absent
            || change_mode != wanted.change_mode
            || readback != wanted.readback_mode
            || actual.dependency() != wanted.dependency.as_deref()
        {
            return Err(ConfigurationError::InvalidField(
                "attribute descriptive metadata mismatch",
            ));
        }
        if !capability_default_matches(actual, wanted.default_value.as_ref())? {
            return Err(ConfigurationError::InvalidField(
                "attribute default value mismatch",
            ));
        }
        let knowledge: wire::ConstraintKnowledge =
            enum_field(FieldIdentity::ConstraintKnowledge, bounds.knowledge())?;
        let provenance: wire::ConstraintProvenance =
            enum_field(FieldIdentity::ConstraintProvenance, bounds.provenance())?;
        let minimum_provenance: wire::ConstraintProvenance = enum_field(
            FieldIdentity::ConstraintProvenance,
            bounds.minimum_provenance(),
        )?;
        let maximum_provenance: wire::ConstraintProvenance = enum_field(
            FieldIdentity::ConstraintProvenance,
            bounds.maximum_provenance(),
        )?;
        if knowledge != wanted.bounds.knowledge
            || provenance != wanted.bounds.provenance
            || bounds.tuple_length() != wanted.bounds.tuple_length
            || minimum_provenance != wanted.bounds.minimum_provenance
            || maximum_provenance != wanted.bounds.maximum_provenance
        {
            return Err(ConfigurationError::InvalidField(
                "attribute constraint metadata mismatch",
            ));
        }
        if wanted.bounds.minimum.is_none() {
            validate_absent_bounds_tags(
                bounds.minimum_type(),
                bounds.minimum().is_some(),
                bounds.maximum_type(),
                bounds.maximum().is_some(),
            )?;
        }
        if let (Some(expected_min), Some(expected_max)) = (
            wanted.bounds.minimum.as_ref(),
            wanted.bounds.maximum.as_ref(),
        ) {
            let minimum = decode_capability_value_expected(
                FieldIdentity::BoundsMinimum,
                expected_min.kind(),
                bounds.minimum_type(),
                bounds.minimum(),
            )?;
            let maximum = decode_capability_value_expected(
                FieldIdentity::BoundsMaximum,
                expected_max.kind(),
                bounds.maximum_type(),
                bounds.maximum(),
            )?;
            if &minimum != expected_min || &maximum != expected_max {
                return Err(ConfigurationError::InvalidField(
                    "attribute bounds value mismatch",
                ));
            }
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
        .map(
            |feature| -> Result<(wire::FeatureId, wire::FeatureSupport), ConfigurationError> {
                Ok((
                    enum_field(FieldIdentity::FeatureId, feature.id())?,
                    enum_field(FieldIdentity::FeatureSupport, feature.support())?,
                ))
            },
        )
        .collect::<Result<Vec<_>, ConfigurationError>>()?;
    received_features.sort_by_key(|(id, _)| id.raw_value());
    expected.features.sort_by_key(|(id, _)| id.raw_value());
    if received_features != expected.features {
        return Err(ConfigurationError::InvalidField(
            "feature metadata mismatch",
        ));
    }
    validate_device_capabilities(&expected)?;
    expected.hot_pixel_profile = profile_state;
    Ok(expected)
}
