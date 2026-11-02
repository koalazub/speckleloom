use super::wire;
use flatbuffers::{FlatBufferBuilder, VerifierOptions};
use std::collections::BTreeMap;

pub const CONFIGURATION_SCHEMA_VERSION: u16 = 1;
pub const PROTOCOL_VERSION: u16 = 1;
pub const MAX_ENVELOPE_BYTES: usize = super::MAX_ENVELOPE_BYTES;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Biases {
    pub pr: i16,
    pub fo: i16,
    pub hpf: i16,
    pub diff_on: i16,
    pub diff: i16,
    pub diff_off: i16,
    pub inv: i16,
    pub refr: i16,
    pub reqpuy: i16,
    pub reqpux: i16,
    pub sendreqpdy: i16,
    pub unknown_1: i16,
    pub unknown_2: i16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RateLimiter {
    pub reference_period_us: u16,
    pub maximum_events_per_period: u32,
}

fn pixel_mask_entry(words: &[u64], index: usize) -> u32 {
    let bit_offset = index * 21;
    let word_index = bit_offset / 64;
    let shift = bit_offset % 64;
    let mut value = words[word_index] >> shift;
    if shift > 43 {
        value |= words[word_index + 1] << (64 - shift);
    }
    (value & 0x1fffff) as u32
}

fn validate_pixel_mask(mask: &[u64]) -> Result<(), ConfigurationError> {
    for index in 0..64 {
        if pixel_mask_entry(mask, index) > 1280 * 720 {
            return Err(ConfigurationError::BoundsViolation("pixel_mask.entry"));
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceSensorConfiguration {
    pub biases: Biases,
    pub x_mask: Vec<u64>,
    pub y_mask: Vec<u64>,
    pub pixel_mask: Vec<u64>,
    pub mask_intersection_only: bool,
    pub enable_external_trigger: bool,
    pub clock: wire::ClockValue,
    pub rate_limiter: Option<RateLimiter>,
    pub enable_output: bool,
}

impl Default for DeviceSensorConfiguration {
    fn default() -> Self {
        Self {
            biases: Biases::default(),
            x_mask: vec![0; 20],
            y_mask: vec![0; 12],
            pixel_mask: vec![0; 21],
            mask_intersection_only: false,
            enable_external_trigger: true,
            clock: wire::ClockValue::Internal,
            rate_limiter: None,
            enable_output: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RingConfiguration {
    pub buffer_length: u64,
    pub ring_length: u64,
    pub parallel_submissions: u64,
}

impl Default for RingConfiguration {
    fn default() -> Self {
        Self {
            buffer_length: 131072,
            ring_length: 4096,
            parallel_submissions: 32,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TransportOptions {
    pub iterator_timeout_seconds: Option<f64>,
    pub raw: bool,
    pub serial_selector: Option<String>,
    pub address_selector: Option<String>,
    pub ring: RingConfiguration,
    pub iterator_maximum_raw_packets: u64,
}

impl Default for TransportOptions {
    fn default() -> Self {
        Self {
            iterator_timeout_seconds: None,
            raw: false,
            serial_selector: None,
            address_selector: None,
            ring: RingConfiguration::default(),
            iterator_maximum_raw_packets: 64,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct VisualizationSettings {
    pub target_fps: u16,
    pub accumulation_ms: u32,
    pub sampling_policy: wire::VisualizationSamplingPolicy,
    pub display_mode: wire::DisplayMode,
    pub display_preset: wire::DisplayPreset,
}

impl Default for VisualizationSettings {
    fn default() -> Self {
        Self {
            target_fps: 30,
            accumulation_ms: 50,
            sampling_policy: wire::VisualizationSamplingPolicy::ReplaceLatest,
            display_mode: wire::DisplayMode::Manual,
            display_preset: wire::DisplayPreset::Balanced,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecordingState {
    pub phase: wire::RecordingPhase,
    pub output_path: Option<String>,
    pub session_generation: u64,
    pub sensor_configuration_policy: wire::SensorConfigurationPolicy,
}

impl Default for RecordingState {
    fn default() -> Self {
        Self {
            phase: wire::RecordingPhase::Idle,
            output_path: None,
            session_generation: 0,
            sensor_configuration_policy: wire::SensorConfigurationPolicy::FreezeDuringRecording,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConfigurationState {
    pub session_generation: u64,
    pub request_id: u64,
    pub requested: DeviceSensorConfiguration,
    pub current: Option<DeviceSensorConfiguration>,
    pub current_origin: wire::ValueOrigin,
    pub applied: Option<DeviceSensorConfiguration>,
    pub applied_origin: wire::ValueOrigin,
    pub apply_status: wire::ApplyStatus,
    pub readback_mode: wire::ReadbackMode,
    pub acknowledged_request_id: u64,
    pub transport: TransportOptions,
    pub visualization: VisualizationSettings,
    pub recording: RecordingState,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigurationError {
    InvalidField(&'static str),
    BoundsViolation(&'static str),
    UnsupportedProtocolVersion(u16),
    UnsupportedSchemaVersion(u16),
    UnsupportedModel,
    InvalidGeneration,
    InvalidRequestId,
    InvalidAcknowledgement,
    InvalidMaskLength(&'static str),
    WrongPayloadType,
    TooLarge,
    InvalidLength,
    InvalidFlatbuffer(String),
}

pub fn validate_sensor_configuration(
    config: &DeviceSensorConfiguration,
    bias_bounds: Option<&BTreeMap<&'static str, (i16, i16)>>,
) -> Result<(), ConfigurationError> {
    for (name, value) in [
        ("pr", config.biases.pr),
        ("fo", config.biases.fo),
        ("hpf", config.biases.hpf),
        ("diff_on", config.biases.diff_on),
        ("diff", config.biases.diff),
        ("diff_off", config.biases.diff_off),
        ("inv", config.biases.inv),
        ("refr", config.biases.refr),
        ("reqpuy", config.biases.reqpuy),
        ("reqpux", config.biases.reqpux),
        ("sendreqpdy", config.biases.sendreqpdy),
        ("unknown_1", config.biases.unknown_1),
        ("unknown_2", config.biases.unknown_2),
    ] {
        if let Some((minimum, maximum)) = bias_bounds.and_then(|bounds| bounds.get(name)) {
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
        ("pixel_mask", &config.pixel_mask, 21),
    ] {
        if mask.len() != expected {
            return Err(ConfigurationError::InvalidMaskLength(name));
        }
    }
    if config.y_mask[11] >> 16 != 0 {
        return Err(ConfigurationError::BoundsViolation(
            "y_mask.sensor_geometry",
        ));
    }
    validate_pixel_mask(&config.pixel_mask)?;
    if let Some(limiter) = &config.rate_limiter {
        if !(1..=200).contains(&limiter.reference_period_us) {
            return Err(ConfigurationError::BoundsViolation(
                "rate_limiter.reference_period_us",
            ));
        }
    }
    Ok(())
}

pub fn validate_reopen_sensor_configuration(
    before: &DeviceSensorConfiguration,
    after: &DeviceSensorConfiguration,
    capabilities: &Evk4DeviceCapabilities,
) -> Result<bool, ConfigurationError> {
    use wire::{AttributeId, ChangeMode, DeviceModel};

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
    unchanged.rate_limiter = after.rate_limiter.clone();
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
        wire::ClockValue::Internal
            | wire::ClockValue::InternalWithOutputEnabled
            | wire::ClockValue::External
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

pub fn validate_configuration_state(
    state: &ConfigurationState,
    expected_generation: Option<u64>,
    last_request_id: Option<u64>,
    bias_bounds: Option<&BTreeMap<&'static str, (i16, i16)>>,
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
    validate_sensor_configuration(&state.requested, bias_bounds)?;
    if let Some(current) = &state.current {
        validate_sensor_configuration(current, bias_bounds)?;
        if !matches!(
            state.current_origin,
            wire::ValueOrigin::ApplicationShadow | wire::ValueOrigin::DeviceReadback
        ) {
            return Err(ConfigurationError::InvalidField("current origin"));
        }
    } else if state.current_origin != wire::ValueOrigin::Unknown {
        return Err(ConfigurationError::InvalidField("absent current origin"));
    }
    if let Some(applied) = &state.applied {
        validate_sensor_configuration(applied, bias_bounds)?;
        if !matches!(
            state.applied_origin,
            wire::ValueOrigin::ApplicationShadow | wire::ValueOrigin::DeviceReadback
        ) {
            return Err(ConfigurationError::InvalidField("applied origin"));
        }
    } else if state.applied_origin != wire::ValueOrigin::Unknown {
        return Err(ConfigurationError::InvalidField("absent applied origin"));
    }
    if matches!(
        state.apply_status,
        wire::ApplyStatus::AppliedUnverified | wire::ApplyStatus::VerifiedReadback
    ) && (state.acknowledged_request_id != state.request_id || state.applied.is_none())
    {
        return Err(ConfigurationError::InvalidAcknowledgement);
    }
    if state.apply_status == wire::ApplyStatus::VerifiedReadback
        && (state.applied_origin != wire::ValueOrigin::DeviceReadback
            || state.readback_mode != wire::ReadbackMode::DeviceReadback)
    {
        return Err(ConfigurationError::InvalidField(
            "verified readback provenance",
        ));
    }
    if state.recording.session_generation != 0
        && state.recording.session_generation != state.session_generation
    {
        return Err(ConfigurationError::InvalidGeneration);
    }
    validate_transport_options(&state.transport)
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

fn finish_packet<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    payload: flatbuffers::WIPOffset<wire::ConfigurationState<'a>>,
    protocol_version: u16,
) -> Vec<u8> {
    let envelope = wire::Envelope::create(
        builder,
        &wire::EnvelopeArgs {
            version: protocol_version,
            payload_type: wire::Payload::ConfigurationState,
            payload: Some(payload.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    builder.finished_data().to_vec()
}

pub fn encode_configuration_state(
    state: &ConfigurationState,
) -> Result<Vec<u8>, ConfigurationError> {
    validate_configuration_state(state, None, None, None)?;
    encode_configuration_state_with_versions(state, PROTOCOL_VERSION, CONFIGURATION_SCHEMA_VERSION)
}

fn encode_configuration_state_with_versions(
    state: &ConfigurationState,
    protocol: u16,
    schema: u16,
) -> Result<Vec<u8>, ConfigurationError> {
    let mut builder = FlatBufferBuilder::new();
    let payload = build_state(&mut builder, state, schema);
    let packet = finish_packet(&mut builder, payload, protocol);
    if packet.len() > MAX_ENVELOPE_BYTES {
        return Err(ConfigurationError::TooLarge);
    }
    Ok(packet)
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
    decode_configuration_state_inner(
        packet,
        expected_generation,
        last_request_id,
        bias_bounds,
        true,
    )
}

pub fn decode_configuration_state_request(
    packet: &[u8],
) -> Result<ConfigurationState, ConfigurationError> {
    decode_configuration_state_inner(packet, None, None, None, false)
}

fn decode_configuration_state_inner(
    packet: &[u8],
    expected_generation: Option<u64>,
    last_request_id: Option<u64>,
    bias_bounds: Option<&BTreeMap<&'static str, (i16, i16)>>,
    validate_values: bool,
) -> Result<ConfigurationState, ConfigurationError> {
    if packet.len() < 12 {
        return Err(ConfigurationError::InvalidLength);
    }
    if packet.len() > MAX_ENVELOPE_BYTES {
        return Err(ConfigurationError::TooLarge);
    }
    let declared = u32::from_le_bytes(packet[..4].try_into().unwrap()) as usize;
    if declared != packet.len() - 4 {
        return Err(ConfigurationError::InvalidLength);
    }
    if !flatbuffers::buffer_has_identifier(packet, "PCAP", true) {
        return Err(ConfigurationError::InvalidFlatbuffer(
            "bad identifier".into(),
        ));
    }
    let envelope =
        wire::size_prefixed_root_as_envelope_with_opts(&VerifierOptions::default(), packet)
            .map_err(|error| ConfigurationError::InvalidFlatbuffer(error.to_string()))?;
    if envelope.version() != PROTOCOL_VERSION {
        return Err(ConfigurationError::UnsupportedProtocolVersion(
            envelope.version(),
        ));
    }
    if envelope.payload_type() != wire::Payload::ConfigurationState {
        return Err(ConfigurationError::WrongPayloadType);
    }
    let table = envelope
        .payload_as_configuration_state()
        .ok_or(ConfigurationError::WrongPayloadType)?;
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
            iterator_timeout_seconds: if transport_table.iterator_timeout_seconds_present() {
                Some(transport_table.iterator_timeout_seconds())
            } else {
                None
            },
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
    if validate_values {
        validate_configuration_state(&state, expected_generation, last_request_id, bias_bounds)?;
    } else {
        if state.session_generation == 0
            || expected_generation.is_some_and(|generation| generation != state.session_generation)
        {
            return Err(ConfigurationError::InvalidGeneration);
        }
        if state.request_id == 0 || last_request_id.is_some_and(|id| state.request_id <= id) {
            return Err(ConfigurationError::InvalidRequestId);
        }
        if state.acknowledged_request_id > state.request_id {
            return Err(ConfigurationError::InvalidAcknowledgement);
        }
        if state.recording.session_generation != 0
            && state.recording.session_generation != state.session_generation
        {
            return Err(ConfigurationError::InvalidGeneration);
        }
        validate_transport_options(&state.transport)?;
    }
    Ok(state)
}

#[derive(Clone, Debug, PartialEq)]
pub enum CapabilityValue {
    Int16(i16),
    UInt16(u16),
    UInt32(u32),
    UInt64(u64),
    Int64(i64),
    Float64(f64),
    Boolean(bool),
    Clock(wire::ClockValue),
    UInt64Vector(Vec<u64>),
    RateLimiter(RateLimiter),
    String(String),
    Connection(wire::ConnectionKind),
}

#[derive(Clone, Debug, PartialEq)]
pub struct CapabilityBounds {
    pub knowledge: wire::ConstraintKnowledge,
    pub provenance: wire::ConstraintProvenance,
    pub minimum: Option<CapabilityValue>,
    pub maximum: Option<CapabilityValue>,
    pub tuple_length: u16,
    pub minimum_provenance: wire::ConstraintProvenance,
    pub maximum_provenance: wire::ConstraintProvenance,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AttributeCapabilityDescriptor {
    pub id: wire::AttributeId,
    pub field_path: String,
    pub value_type: wire::AttributeValueType,
    pub unit: wire::AttributeUnit,
    pub readable: bool,
    pub writable: bool,
    pub default_provenance: wire::DefaultProvenance,
    pub default_value: Option<CapabilityValue>,
    pub default_is_absent: bool,
    pub bounds: CapabilityBounds,
    pub change_mode: wire::ChangeMode,
    pub readback_mode: wire::ReadbackMode,
    pub dependency: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeviceCapabilities {
    pub model: wire::DeviceModel,
    pub configuration_schema_version: u16,
    pub driver_name: String,
    pub driver_version: String,
    pub width: u16,
    pub height: u16,
    pub readback_mode: wire::ReadbackMode,
    pub attributes: Vec<AttributeCapabilityDescriptor>,
    pub features: Vec<(wire::FeatureId, wire::FeatureSupport)>,
}

pub type Evk4DeviceCapabilities = DeviceCapabilities;

fn unknown_bounds() -> CapabilityBounds {
    CapabilityBounds {
        knowledge: wire::ConstraintKnowledge::Unknown,
        provenance: wire::ConstraintProvenance::Unknown,
        minimum: None,
        maximum: None,
        tuple_length: 0,
        minimum_provenance: wire::ConstraintProvenance::Unknown,
        maximum_provenance: wire::ConstraintProvenance::Unknown,
    }
}

fn make_capability(
    id: wire::AttributeId,
    field_path: &str,
    value_type: wire::AttributeValueType,
    unit: wire::AttributeUnit,
    readable: bool,
    writable: bool,
    default_provenance: wire::DefaultProvenance,
    default_value: Option<CapabilityValue>,
    default_is_absent: bool,
    bounds: CapabilityBounds,
    change_mode: wire::ChangeMode,
    readback_mode: wire::ReadbackMode,
    dependency: Option<&str>,
) -> AttributeCapabilityDescriptor {
    AttributeCapabilityDescriptor {
        id,
        field_path: field_path.into(),
        value_type,
        unit,
        readable,
        writable,
        default_provenance,
        default_value,
        default_is_absent,
        bounds,
        change_mode,
        readback_mode,
        dependency: dependency.map(str::to_owned),
    }
}

fn known_tuple_bounds(length: u16) -> CapabilityBounds {
    CapabilityBounds {
        knowledge: wire::ConstraintKnowledge::Known,
        provenance: wire::ConstraintProvenance::WireType,
        minimum: None,
        maximum: None,
        tuple_length: length,
        minimum_provenance: wire::ConstraintProvenance::Unknown,
        maximum_provenance: wire::ConstraintProvenance::Unknown,
    }
}

fn raw_threshold_representation_bounds() -> CapabilityBounds {
    CapabilityBounds {
        knowledge: wire::ConstraintKnowledge::Known,
        provenance: wire::ConstraintProvenance::WireType,
        minimum: Some(CapabilityValue::Int16(0)),
        maximum: Some(CapabilityValue::Int16(i16::from(u8::MAX))),
        tuple_length: 0,
        minimum_provenance: wire::ConstraintProvenance::WireType,
        maximum_provenance: wire::ConstraintProvenance::WireType,
    }
}

fn bias_bounds_descriptor(
    bounds: Option<&BTreeMap<&'static str, (i16, i16)>>,
    name: &'static str,
) -> Result<CapabilityBounds, ConfigurationError> {
    let Some((minimum, maximum)) = bounds.and_then(|map| map.get(name)) else {
        return Ok(unknown_bounds());
    };
    if minimum > maximum {
        return Err(ConfigurationError::InvalidField("bias bounds"));
    }
    Ok(CapabilityBounds {
        knowledge: wire::ConstraintKnowledge::Known,
        provenance: wire::ConstraintProvenance::DeviceReadback,
        minimum: Some(CapabilityValue::Int16(*minimum)),
        maximum: Some(CapabilityValue::Int16(*maximum)),
        tuple_length: 0,
        minimum_provenance: wire::ConstraintProvenance::DeviceReadback,
        maximum_provenance: wire::ConstraintProvenance::DeviceReadback,
    })
}

const NATIVE_DRIVER_VERSION: &str = "0.17.0";
const PYTHON_DRIVER_VERSION: &str = "0.18.2";
const PATCHED_PYTHON_DRIVER_VERSION: &str = "0.18.2+pcap.n51.15.3";

fn capability_profile_supported(
    model: wire::DeviceModel,
    driver_name: &str,
    driver_version: &str,
) -> bool {
    driver_name == "neuromorphic_drivers"
        && match model {
            wire::DeviceModel::PropheseeEvk4 => {
                matches!(
                    driver_version,
                    NATIVE_DRIVER_VERSION | PYTHON_DRIVER_VERSION | PATCHED_PYTHON_DRIVER_VERSION
                )
            }
            wire::DeviceModel::PropheseeEvk3Hd => driver_version == NATIVE_DRIVER_VERSION,
            _ => false,
        }
}

fn build_evk4_device_capabilities(
    driver_version: &str,
    reported_bias_bounds: Option<&BTreeMap<&'static str, (i16, i16)>>,
) -> Result<Evk4DeviceCapabilities, ConfigurationError> {
    if driver_version.is_empty() || driver_version.len() > 128 {
        return Err(ConfigurationError::InvalidField("driver_version"));
    }
    let native_driver_0_17 = driver_version == NATIVE_DRIVER_VERSION;
    let python_driver_0_18 = matches!(
        driver_version,
        PYTHON_DRIVER_VERSION | PATCHED_PYTHON_DRIVER_VERSION
    );
    let native_bias_defaults = [124, 83, 0, 102, 77, 73, 91, 20, 140, 124, 148, 116, 81];
    let driver_default_provenance = if native_driver_0_17 {
        wire::DefaultProvenance::DriverCompiledConfiguration
    } else if python_driver_0_18 {
        wire::DefaultProvenance::DriverFactory
    } else {
        wire::DefaultProvenance::Unknown
    };
    let mut attributes = Vec::with_capacity(43);
    let bias_fields = [
        (wire::AttributeId::BiasPr, "biases.pr", "pr"),
        (wire::AttributeId::BiasFo, "biases.fo", "fo"),
        (wire::AttributeId::BiasHpf, "biases.hpf", "hpf"),
        (wire::AttributeId::BiasDiffOn, "biases.diff_on", "diff_on"),
        (wire::AttributeId::BiasDiff, "biases.diff", "diff"),
        (
            wire::AttributeId::BiasDiffOff,
            "biases.diff_off",
            "diff_off",
        ),
        (wire::AttributeId::BiasInv, "biases.inv", "inv"),
        (wire::AttributeId::BiasRefr, "biases.refr", "refr"),
        (wire::AttributeId::BiasReqpuy, "biases.reqpuy", "reqpuy"),
        (wire::AttributeId::BiasReqpux, "biases.reqpux", "reqpux"),
        (
            wire::AttributeId::BiasSendreqpdy,
            "biases.sendreqpdy",
            "sendreqpdy",
        ),
        (
            wire::AttributeId::BiasUnknown1,
            "biases.unknown_1",
            "unknown_1",
        ),
        (
            wire::AttributeId::BiasUnknown2,
            "biases.unknown_2",
            "unknown_2",
        ),
    ];
    let supported_biases = [
        wire::AttributeId::BiasFo,
        wire::AttributeId::BiasHpf,
        wire::AttributeId::BiasDiffOn,
        wire::AttributeId::BiasDiff,
        wire::AttributeId::BiasDiffOff,
        wire::AttributeId::BiasInv,
        wire::AttributeId::BiasRefr,
        wire::AttributeId::BiasReqpuy,
        wire::AttributeId::BiasReqpux,
        wire::AttributeId::BiasSendreqpdy,
        wire::AttributeId::BiasUnknown1,
        wire::AttributeId::BiasUnknown2,
    ];
    for (index, (id, path, name)) in bias_fields.into_iter().enumerate() {
        let default_value = if native_driver_0_17 {
            Some(CapabilityValue::Int16(native_bias_defaults[index]))
        } else if python_driver_0_18 {
            Some(CapabilityValue::Int16(0))
        } else {
            None
        };
        let writable = python_driver_0_18 || supported_biases.contains(&id);
        let dependency = if python_driver_0_18 {
            "int16 is the serialization type, not an operational range; apply only with device-reported bounds and freeze during recording"
        } else {
            match name {
                "pr" => {
                    "Raw BiasPr register exists in the driver, but IMX636 applicability is unqualified; no control is exposed"
                }
                "diff_on" | "diff_off" => {
                    "Unsigned 8-bit raw register representation only (0..=255); not a sensor-qualified safe range or calibrated contrast percentage"
                }
                "diff" => "Raw 8-bit register; SDK recommends not changing this value",
                "fo" => {
                    "Raw 8-bit bandwidth bias register; no calibrated unit or bound is available"
                }
                "hpf" => {
                    "Raw 8-bit high-pass bias register; no calibrated unit or bound is available"
                }
                "refr" => "Raw 8-bit refractory bias register; not a time value",
                _ => {
                    "Raw 8-bit register exposed by the pinned driver; user-facing sensor semantics are undocumented"
                }
            }
        };
        let bounds = if native_driver_0_17 && matches!(name, "diff_on" | "diff_off") {
            if reported_bias_bounds
                .and_then(|bounds| bounds.get(name))
                .is_some()
            {
                return Err(ConfigurationError::InvalidField(
                    "native threshold bounds cannot conflate safe range and wire representation",
                ));
            }
            raw_threshold_representation_bounds()
        } else {
            bias_bounds_descriptor(reported_bias_bounds, name)?
        };
        attributes.push(make_capability(
            id,
            path,
            wire::AttributeValueType::Int16,
            wire::AttributeUnit::Unspecified,
            false,
            writable,
            driver_default_provenance,
            default_value,
            !native_driver_0_17 && !python_driver_0_18,
            bounds,
            if writable {
                wire::ChangeMode::LiveUpdate
            } else {
                wire::ChangeMode::Unknown
            },
            if writable {
                wire::ReadbackMode::ApplicationShadow
            } else {
                wire::ReadbackMode::Unavailable
            },
            Some(dependency),
        ));
    }
    for (id, path, length) in [
        (wire::AttributeId::XMask, "x_mask", 20usize),
        (wire::AttributeId::YMask, "y_mask", 12usize),
        (wire::AttributeId::PixelMask, "pixel_mask", 21usize),
    ] {
        attributes.push(make_capability(
            id,
            path,
            wire::AttributeValueType::UInt64Vector,
            wire::AttributeUnit::BitWords,
            false,
            true,
            driver_default_provenance,
            Some(CapabilityValue::UInt64Vector(vec![0; length])),
            false,
            known_tuple_bounds(length as u16),
            wire::ChangeMode::LiveUpdate,
            wire::ReadbackMode::ApplicationShadow,
            Some(if python_driver_0_18 {
                "mask encoding is opaque except for the documented tuple cardinality and sensor geometry"
            } else if id == wire::AttributeId::PixelMask {
                "64 packed 21-bit, one-based sensor indices; zero disables a slot"
            } else {
                "fixed-width row or column mask; sensor-specific bit geometry is validated"
            }),
        ));
    }
    let sensor_flags = [
        (
            wire::AttributeId::MaskIntersectionOnly,
            "mask_intersection_only",
            false,
        ),
        (
            wire::AttributeId::EnableExternalTrigger,
            "enable_external_trigger",
            true,
        ),
        (wire::AttributeId::EnableOutput, "enable_output", true),
    ];
    for (id, path, default) in sensor_flags {
        attributes.push(make_capability(
            id,
            path,
            wire::AttributeValueType::Boolean,
            wire::AttributeUnit::Unspecified,
            false,
            true,
            driver_default_provenance,
            Some(CapabilityValue::Boolean(default)),
            false,
            unknown_bounds(),
            if id == wire::AttributeId::EnableExternalTrigger && !python_driver_0_18 {
                wire::ChangeMode::ReopenRequired
            } else {
                wire::ChangeMode::LiveUpdate
            },
            wire::ReadbackMode::ApplicationShadow,
            Some(if python_driver_0_18 {
                "driver accepts full-configuration updates; per-field timing and atomicity are unverified"
            } else if id == wire::AttributeId::EnableExternalTrigger {
                "EVK4 external-trigger input is applied only during device open"
            } else if id == wire::AttributeId::EnableOutput {
                "EVK4 event output enable is live-updatable; it is not Trigger Out"
            } else {
                "Live-updatable line-mask intersection mode; not a rectangle ROI"
            }),
        ));
    }
    attributes.push(make_capability(
        wire::AttributeId::Clock,
        "clock",
        wire::AttributeValueType::Clock,
        wire::AttributeUnit::Unspecified,
        false,
        true,
        driver_default_provenance,
        Some(CapabilityValue::Clock(wire::ClockValue::Internal)),
        false,
        unknown_bounds(),
        if python_driver_0_18 {
            wire::ChangeMode::LiveUpdate
        } else {
            wire::ChangeMode::ReopenRequired
        },
        wire::ReadbackMode::ApplicationShadow,
        Some(if python_driver_0_18 {
            "valid values are Internal, InternalWithOutputEnabled, External"
        } else {
            "EVK4 timing mode is applied only during device open; InternalWithOutputEnabled enables 1 MHz sync output, not Trigger Out"
        }),
    ));
    attributes.push(make_capability(
        wire::AttributeId::RateLimiter,
        "rate_limiter",
        wire::AttributeValueType::RateLimiter,
        wire::AttributeUnit::Unspecified,
        false,
        true,
        driver_default_provenance,
        None,
        true,
        unknown_bounds(),
        if python_driver_0_18 {
            wire::ChangeMode::LiveUpdate
        } else {
            wire::ChangeMode::ReopenRequired
        },
        wire::ReadbackMode::ApplicationShadow,
        Some(if python_driver_0_18 {
            "None is the driver default; when present reference_period_us is 1..=200 and maximum_events_per_period is uint32 with no documented hardware maximum"
        } else {
            "EVK4 ERC is applied only during device open; app period is 1..=200 microseconds and count must fit its 22-bit register"
        }),
    ));
    for (id, path, default, unit, value_type, change_mode, provenance) in [
        (
            wire::AttributeId::RingBufferLength,
            "ring.buffer_length",
            if python_driver_0_18 {
                131072u64
            } else {
                32768u64
            },
            wire::AttributeUnit::Bytes,
            wire::AttributeValueType::UInt64,
            wire::ChangeMode::ReopenRequired,
            wire::DefaultProvenance::HostTransport,
        ),
        (
            wire::AttributeId::RingLength,
            "ring.ring_length",
            if python_driver_0_18 { 4096 } else { 128 },
            wire::AttributeUnit::Buffers,
            wire::AttributeValueType::UInt64,
            wire::ChangeMode::ReopenRequired,
            wire::DefaultProvenance::HostTransport,
        ),
        (
            wire::AttributeId::ParallelSubmissions,
            "ring.parallel_submissions",
            if python_driver_0_18 { 32 } else { 16 },
            wire::AttributeUnit::Transfers,
            wire::AttributeValueType::UInt64,
            wire::ChangeMode::ReopenRequired,
            wire::DefaultProvenance::HostTransport,
        ),
        (
            wire::AttributeId::IteratorMaximumRawPackets,
            "iterator_maximum_raw_packets",
            if python_driver_0_18 { 64 } else { 0 },
            wire::AttributeUnit::Packets,
            wire::AttributeValueType::UInt64,
            if python_driver_0_18 {
                wire::ChangeMode::ReopenRequired
            } else {
                wire::ChangeMode::Unknown
            },
            if python_driver_0_18 {
                wire::DefaultProvenance::HostTransport
            } else {
                wire::DefaultProvenance::NoDefault
            },
        ),
    ] {
        let default_is_absent =
            id == wire::AttributeId::IteratorMaximumRawPackets && !python_driver_0_18;
        let default_value = (!default_is_absent).then_some(CapabilityValue::UInt64(default));
        attributes.push(make_capability(
            id,
            path,
            value_type,
            unit,
            false,
            python_driver_0_18,
            provenance,
            default_value,
            default_is_absent,
            unknown_bounds(),
            change_mode,
            wire::ReadbackMode::ApplicationShadow,
            Some(if python_driver_0_18 {
                "open-time host transport option; changing requires close and reopen"
            } else if default_is_absent {
                "raw-packet mode is unavailable in the decoded EVT3 adapter"
            } else {
                "fixed in this native worker; changing transport requires a new open-time API"
            }),
        ));
    }
    attributes.push(make_capability(
        wire::AttributeId::IteratorTimeout,
        "iterator_timeout_seconds",
        wire::AttributeValueType::Float64,
        wire::AttributeUnit::Seconds,
        false,
        python_driver_0_18,
        wire::DefaultProvenance::HostTransport,
        if python_driver_0_18 {
            None
        } else {
            Some(CapabilityValue::Float64(0.1))
        },
        python_driver_0_18,
        unknown_bounds(),
        wire::ChangeMode::ReopenRequired,
        wire::ReadbackMode::ApplicationShadow,
        Some(if python_driver_0_18 {
            "None selects driver behavior; open-time option requires reopen"
        } else {
            "fixed 100 ms native EVT3 read timeout; no live setter"
        }),
    ));
    attributes.push(make_capability(
        wire::AttributeId::RawPackets,
        "raw",
        wire::AttributeValueType::Boolean,
        wire::AttributeUnit::Unspecified,
        false,
        python_driver_0_18,
        wire::DefaultProvenance::HostTransport,
        Some(CapabilityValue::Boolean(false)),
        false,
        unknown_bounds(),
        if python_driver_0_18 {
            wire::ChangeMode::ReopenRequired
        } else {
            wire::ChangeMode::ReadOnly
        },
        wire::ReadbackMode::ApplicationShadow,
        Some(if python_driver_0_18 {
            "open-time packet mode; changing requires reopen"
        } else {
            "native worker decodes EVT3; no raw-packet mode setter"
        }),
    ));
    for (id, path) in [
        (wire::AttributeId::SerialSelector, "serial_selector"),
        (wire::AttributeId::AddressSelector, "address_selector"),
    ] {
        attributes.push(make_capability(
            id,
            path,
            wire::AttributeValueType::String,
            wire::AttributeUnit::Unspecified,
            false,
            python_driver_0_18,
            if python_driver_0_18 {
                wire::DefaultProvenance::HostTransport
            } else {
                wire::DefaultProvenance::NoDefault
            },
            None,
            true,
            unknown_bounds(),
            wire::ChangeMode::ReopenRequired,
            wire::ReadbackMode::ApplicationShadow,
            Some(if python_driver_0_18 {
                "open-time selector; changing requires reopen; address selection is not an EVK4 Ethernet control"
            } else if id == wire::AttributeId::SerialSelector {
                "native worker opens the first supported device; serial selection is not exposed in its launch API"
            } else {
                "address selector is not mapped by the native adapter"
            }),
        ));
    }
    let read_only = wire::ReadbackMode::Unavailable;
    let device_caps = [
        (
            wire::AttributeId::DeviceSerial,
            "serial",
            wire::AttributeValueType::String,
            wire::AttributeUnit::Unspecified,
        ),
        (
            wire::AttributeId::SensorWidth,
            "width",
            wire::AttributeValueType::UInt16,
            wire::AttributeUnit::Pixels,
        ),
        (
            wire::AttributeId::SensorHeight,
            "height",
            wire::AttributeValueType::UInt16,
            wire::AttributeUnit::Pixels,
        ),
        (
            wire::AttributeId::DeviceName,
            "name",
            wire::AttributeValueType::String,
            wire::AttributeUnit::Unspecified,
        ),
        (
            wire::AttributeId::Connection,
            "connection",
            wire::AttributeValueType::Connection,
            wire::AttributeUnit::Unspecified,
        ),
        (
            wire::AttributeId::TemperatureCelsius,
            "temperature_celsius",
            wire::AttributeValueType::Float64,
            wire::AttributeUnit::Celsius,
        ),
        (
            wire::AttributeId::Illuminance,
            "illuminance",
            wire::AttributeValueType::Int64,
            wire::AttributeUnit::Unspecified,
        ),
        (
            wire::AttributeId::Backlog,
            "backlog",
            wire::AttributeValueType::UInt64,
            wire::AttributeUnit::Packets,
        ),
        (
            wire::AttributeId::Overflow,
            "overflow",
            wire::AttributeValueType::Boolean,
            wire::AttributeUnit::Unspecified,
        ),
        (
            wire::AttributeId::SystemTime,
            "system_time",
            wire::AttributeValueType::Float64,
            wire::AttributeUnit::Seconds,
        ),
        (
            wire::AttributeId::RawPacketsReceived,
            "raw_packets",
            wire::AttributeValueType::UInt64,
            wire::AttributeUnit::Packets,
        ),
        (
            wire::AttributeId::DroppedPackets,
            "dropped_packets",
            wire::AttributeValueType::UInt64,
            wire::AttributeUnit::Packets,
        ),
        (
            wire::AttributeId::CurrentSensorTime,
            "current_sensor_time",
            wire::AttributeValueType::UInt64,
            wire::AttributeUnit::Microseconds,
        ),
    ];
    for (id, path, value_type, unit) in device_caps {
        let mut bounds = unknown_bounds();
        if matches!(
            id,
            wire::AttributeId::SensorWidth | wire::AttributeId::SensorHeight
        ) {
            bounds.knowledge = wire::ConstraintKnowledge::Known;
            bounds.provenance = wire::ConstraintProvenance::Geometry;
        }
        let readable = python_driver_0_18
            || matches!(
                id,
                wire::AttributeId::DeviceSerial
                    | wire::AttributeId::SensorWidth
                    | wire::AttributeId::SensorHeight
                    | wire::AttributeId::DeviceName
                    | wire::AttributeId::Backlog
                    | wire::AttributeId::CurrentSensorTime
            )
            || (!native_driver_0_17 && id == wire::AttributeId::SystemTime);
        attributes.push(make_capability(
            id,
            path,
            value_type,
            unit,
            readable,
            false,
            wire::DefaultProvenance::NoDefault,
            None,
            true,
            bounds,
            wire::ChangeMode::ReadOnly,
            if python_driver_0_18 {
                wire::ReadbackMode::DeviceReadback
            } else if readable {
                if matches!(
                    id,
                    wire::AttributeId::DeviceSerial
                        | wire::AttributeId::Backlog
                        | wire::AttributeId::CurrentSensorTime
                        | wire::AttributeId::SystemTime
                ) {
                    wire::ReadbackMode::DeviceReadback
                } else {
                    wire::ReadbackMode::ApplicationShadow
                }
            } else {
                read_only
            },
            (!readable).then_some("not surfaced by the pinned native worker"),
        ));
    }
    attributes.push(make_capability(
        wire::AttributeId::ClearBacklog,
        "clear_backlog.until",
        wire::AttributeValueType::UInt64,
        wire::AttributeUnit::Unspecified,
        false,
        python_driver_0_18,
        wire::DefaultProvenance::NoDefault,
        None,
        true,
        unknown_bounds(),
        if python_driver_0_18 {
            wire::ChangeMode::LiveUpdate
        } else {
            wire::ChangeMode::Unknown
        },
        wire::ReadbackMode::Unavailable,
        Some(if python_driver_0_18 {
            "mutates the software ring backlog only; not sensor configuration"
        } else {
            "native camera does not expose a software backlog clear operation"
        }),
    ));
    let mut descriptor = Evk4DeviceCapabilities {
        model: wire::DeviceModel::PropheseeEvk4,
        configuration_schema_version: CONFIGURATION_SCHEMA_VERSION,
        driver_name: "neuromorphic_drivers".into(),
        driver_version: driver_version.into(),
        width: 1280,
        height: 720,
        readback_mode: wire::ReadbackMode::Unavailable,
        attributes,
        features: vec![
            (
                wire::FeatureId::NoiseFilter,
                wire::FeatureSupport::NotImplemented,
            ),
            (
                wire::FeatureId::AntiFlicker,
                wire::FeatureSupport::NotImplemented,
            ),
            (
                wire::FeatureId::AutoExposure,
                wire::FeatureSupport::NotDeviceFeature,
            ),
        ],
    };
    descriptor
        .attributes
        .sort_by_key(|attribute| attribute.id.0);
    validate_device_capabilities_structure(&descriptor)?;
    Ok(descriptor)
}

fn build_evk3_hd_device_capabilities(
    driver_version: &str,
) -> Result<DeviceCapabilities, ConfigurationError> {
    let mut descriptor = build_evk4_device_capabilities(driver_version, None)?;
    descriptor.model = wire::DeviceModel::PropheseeEvk3Hd;
    let bias_defaults = [
        (wire::AttributeId::BiasPr, Some(0x69)),
        (wire::AttributeId::BiasFo, None),
        (wire::AttributeId::BiasHpf, Some(0x00)),
        (wire::AttributeId::BiasDiffOn, Some(0x73)),
        (wire::AttributeId::BiasDiff, Some(0x50)),
        (wire::AttributeId::BiasDiffOff, Some(0x34)),
        (wire::AttributeId::BiasInv, None),
        (wire::AttributeId::BiasRefr, Some(0x44)),
        (wire::AttributeId::BiasReqpuy, Some(0x94)),
        (wire::AttributeId::BiasReqpux, None),
        (wire::AttributeId::BiasSendreqpdy, None),
        (wire::AttributeId::BiasUnknown1, None),
        (wire::AttributeId::BiasUnknown2, None),
    ];
    for (id, default) in bias_defaults {
        let attribute = descriptor
            .attributes
            .iter_mut()
            .find(|attribute| attribute.id == id)
            .ok_or(ConfigurationError::InvalidField(
                "missing EVK3 bias capability",
            ))?;
        attribute.writable = false;
        attribute.change_mode = wire::ChangeMode::Unknown;
        attribute.readback_mode = wire::ReadbackMode::Unavailable;
        attribute.default_value = default.map(|value| CapabilityValue::Int16(value));
        attribute.default_is_absent = default.is_none();
        attribute.default_provenance = if default.is_some() {
            wire::DefaultProvenance::DriverCompiledConfiguration
        } else {
            wire::DefaultProvenance::NoDefault
        };
        attribute.bounds = unknown_bounds();
        attribute.dependency = Some(match id {
            wire::AttributeId::BiasFo => "EVK3 uses separate fo_p and fo_n registers; no canonical shared BiasFo mapping exists",
            wire::AttributeId::BiasPr => "EVK3 driver profile contains a raw PR register, but user-facing applicability is unqualified",
            wire::AttributeId::BiasDiffOn | wire::AttributeId::BiasDiffOff => "Raw ON/OFF threshold registers; not calibrated contrast percentages",
            wire::AttributeId::BiasDiff => "Raw register; SDK recommends not changing this value",
            wire::AttributeId::BiasInv | wire::AttributeId::BiasReqpuy => "EVK3 profile exists but the native adapter has no model-specific configuration route",
            _ if default.is_some() => "EVK3 driver compiled profile; this worker does not expose an EVK3 configuration route",
            _ => "Field has no corresponding EVK3 configuration value",
        }.into());
    }
    for id in [
        wire::AttributeId::XMask,
        wire::AttributeId::YMask,
        wire::AttributeId::MaskIntersectionOnly,
        wire::AttributeId::RateLimiter,
    ] {
        let attribute = descriptor
            .attributes
            .iter_mut()
            .find(|attribute| attribute.id == id)
            .ok_or(ConfigurationError::InvalidField(
                "missing EVK3 common capability",
            ))?;
        attribute.writable = false;
        attribute.readback_mode = wire::ReadbackMode::Unavailable;
        attribute.dependency = Some(
            "neuromorphic-drivers exposes this EVK3 field, but the native worker has no EVK3 configuration-state schema or apply route".into(),
        );
    }
    for id in [
        wire::AttributeId::PixelMask,
        wire::AttributeId::EnableExternalTrigger,
        wire::AttributeId::Clock,
        wire::AttributeId::EnableOutput,
    ] {
        let attribute = descriptor
            .attributes
            .iter_mut()
            .find(|attribute| attribute.id == id)
            .ok_or(ConfigurationError::InvalidField(
                "missing EVK4-only attribute",
            ))?;
        attribute.writable = false;
        attribute.default_value = None;
        attribute.default_is_absent = true;
        attribute.default_provenance = wire::DefaultProvenance::NoDefault;
        attribute.change_mode = wire::ChangeMode::Unknown;
        attribute.readback_mode = wire::ReadbackMode::Unavailable;
        attribute.dependency =
            Some("not present in the pinned EVK3 HD driver configuration".into());
    }
    validate_device_capabilities_structure(&descriptor)?;
    Ok(descriptor)
}

pub fn evk3_hd_device_capabilities(
    driver_version: &str,
) -> Result<DeviceCapabilities, ConfigurationError> {
    let descriptor = build_evk3_hd_device_capabilities(driver_version)?;
    validate_device_capabilities(&descriptor)?;
    Ok(descriptor)
}

pub fn evk4_device_capabilities(
    driver_version: &str,
    reported_bias_bounds: Option<&BTreeMap<&'static str, (i16, i16)>>,
) -> Result<Evk4DeviceCapabilities, ConfigurationError> {
    let descriptor = build_evk4_device_capabilities(driver_version, reported_bias_bounds)?;
    if capability_profile_supported(
        descriptor.model,
        &descriptor.driver_name,
        &descriptor.driver_version,
    ) {
        validate_device_capabilities(&descriptor)?;
    } else {
        validate_device_capabilities_structure(&descriptor)?;
    }
    Ok(descriptor)
}

pub fn evk4_device_capabilities_with_bias_defaults(
    driver_version: &str,
    reported_bias_bounds: Option<&BTreeMap<&'static str, (i16, i16)>>,
    defaults: &Biases,
) -> Result<Evk4DeviceCapabilities, ConfigurationError> {
    let descriptor = build_evk4_device_capabilities(driver_version, reported_bias_bounds)?;
    let expected = [
        (wire::AttributeId::BiasPr, defaults.pr),
        (wire::AttributeId::BiasFo, defaults.fo),
        (wire::AttributeId::BiasHpf, defaults.hpf),
        (wire::AttributeId::BiasDiffOn, defaults.diff_on),
        (wire::AttributeId::BiasDiff, defaults.diff),
        (wire::AttributeId::BiasDiffOff, defaults.diff_off),
        (wire::AttributeId::BiasInv, defaults.inv),
        (wire::AttributeId::BiasRefr, defaults.refr),
        (wire::AttributeId::BiasReqpuy, defaults.reqpuy),
        (wire::AttributeId::BiasReqpux, defaults.reqpux),
        (wire::AttributeId::BiasSendreqpdy, defaults.sendreqpdy),
        (wire::AttributeId::BiasUnknown1, defaults.unknown_1),
        (wire::AttributeId::BiasUnknown2, defaults.unknown_2),
    ];
    for (id, value) in expected {
        let attribute = descriptor
            .attributes
            .iter()
            .find(|attribute| attribute.id == id)
            .ok_or(ConfigurationError::InvalidField("missing bias default"))?;
        if attribute.default_value != Some(CapabilityValue::Int16(value)) {
            return Err(ConfigurationError::InvalidField(
                "bias defaults differ from driver profile",
            ));
        }
    }
    validate_device_capabilities(&descriptor)?;
    Ok(descriptor)
}

fn expected_value_type(value: &CapabilityValue) -> wire::AttributeValueType {
    match value {
        CapabilityValue::Int16(_) => wire::AttributeValueType::Int16,
        CapabilityValue::UInt16(_) => wire::AttributeValueType::UInt16,
        CapabilityValue::UInt32(_) => wire::AttributeValueType::UInt32,
        CapabilityValue::UInt64(_) => wire::AttributeValueType::UInt64,
        CapabilityValue::Int64(_) => wire::AttributeValueType::Int64,
        CapabilityValue::Float64(_) => wire::AttributeValueType::Float64,
        CapabilityValue::Boolean(_) => wire::AttributeValueType::Boolean,
        CapabilityValue::Clock(_) => wire::AttributeValueType::Clock,
        CapabilityValue::UInt64Vector(_) => wire::AttributeValueType::UInt64Vector,
        CapabilityValue::RateLimiter(_) => wire::AttributeValueType::RateLimiter,
        CapabilityValue::String(_) => wire::AttributeValueType::String,
        CapabilityValue::Connection(_) => wire::AttributeValueType::Connection,
    }
}

fn validate_device_capabilities_structure(
    descriptor: &Evk4DeviceCapabilities,
) -> Result<(), ConfigurationError> {
    if descriptor.configuration_schema_version != CONFIGURATION_SCHEMA_VERSION {
        return Err(ConfigurationError::UnsupportedSchemaVersion(
            descriptor.configuration_schema_version,
        ));
    }
    if descriptor.driver_name != "neuromorphic_drivers"
        || descriptor.driver_version.is_empty()
        || descriptor.driver_version.len() > 128
        || !matches!(
            descriptor.model,
            wire::DeviceModel::PropheseeEvk4 | wire::DeviceModel::PropheseeEvk3Hd
        )
        || descriptor.width == 0
        || descriptor.height == 0
        || descriptor.readback_mode != wire::ReadbackMode::Unavailable
        || descriptor.attributes.len() != 43
        || descriptor.features.len() != 3
    {
        return Err(ConfigurationError::InvalidField(
            "device capabilities header",
        ));
    }
    let mut ids = std::collections::BTreeSet::new();
    for attribute in &descriptor.attributes {
        if attribute.id == wire::AttributeId::Unknown || !ids.insert(attribute.id.0) {
            return Err(ConfigurationError::InvalidField(
                "duplicate or unknown attribute id",
            ));
        }
        if attribute.field_path.is_empty()
            || attribute.field_path.len() > 256
            || attribute
                .dependency
                .as_ref()
                .is_some_and(|value| value.len() > 1024)
            || attribute
                .default_value
                .as_ref()
                .is_some_and(|value| expected_value_type(value) != attribute.value_type)
        {
            return Err(ConfigurationError::InvalidField("attribute type or length"));
        }
        if attribute.default_is_absent == attribute.default_value.is_some()
            || (attribute.default_provenance == wire::DefaultProvenance::NoDefault
                && !attribute.default_is_absent)
        {
            return Err(ConfigurationError::InvalidField(
                "attribute default provenance",
            ));
        }
        if attribute.bounds.knowledge == wire::ConstraintKnowledge::Known {
            if attribute.bounds.minimum.is_some() != attribute.bounds.maximum.is_some() {
                return Err(ConfigurationError::InvalidField(
                    "incomplete attribute bounds",
                ));
            }
            for value in attribute
                .bounds
                .minimum
                .iter()
                .chain(attribute.bounds.maximum.iter())
            {
                if !matches!(attribute.value_type, wire::AttributeValueType::RateLimiter)
                    && expected_value_type(value) != attribute.value_type
                {
                    return Err(ConfigurationError::InvalidField("attribute bounds type"));
                }
            }
        } else if attribute.bounds.minimum.is_some()
            || attribute.bounds.maximum.is_some()
            || attribute.bounds.tuple_length != 0
        {
            if attribute.bounds.knowledge != wire::ConstraintKnowledge::Known {
                return Err(ConfigurationError::InvalidField(
                    "unknown bounds contain values",
                ));
            }
        }
        if attribute.writable && attribute.change_mode == wire::ChangeMode::ReadOnly {
            return Err(ConfigurationError::InvalidField(
                "writable readonly attribute",
            ));
        }
    }
    if ids.len() != 43 || (1..=43).any(|id| !ids.contains(&id)) {
        return Err(ConfigurationError::InvalidField(
            "incomplete attribute inventory",
        ));
    }
    Ok(())
}

pub fn validate_device_capabilities(
    descriptor: &Evk4DeviceCapabilities,
) -> Result<(), ConfigurationError> {
    validate_device_capabilities_structure(descriptor)?;
    if !capability_profile_supported(
        descriptor.model,
        &descriptor.driver_name,
        &descriptor.driver_version,
    ) {
        return Err(ConfigurationError::InvalidField(
            "unsupported device capability profile",
        ));
    }
    let mut reported_bias_bounds = BTreeMap::new();
    for (id, name) in [
        (wire::AttributeId::BiasPr, "pr"),
        (wire::AttributeId::BiasFo, "fo"),
        (wire::AttributeId::BiasHpf, "hpf"),
        (wire::AttributeId::BiasDiffOn, "diff_on"),
        (wire::AttributeId::BiasDiff, "diff"),
        (wire::AttributeId::BiasDiffOff, "diff_off"),
        (wire::AttributeId::BiasInv, "inv"),
        (wire::AttributeId::BiasRefr, "refr"),
        (wire::AttributeId::BiasReqpuy, "reqpuy"),
        (wire::AttributeId::BiasReqpux, "reqpux"),
        (wire::AttributeId::BiasSendreqpdy, "sendreqpdy"),
        (wire::AttributeId::BiasUnknown1, "unknown_1"),
        (wire::AttributeId::BiasUnknown2, "unknown_2"),
    ] {
        let attribute = descriptor
            .attributes
            .iter()
            .find(|attribute| attribute.id == id)
            .ok_or(ConfigurationError::InvalidField("missing bias capability"))?;
        let bounds = &attribute.bounds;
        if descriptor.model == wire::DeviceModel::PropheseeEvk4
            && descriptor.driver_version == NATIVE_DRIVER_VERSION
            && matches!(
                id,
                wire::AttributeId::BiasDiffOn | wire::AttributeId::BiasDiffOff
            )
        {
            if bounds.knowledge != wire::ConstraintKnowledge::Known
                || bounds.provenance != wire::ConstraintProvenance::WireType
                || bounds.minimum != Some(CapabilityValue::Int16(0))
                || bounds.maximum != Some(CapabilityValue::Int16(i16::from(u8::MAX)))
                || bounds.tuple_length != 0
                || bounds.minimum_provenance != wire::ConstraintProvenance::WireType
                || bounds.maximum_provenance != wire::ConstraintProvenance::WireType
            {
                return Err(ConfigurationError::InvalidField(
                    "native threshold wire representation bounds",
                ));
            }
            continue;
        }
        if bounds.knowledge == wire::ConstraintKnowledge::Known {
            if bounds.provenance != wire::ConstraintProvenance::DeviceReadback
                || bounds.minimum_provenance != wire::ConstraintProvenance::DeviceReadback
                || bounds.maximum_provenance != wire::ConstraintProvenance::DeviceReadback
                || bounds.tuple_length != 0
            {
                return Err(ConfigurationError::InvalidField("bias bounds provenance"));
            }
            let (Some(CapabilityValue::Int16(minimum)), Some(CapabilityValue::Int16(maximum))) =
                (&bounds.minimum, &bounds.maximum)
            else {
                return Err(ConfigurationError::InvalidField("bias bounds endpoints"));
            };
            if minimum > maximum {
                return Err(ConfigurationError::InvalidField("bias bounds order"));
            }
            reported_bias_bounds.insert(name, (*minimum, *maximum));
        }
    }
    let expected = match descriptor.model {
        wire::DeviceModel::PropheseeEvk4 => {
            build_evk4_device_capabilities(&descriptor.driver_version, Some(&reported_bias_bounds))?
        }
        wire::DeviceModel::PropheseeEvk3Hd => {
            build_evk3_hd_device_capabilities(&descriptor.driver_version)?
        }
        _ => return Err(ConfigurationError::UnsupportedModel),
    };
    if descriptor != &expected {
        return Err(ConfigurationError::InvalidField(
            "noncanonical capability metadata",
        ));
    }
    Ok(())
}

fn build_capability_value<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    value: &CapabilityValue,
) -> Result<
    (
        wire::AttributeValue,
        flatbuffers::WIPOffset<flatbuffers::UnionWIPOffset>,
    ),
    ConfigurationError,
> {
    let pair = match value {
        CapabilityValue::Int16(value) => (
            wire::AttributeValue::Int16Value,
            wire::Int16Value::create(builder, &wire::Int16ValueArgs { value: *value })
                .as_union_value(),
        ),
        CapabilityValue::UInt16(value) => (
            wire::AttributeValue::UInt16Value,
            wire::UInt16Value::create(builder, &wire::UInt16ValueArgs { value: *value })
                .as_union_value(),
        ),
        CapabilityValue::UInt32(value) => (
            wire::AttributeValue::UInt32Value,
            wire::UInt32Value::create(builder, &wire::UInt32ValueArgs { value: *value })
                .as_union_value(),
        ),
        CapabilityValue::UInt64(value) => (
            wire::AttributeValue::UInt64Value,
            wire::UInt64Value::create(builder, &wire::UInt64ValueArgs { value: *value })
                .as_union_value(),
        ),
        CapabilityValue::Int64(value) => (
            wire::AttributeValue::Int64Value,
            wire::Int64Value::create(builder, &wire::Int64ValueArgs { value: *value })
                .as_union_value(),
        ),
        CapabilityValue::Float64(value) if value.is_finite() => (
            wire::AttributeValue::Float64Value,
            wire::Float64Value::create(builder, &wire::Float64ValueArgs { value: *value })
                .as_union_value(),
        ),
        CapabilityValue::Float64(_) => {
            return Err(ConfigurationError::InvalidField(
                "nonfinite capability value",
            ));
        }
        CapabilityValue::Boolean(value) => (
            wire::AttributeValue::BooleanValue,
            wire::BooleanValue::create(builder, &wire::BooleanValueArgs { value: *value })
                .as_union_value(),
        ),
        CapabilityValue::Clock(value) => (
            wire::AttributeValue::ClockValueData,
            wire::ClockValueData::create(builder, &wire::ClockValueDataArgs { value: *value })
                .as_union_value(),
        ),
        CapabilityValue::UInt64Vector(values) => {
            let vector = builder.create_vector(values);
            (
                wire::AttributeValue::UInt64VectorValue,
                wire::UInt64VectorValue::create(
                    builder,
                    &wire::UInt64VectorValueArgs {
                        values: Some(vector),
                    },
                )
                .as_union_value(),
            )
        }
        CapabilityValue::RateLimiter(value) => (
            wire::AttributeValue::RateLimiterValue,
            wire::RateLimiterValue::create(
                builder,
                &wire::RateLimiterValueArgs {
                    reference_period_us: value.reference_period_us,
                    maximum_events_per_period: value.maximum_events_per_period,
                },
            )
            .as_union_value(),
        ),
        CapabilityValue::String(value) => {
            if value.len() > 1024 {
                return Err(ConfigurationError::InvalidField("capability string length"));
            }
            let string = builder.create_string(value);
            (
                wire::AttributeValue::StringValue,
                wire::StringValue::create(
                    builder,
                    &wire::StringValueArgs {
                        value: Some(string),
                    },
                )
                .as_union_value(),
            )
        }
        CapabilityValue::Connection(value) => (
            wire::AttributeValue::ConnectionValue,
            wire::ConnectionValue::create(builder, &wire::ConnectionValueArgs { value: *value })
                .as_union_value(),
        ),
    };
    Ok(pair)
}

fn build_attribute<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    attribute: &AttributeCapabilityDescriptor,
) -> Result<flatbuffers::WIPOffset<wire::AttributeCapability<'a>>, ConfigurationError> {
    let path = builder.create_string(&attribute.field_path);
    let dependency = attribute
        .dependency
        .as_deref()
        .map(|value| builder.create_string(value));
    let default = attribute
        .default_value
        .as_ref()
        .map(|value| build_capability_value(builder, value))
        .transpose()?;
    let minimum = attribute
        .bounds
        .minimum
        .as_ref()
        .map(|value| build_capability_value(builder, value))
        .transpose()?;
    let maximum = attribute
        .bounds
        .maximum
        .as_ref()
        .map(|value| build_capability_value(builder, value))
        .transpose()?;
    let bounds = wire::AttributeBounds::create(
        builder,
        &wire::AttributeBoundsArgs {
            knowledge: attribute.bounds.knowledge,
            provenance: attribute.bounds.provenance,
            minimum_type: minimum.map_or(wire::AttributeValue::NONE, |item| item.0),
            minimum: minimum.map(|item| item.1),
            maximum_type: maximum.map_or(wire::AttributeValue::NONE, |item| item.0),
            maximum: maximum.map(|item| item.1),
            tuple_length: attribute.bounds.tuple_length,
            minimum_provenance: attribute.bounds.minimum_provenance,
            maximum_provenance: attribute.bounds.maximum_provenance,
        },
    );
    Ok(wire::AttributeCapability::create(
        builder,
        &wire::AttributeCapabilityArgs {
            id: attribute.id,
            field_path: Some(path),
            value_type: attribute.value_type,
            unit: attribute.unit,
            readable: attribute.readable,
            writable: attribute.writable,
            default_provenance: attribute.default_provenance,
            default_value_type: default.map_or(wire::AttributeValue::NONE, |item| item.0),
            default_value: default.map(|item| item.1),
            default_is_absent: attribute.default_is_absent,
            bounds: Some(bounds),
            change_mode: attribute.change_mode,
            readback_mode: attribute.readback_mode,
            dependency,
        },
    ))
}

pub fn encode_device_capabilities(
    descriptor: &Evk4DeviceCapabilities,
) -> Result<Vec<u8>, ConfigurationError> {
    encode_device_capabilities_with_versions(
        descriptor,
        PROTOCOL_VERSION,
        CONFIGURATION_SCHEMA_VERSION,
    )
}

fn encode_device_capabilities_with_versions(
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
        },
    );
    let envelope = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: protocol_version,
            payload_type: wire::Payload::DeviceCapabilities,
            payload: Some(payload.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    let packet = builder.finished_data().to_vec();
    if packet.len() > MAX_ENVELOPE_BYTES {
        return Err(ConfigurationError::TooLarge);
    }
    Ok(packet)
}

fn capability_value_matches<'a>(
    actual: Option<flatbuffers::Table<'a>>,
    expected: &CapabilityValue,
) -> bool {
    let Some(table) = actual else {
        return false;
    };
    match expected {
        CapabilityValue::Int16(value) => {
            unsafe { wire::Int16Value::init_from_table(table) }.value() == *value
        }
        CapabilityValue::UInt16(value) => {
            unsafe { wire::UInt16Value::init_from_table(table) }.value() == *value
        }
        CapabilityValue::UInt32(value) => {
            unsafe { wire::UInt32Value::init_from_table(table) }.value() == *value
        }
        CapabilityValue::UInt64(value) => {
            unsafe { wire::UInt64Value::init_from_table(table) }.value() == *value
        }
        CapabilityValue::Int64(value) => {
            unsafe { wire::Int64Value::init_from_table(table) }.value() == *value
        }
        CapabilityValue::Float64(value) => {
            unsafe { wire::Float64Value::init_from_table(table) }.value() == *value
        }
        CapabilityValue::Boolean(value) => {
            unsafe { wire::BooleanValue::init_from_table(table) }.value() == *value
        }
        CapabilityValue::Clock(value) => {
            unsafe { wire::ClockValueData::init_from_table(table) }.value() == *value
        }
        CapabilityValue::UInt64Vector(value) => {
            unsafe { wire::UInt64VectorValue::init_from_table(table) }
                .values()
                .is_some_and(|items| items.iter().eq(value.iter().copied()))
        }
        CapabilityValue::RateLimiter(value) => {
            let item = unsafe { wire::RateLimiterValue::init_from_table(table) };
            item.reference_period_us() == value.reference_period_us
                && item.maximum_events_per_period() == value.maximum_events_per_period
        }
        CapabilityValue::String(value) => unsafe { wire::StringValue::init_from_table(table) }
            .value()
            .is_some_and(|item| item == value),
        CapabilityValue::Connection(value) => {
            unsafe { wire::ConnectionValue::init_from_table(table) }.value() == *value
        }
    }
}

fn capability_default_matches<'a>(
    actual: wire::AttributeCapability<'a>,
    expected: Option<&CapabilityValue>,
) -> bool {
    match expected {
        None => {
            actual.default_value_type() == wire::AttributeValue::NONE && actual.default_is_absent()
        }
        Some(value) => {
            let expected_union = match value {
                CapabilityValue::Int16(_) => wire::AttributeValue::Int16Value,
                CapabilityValue::UInt16(_) => wire::AttributeValue::UInt16Value,
                CapabilityValue::UInt32(_) => wire::AttributeValue::UInt32Value,
                CapabilityValue::UInt64(_) => wire::AttributeValue::UInt64Value,
                CapabilityValue::Int64(_) => wire::AttributeValue::Int64Value,
                CapabilityValue::Float64(_) => wire::AttributeValue::Float64Value,
                CapabilityValue::Boolean(_) => wire::AttributeValue::BooleanValue,
                CapabilityValue::Clock(_) => wire::AttributeValue::ClockValueData,
                CapabilityValue::UInt64Vector(_) => wire::AttributeValue::UInt64VectorValue,
                CapabilityValue::RateLimiter(_) => wire::AttributeValue::RateLimiterValue,
                CapabilityValue::String(_) => wire::AttributeValue::StringValue,
                CapabilityValue::Connection(_) => wire::AttributeValue::ConnectionValue,
            };
            actual.default_value_type() == expected_union
                && !actual.default_is_absent()
                && capability_value_matches(actual.default_value(), value)
        }
    }
}

pub fn decode_device_capabilities(
    packet: &[u8],
) -> Result<Evk4DeviceCapabilities, ConfigurationError> {
    if packet.len() < 12 {
        return Err(ConfigurationError::InvalidLength);
    }
    if packet.len() > MAX_ENVELOPE_BYTES {
        return Err(ConfigurationError::TooLarge);
    }
    let declared = u32::from_le_bytes(packet[..4].try_into().unwrap()) as usize;
    if declared != packet.len() - 4 {
        return Err(ConfigurationError::InvalidLength);
    }
    if !flatbuffers::buffer_has_identifier(packet, "PCAP", true) {
        return Err(ConfigurationError::InvalidFlatbuffer(
            "bad identifier".into(),
        ));
    }
    let envelope =
        wire::size_prefixed_root_as_envelope_with_opts(&VerifierOptions::default(), packet)
            .map_err(|error| ConfigurationError::InvalidFlatbuffer(error.to_string()))?;
    if envelope.version() != PROTOCOL_VERSION {
        return Err(ConfigurationError::UnsupportedProtocolVersion(
            envelope.version(),
        ));
    }
    if envelope.payload_type() != wire::Payload::DeviceCapabilities {
        return Err(ConfigurationError::WrongPayloadType);
    }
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
                let name = match item.id().0 {
                    1 => "pr",
                    2 => "fo",
                    3 => "hpf",
                    4 => "diff_on",
                    5 => "diff",
                    6 => "diff_off",
                    7 => "inv",
                    8 => "refr",
                    9 => "reqpuy",
                    10 => "reqpux",
                    11 => "sendreqpdy",
                    12 => "unknown_1",
                    13 => "unknown_2",
                    _ => unreachable!(),
                };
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
    let mut expected = match table.model() {
        wire::DeviceModel::PropheseeEvk4 => {
            evk4_device_capabilities(driver_version, Some(&reported))?
        }
        wire::DeviceModel::PropheseeEvk3Hd => evk3_hd_device_capabilities(driver_version)?,
        _ => return Err(ConfigurationError::UnsupportedModel),
    };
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
        ) {
            if !capability_value_matches(bounds.minimum(), expected_min)
                || !capability_value_matches(bounds.maximum(), expected_max)
            {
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
    Ok(expected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};

    fn fixture() -> ConfigurationState {
        let requested = DeviceSensorConfiguration {
            biases: Biases {
                pr: 7,
                diff_on: -13,
                unknown_1: 2,
                ..Biases::default()
            },
            x_mask: [1u64].into_iter().chain([0; 19]).collect(),
            y_mask: [2u64].into_iter().chain([0; 11]).collect(),
            pixel_mask: [3u64].into_iter().chain([0; 20]).collect(),
            mask_intersection_only: true,
            clock: wire::ClockValue::External,
            rate_limiter: Some(RateLimiter {
                reference_period_us: 200,
                maximum_events_per_period: 4_000_000_000,
            }),
            ..DeviceSensorConfiguration::default()
        };
        ConfigurationState {
            session_generation: 41,
            request_id: 9,
            requested: requested.clone(),
            current: Some(DeviceSensorConfiguration::default()),
            current_origin: wire::ValueOrigin::ApplicationShadow,
            applied: Some(requested),
            applied_origin: wire::ValueOrigin::ApplicationShadow,
            apply_status: wire::ApplyStatus::AppliedUnverified,
            readback_mode: wire::ReadbackMode::ApplicationShadow,
            acknowledged_request_id: 9,
            transport: TransportOptions {
                iterator_timeout_seconds: Some(0.25),
                raw: true,
                serial_selector: Some("EVK4-fixture".into()),
                ..TransportOptions::default()
            },
            visualization: VisualizationSettings {
                display_mode: wire::DisplayMode::Automatic,
                display_preset: wire::DisplayPreset::Detail,
                ..VisualizationSettings::default()
            },
            recording: RecordingState {
                session_generation: 41,
                ..RecordingState::default()
            },
            error: None,
        }
    }

    #[test]
    fn reopen_validator_accepts_only_native_open_time_clock_trigger_and_erc_changes() {
        let before = DeviceSensorConfiguration::default();
        let mut after = before.clone();
        after.clock = wire::ClockValue::External;
        after.enable_external_trigger = false;
        after.rate_limiter = Some(RateLimiter {
            reference_period_us: 31,
            maximum_events_per_period: 4_000_000,
        });
        let capabilities = evk4_device_capabilities("0.17.0", None).unwrap();

        assert_eq!(
            validate_reopen_sensor_configuration(&before, &after, &capabilities),
            Ok(true)
        );

        after.biases.fo = 1;
        assert!(matches!(
            validate_reopen_sensor_configuration(&before, &after, &capabilities),
            Err(ConfigurationError::InvalidField(_))
        ));
    }

    #[test]
    fn reopen_validator_rejects_live_profile_and_oversized_erc_values() {
        let before = DeviceSensorConfiguration::default();
        let mut after = before.clone();
        after.clock = wire::ClockValue::External;
        let mut live_capabilities = evk4_device_capabilities("0.18.2", None).unwrap();

        assert!(matches!(
            validate_reopen_sensor_configuration(&before, &after, &live_capabilities),
            Err(ConfigurationError::InvalidField(_))
        ));

        let capabilities = evk4_device_capabilities("0.17.0", None).unwrap();
        after.clock = before.clock;
        after.rate_limiter = Some(RateLimiter {
            reference_period_us: 1,
            maximum_events_per_period: 1 << 22,
        });
        assert_eq!(
            validate_reopen_sensor_configuration(&before, &after, &capabilities),
            Err(ConfigurationError::BoundsViolation(
                "rate_limiter.maximum_events_per_period"
            ))
        );

        live_capabilities.model = wire::DeviceModel::Unknown;
        assert_eq!(
            validate_reopen_sensor_configuration(&before, &before, &live_capabilities),
            Err(ConfigurationError::UnsupportedModel)
        );
    }

    #[test]
    fn production_flatbuffer_round_trip_preserves_groups_and_shadow_status() {
        let state = fixture();
        let bytes = encode_configuration_state(&state).unwrap();
        let decoded = decode_configuration_state(&bytes, Some(41), Some(8), None).unwrap();
        assert_eq!(decoded, state);
        assert_eq!(decoded.readback_mode, wire::ReadbackMode::ApplicationShadow);
        assert_ne!(decoded.applied_origin, wire::ValueOrigin::DeviceReadback);
    }

    #[test]
    fn rejects_mask_bounds_generation_ack_type_and_version_errors() {
        let mut invalid = fixture();
        invalid.requested.x_mask.pop();
        assert_eq!(
            validate_configuration_state(&invalid, None, None, None),
            Err(ConfigurationError::InvalidMaskLength("x_mask"))
        );
        let mut invalid = fixture();
        invalid
            .requested
            .rate_limiter
            .as_mut()
            .unwrap()
            .reference_period_us = 201;
        assert_eq!(
            validate_configuration_state(&invalid, None, None, None),
            Err(ConfigurationError::BoundsViolation(
                "rate_limiter.reference_period_us"
            ))
        );
        let mut bounds = BTreeMap::new();
        bounds.insert("pr", (-2, 2));
        assert_eq!(
            validate_sensor_configuration(&fixture().requested, Some(&bounds)),
            Err(ConfigurationError::BoundsViolation("bias"))
        );
        let mut invalid = fixture();
        invalid.session_generation = 42;
        assert_eq!(
            validate_configuration_state(&invalid, Some(41), None, None),
            Err(ConfigurationError::InvalidGeneration)
        );
        let mut invalid = fixture();
        invalid.acknowledged_request_id = 0;
        assert_eq!(
            validate_configuration_state(&invalid, None, None, None),
            Err(ConfigurationError::InvalidAcknowledgement)
        );
        let bytes = encode_configuration_state_with_versions(&fixture(), 2, 1).unwrap();
        assert_eq!(
            decode_configuration_state(&bytes, None, None, None),
            Err(ConfigurationError::UnsupportedProtocolVersion(2))
        );
        let bytes = encode_configuration_state_with_versions(&fixture(), 1, 2).unwrap();
        assert_eq!(
            decode_configuration_state(&bytes, None, None, None),
            Err(ConfigurationError::UnsupportedSchemaVersion(2))
        );
        let capabilities = evk4_device_capabilities("0.17.0", None).unwrap();
        let command = encode_device_capabilities(&capabilities).unwrap();
        assert_eq!(
            decode_configuration_state(&command, None, None, None),
            Err(ConfigurationError::WrongPayloadType)
        );
    }

    #[test]
    fn evk4_pixel_mask_validation_matches_driver_geometry_at_all_64_entries() {
        let mut valid = DeviceSensorConfiguration::default();
        valid.pixel_mask[0] = 1280 * 720;
        assert!(validate_sensor_configuration(&valid, None).is_ok());

        let mut invalid = DeviceSensorConfiguration::default();
        invalid.pixel_mask[0] = 1280 * 720 + 1;
        assert_eq!(
            validate_sensor_configuration(&invalid, None),
            Err(ConfigurationError::BoundsViolation("pixel_mask.entry"))
        );

        let mut invalid_last = DeviceSensorConfiguration::default();
        for bit in 0..21 {
            invalid_last.pixel_mask[bit] |= 1u64 << 63;
        }
        assert_eq!(
            validate_sensor_configuration(&invalid_last, None),
            Err(ConfigurationError::BoundsViolation("pixel_mask.entry"))
        );
    }

    #[test]
    fn evk4_capabilities_publish_actual_factory_bias_register_defaults() {
        let defaults = Biases {
            pr: 0x7c,
            fo: 0x53,
            hpf: 0,
            diff_on: 0x66,
            diff: 0x4d,
            diff_off: 0x49,
            inv: 0x5b,
            refr: 0x14,
            reqpuy: 0x8c,
            reqpux: 0x7c,
            sendreqpdy: 0x94,
            unknown_1: 0x74,
            unknown_2: 0x51,
        };
        let descriptor =
            evk4_device_capabilities_with_bias_defaults("0.17.0", None, &defaults).unwrap();
        let bias_values = descriptor.attributes[..13]
            .iter()
            .map(|attribute| attribute.default_value.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            bias_values,
            [124, 83, 0, 102, 77, 73, 91, 20, 140, 124, 148, 116, 81]
                .into_iter()
                .map(|value| Some(CapabilityValue::Int16(value)))
                .collect::<Vec<_>>()
        );
        for attribute in &descriptor.attributes[..13] {
            if matches!(
                attribute.id,
                wire::AttributeId::BiasDiffOn | wire::AttributeId::BiasDiffOff
            ) {
                assert_eq!(attribute.bounds.knowledge, wire::ConstraintKnowledge::Known);
                assert_eq!(
                    attribute.bounds.provenance,
                    wire::ConstraintProvenance::WireType
                );
                assert_eq!(attribute.bounds.minimum, Some(CapabilityValue::Int16(0)));
                assert_eq!(
                    attribute.bounds.maximum,
                    Some(CapabilityValue::Int16(i16::from(u8::MAX)))
                );
                assert_eq!(
                    attribute.bounds.minimum_provenance,
                    wire::ConstraintProvenance::WireType
                );
                assert_eq!(
                    attribute.bounds.maximum_provenance,
                    wire::ConstraintProvenance::WireType
                );
            } else {
                assert_eq!(
                    attribute.bounds.knowledge,
                    wire::ConstraintKnowledge::Unknown
                );
            }
        }
        let packet = encode_device_capabilities(&descriptor).unwrap();
        assert_eq!(decode_device_capabilities(&packet).unwrap(), descriptor);
    }

    #[test]
    fn enforces_the_four_mib_envelope_limit() {
        let mut state = fixture();
        state.error = Some("x".repeat(MAX_ENVELOPE_BYTES));
        assert_eq!(
            encode_configuration_state(&state),
            Err(ConfigurationError::TooLarge)
        );
    }

    #[test]
    fn rust_and_python_codecs_exchange_the_same_fixture() {
        let python = crate::backend_paths::python();
        let bridge =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/test_configuration.py");
        let python_packet = Command::new(&python)
            .arg("-B")
            .arg(&bridge)
            .arg("--emit-python-fixture")
            .output()
            .unwrap();
        assert!(
            python_packet.status.success(),
            "{}",
            String::from_utf8_lossy(&python_packet.stderr)
        );
        assert_eq!(
            decode_configuration_state(&python_packet.stdout, Some(41), Some(8), None).unwrap(),
            fixture()
        );
        let rust_packet = encode_configuration_state(&fixture()).unwrap();
        let mut child = Command::new(&python)
            .arg("-B")
            .arg(&bridge)
            .arg("--verify-rust-fixture")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&rust_packet).unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[test]
    fn transport_permissions_remain_specific_to_the_qualified_driver_profile() {
        let native = evk4_device_capabilities(NATIVE_DRIVER_VERSION, None).unwrap();
        let legacy = evk4_device_capabilities(PYTHON_DRIVER_VERSION, None).unwrap();
        for id in [
            wire::AttributeId::RingBufferLength,
            wire::AttributeId::RingLength,
            wire::AttributeId::ParallelSubmissions,
            wire::AttributeId::IteratorMaximumRawPackets,
            wire::AttributeId::IteratorTimeout,
            wire::AttributeId::RawPackets,
            wire::AttributeId::SerialSelector,
            wire::AttributeId::AddressSelector,
        ] {
            let native_attribute = native.attributes.iter().find(|item| item.id == id).unwrap();
            let legacy_attribute = legacy.attributes.iter().find(|item| item.id == id).unwrap();
            assert!(!native_attribute.writable, "native {id:?}");
            assert!(legacy_attribute.writable, "legacy {id:?}");
            assert_eq!(
                legacy_attribute.change_mode,
                wire::ChangeMode::ReopenRequired
            );
        }
    }

    #[test]
    fn native_and_legacy_capability_profiles_exchange_with_python() {
        let profiles = [
            (
                "native-evk4",
                evk4_device_capabilities(NATIVE_DRIVER_VERSION, None).unwrap(),
            ),
            (
                "python-evk4",
                evk4_device_capabilities(PYTHON_DRIVER_VERSION, None).unwrap(),
            ),
            (
                "python-patched-evk4",
                evk4_device_capabilities(PATCHED_PYTHON_DRIVER_VERSION, None).unwrap(),
            ),
            (
                "native-evk3",
                evk3_hd_device_capabilities(NATIVE_DRIVER_VERSION).unwrap(),
            ),
        ];
        let python = crate::backend_paths::python();
        let bridge =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/test_configuration.py");
        for (profile, descriptor) in profiles {
            let rust_packet = encode_device_capabilities(&descriptor).unwrap();
            let mut verifier = Command::new(&python)
                .arg("-B")
                .arg(&bridge)
                .arg("--verify-rust-capabilities")
                .arg(profile)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            verifier
                .stdin
                .take()
                .unwrap()
                .write_all(&rust_packet)
                .unwrap();
            let result = verifier.wait_with_output().unwrap();
            assert!(
                result.status.success(),
                "{profile}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert_eq!(
                decode_device_capabilities(&result.stdout).unwrap(),
                descriptor,
                "Python re-encoding changed the {profile} profile"
            );

            let python_packet = Command::new(&python)
                .arg("-B")
                .arg(&bridge)
                .arg("--emit-python-capabilities")
                .arg(profile)
                .output()
                .unwrap();
            assert!(
                python_packet.status.success(),
                "{profile}: {}",
                String::from_utf8_lossy(&python_packet.stderr)
            );
            assert_eq!(
                decode_device_capabilities(&python_packet.stdout).unwrap(),
                descriptor,
                "Rust rejected Python's {profile} packet"
            );
        }
        let mut unqualified = evk4_device_capabilities(NATIVE_DRIVER_VERSION, None).unwrap();
        unqualified.driver_version = "0.17".into();
        assert!(encode_device_capabilities(&unqualified).is_err());
    }

    #[test]
    fn evk4_capability_codec_round_trips_cross_language_and_rejects_bad_metadata() {
        let descriptor = evk4_device_capabilities(PYTHON_DRIVER_VERSION, None).unwrap();
        assert_eq!(
            descriptor
                .attributes
                .iter()
                .map(|item| item.id.0)
                .collect::<Vec<_>>(),
            (1..=43).collect::<Vec<_>>()
        );
        assert_eq!(
            descriptor.attributes[0].bounds.knowledge,
            wire::ConstraintKnowledge::Unknown
        );
        let encoded = encode_device_capabilities(&descriptor).unwrap();
        assert_eq!(decode_device_capabilities(&encoded).unwrap(), descriptor);
        let system_time = descriptor
            .attributes
            .iter()
            .find(|attribute| attribute.id == wire::AttributeId::SystemTime)
            .unwrap();
        assert_eq!(system_time.field_path, "system_time");
        assert_eq!(system_time.value_type, wire::AttributeValueType::Float64);
        assert_eq!(system_time.unit, wire::AttributeUnit::Seconds);
        assert!(system_time.readable);
        assert!(!system_time.writable);
        assert_eq!(
            system_time.readback_mode,
            wire::ReadbackMode::DeviceReadback
        );
        let mut reported_bias_bounds = std::collections::BTreeMap::new();
        reported_bias_bounds.insert("pr", (-12i16, 21i16));
        let bounded =
            evk4_device_capabilities(PYTHON_DRIVER_VERSION, Some(&reported_bias_bounds)).unwrap();
        let bounded_packet = encode_device_capabilities(&bounded).unwrap();
        assert_eq!(
            decode_device_capabilities(&bounded_packet).unwrap(),
            bounded
        );

        fn assert_rejected(descriptor: Evk4DeviceCapabilities) {
            assert!(validate_device_capabilities(&descriptor).is_err());
            assert!(encode_device_capabilities(&descriptor).is_err());
        }

        let mut invalid = descriptor.clone();
        let serial = invalid
            .attributes
            .iter_mut()
            .find(|attribute| attribute.id == wire::AttributeId::DeviceSerial)
            .unwrap();
        serial.writable = true;
        serial.change_mode = wire::ChangeMode::LiveUpdate;
        serial.readback_mode = wire::ReadbackMode::ApplicationShadow;
        assert_rejected(invalid);

        let mut invalid = descriptor.clone();
        invalid
            .attributes
            .iter_mut()
            .find(|attribute| attribute.id == wire::AttributeId::DeviceSerial)
            .unwrap()
            .field_path = "serial_selector".into();
        assert_rejected(invalid);

        let mut invalid = descriptor.clone();
        invalid
            .attributes
            .iter_mut()
            .find(|attribute| attribute.id == wire::AttributeId::IteratorTimeout)
            .unwrap()
            .unit = wire::AttributeUnit::Unspecified;
        assert_rejected(invalid);

        let mut invalid = descriptor.clone();
        invalid
            .attributes
            .iter_mut()
            .find(|attribute| attribute.id == wire::AttributeId::RingBufferLength)
            .unwrap()
            .default_value = Some(CapabilityValue::UInt64(65536));
        assert_rejected(invalid);

        let mut invalid = descriptor.clone();
        invalid
            .attributes
            .iter_mut()
            .find(|attribute| attribute.id == wire::AttributeId::RingBufferLength)
            .unwrap()
            .dependency = Some("policy override".into());
        assert_rejected(invalid);

        let mut invalid = descriptor.clone();
        invalid
            .attributes
            .iter_mut()
            .find(|attribute| attribute.id == wire::AttributeId::DeviceSerial)
            .unwrap()
            .change_mode = wire::ChangeMode::LiveUpdate;
        assert_rejected(invalid);

        let mut invalid = descriptor.clone();
        invalid
            .attributes
            .iter_mut()
            .find(|attribute| attribute.id == wire::AttributeId::DeviceSerial)
            .unwrap()
            .readback_mode = wire::ReadbackMode::Unavailable;
        assert_rejected(invalid);

        let mut invalid = descriptor.clone();
        invalid
            .attributes
            .iter_mut()
            .find(|attribute| attribute.id == wire::AttributeId::DeviceSerial)
            .unwrap()
            .default_provenance = wire::DefaultProvenance::HostTransport;
        assert_rejected(invalid);

        let mut invalid = bounded.clone();
        invalid.attributes[0].bounds.minimum = Some(CapabilityValue::Int16(22));
        assert_rejected(invalid);

        let mut invalid = bounded.clone();
        invalid.attributes[0].bounds.maximum = None;
        assert_rejected(invalid);

        let mut invalid = bounded.clone();
        invalid.attributes[0].bounds.minimum_provenance = wire::ConstraintProvenance::WireType;
        assert_rejected(invalid);

        let mut invalid = descriptor.clone();
        invalid.attributes[0].default_value = Some(CapabilityValue::Boolean(true));
        assert!(validate_device_capabilities(&invalid).is_err());
        let mut invalid = descriptor.clone();
        invalid.attributes[1].id = invalid.attributes[0].id;
        assert!(validate_device_capabilities(&invalid).is_err());
        let mut invalid = descriptor.clone();
        invalid.attributes[0].field_path = "x".repeat(257);
        assert!(validate_device_capabilities(&invalid).is_err());
        assert!(matches!(
            decode_device_capabilities(&encoded[..encoded.len() - 1]),
            Err(ConfigurationError::InvalidLength)
        ));
        assert!(matches!(
            decode_device_capabilities(&vec![0; MAX_ENVELOPE_BYTES + 1]),
            Err(ConfigurationError::TooLarge)
        ));
        let protocol_two = encode_device_capabilities_with_versions(&descriptor, 2, 1).unwrap();
        assert!(matches!(
            decode_device_capabilities(&protocol_two),
            Err(ConfigurationError::UnsupportedProtocolVersion(2))
        ));
        let schema_two = encode_device_capabilities_with_versions(&descriptor, 1, 2).unwrap();
        assert!(matches!(
            decode_device_capabilities(&schema_two),
            Err(ConfigurationError::UnsupportedSchemaVersion(2))
        ));

        let python = crate::backend_paths::python();
        let bridge =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/test_configuration.py");
        let python_packet = Command::new(&python)
            .arg("-B")
            .arg(&bridge)
            .arg("--emit-python-capabilities")
            .output()
            .unwrap();
        assert!(
            python_packet.status.success(),
            "{}",
            String::from_utf8_lossy(&python_packet.stderr)
        );
        assert_eq!(
            decode_device_capabilities(&python_packet.stdout).unwrap(),
            descriptor
        );
        let mut child = Command::new(&python)
            .arg("-B")
            .arg(&bridge)
            .arg("--verify-rust-capabilities")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&encoded).unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
}
