from __future__ import annotations

import importlib
import math
import pathlib
import struct
import sys
from collections.abc import Mapping
from dataclasses import dataclass, field, replace
from enum import IntEnum

import flatbuffers

FB_ROOT = pathlib.Path(__file__).with_name("fbgen")
if str(FB_ROOT) not in sys.path:
    sys.path.insert(0, str(FB_ROOT))

FbApplyStatus = importlib.import_module("Capture.Wire.ApplyStatus")
FbAttributeBounds = importlib.import_module("Capture.Wire.AttributeBounds")
FbAttributeCapability = importlib.import_module("Capture.Wire.AttributeCapability")
FbAttributeId = importlib.import_module("Capture.Wire.AttributeId")
FbAttributeUnit = importlib.import_module("Capture.Wire.AttributeUnit")
FbAttributeValue = importlib.import_module("Capture.Wire.AttributeValue")
FbAttributeValueType = importlib.import_module("Capture.Wire.AttributeValueType")
FbBiases = importlib.import_module("Capture.Wire.Biases")
FbBooleanValue = importlib.import_module("Capture.Wire.BooleanValue")
FbChangeMode = importlib.import_module("Capture.Wire.ChangeMode")
FbClockValue = importlib.import_module("Capture.Wire.ClockValue")
FbClockValueData = importlib.import_module("Capture.Wire.ClockValueData")
FbConfigurationState = importlib.import_module("Capture.Wire.ConfigurationState")
FbConnectionKind = importlib.import_module("Capture.Wire.ConnectionKind")
FbConnectionValue = importlib.import_module("Capture.Wire.ConnectionValue")
FbConstraintKnowledge = importlib.import_module("Capture.Wire.ConstraintKnowledge")
FbConstraintProvenance = importlib.import_module("Capture.Wire.ConstraintProvenance")
FbDefaultProvenance = importlib.import_module("Capture.Wire.DefaultProvenance")
FbDisplayMode = importlib.import_module("Capture.Wire.DisplayMode")
FbDisplayPreset = importlib.import_module("Capture.Wire.DisplayPreset")
FbDeviceCapabilities = importlib.import_module("Capture.Wire.DeviceCapabilities")
FbDeviceModel = importlib.import_module("Capture.Wire.DeviceModel")

FbSensorConfiguration = importlib.import_module(
    "Capture.Wire.DeviceSensorConfiguration"
)
FbEnvelope = importlib.import_module("Capture.Wire.Envelope")
FbFeatureCapability = importlib.import_module("Capture.Wire.FeatureCapability")
FbFeatureId = importlib.import_module("Capture.Wire.FeatureId")
FbFeatureSupport = importlib.import_module("Capture.Wire.FeatureSupport")
FbFloat64Value = importlib.import_module("Capture.Wire.Float64Value")
FbInt16Value = importlib.import_module("Capture.Wire.Int16Value")
FbInt64Value = importlib.import_module("Capture.Wire.Int64Value")
FbPayload = importlib.import_module("Capture.Wire.Payload")
FbRateLimiter = importlib.import_module("Capture.Wire.RateLimiterConfiguration")
FbRateLimiterValue = importlib.import_module("Capture.Wire.RateLimiterValue")
FbReadbackMode = importlib.import_module("Capture.Wire.ReadbackMode")
FbRecordingPhase = importlib.import_module("Capture.Wire.RecordingPhase")
FbRecordingState = importlib.import_module("Capture.Wire.RecordingState")
FbRingConfiguration = importlib.import_module("Capture.Wire.RingConfiguration")
FbSensorConfigurationPolicy = importlib.import_module(
    "Capture.Wire.SensorConfigurationPolicy"
)
FbStringValue = importlib.import_module("Capture.Wire.StringValue")
FbTransportOptions = importlib.import_module("Capture.Wire.TransportOptions")
FbUInt16Value = importlib.import_module("Capture.Wire.UInt16Value")
FbUInt32Value = importlib.import_module("Capture.Wire.UInt32Value")
FbUInt64Value = importlib.import_module("Capture.Wire.UInt64Value")
FbUInt64VectorValue = importlib.import_module("Capture.Wire.UInt64VectorValue")
FbValueOrigin = importlib.import_module("Capture.Wire.ValueOrigin")
FbVisualizationSamplingPolicy = importlib.import_module(
    "Capture.Wire.VisualizationSamplingPolicy"
)
FbVisualizationSettings = importlib.import_module("Capture.Wire.VisualizationSettings")

MAX_ENVELOPE_BYTES = 4 * 1024 * 1024
PROTOCOL_VERSION = 1
CONFIGURATION_SCHEMA_VERSION = 1
MODEL_EVK4 = FbDeviceModel.DeviceModel.PropheseeEvk4
MODEL_EVK3 = FbDeviceModel.DeviceModel.PropheseeEvk3Hd
DRIVER_NAME = "neuromorphic_drivers"
NATIVE_DRIVER_VERSION = "0.17.0"
PYTHON_DRIVER_VERSION = "0.18.2"
PATCHED_PYTHON_DRIVER_VERSION = "0.18.2+pcap.n51.15.3"
BIAS_FIELDS = (
    "pr",
    "fo",
    "hpf",
    "diff_on",
    "diff",
    "diff_off",
    "inv",
    "refr",
    "reqpuy",
    "reqpux",
    "sendreqpdy",
    "unknown_1",
    "unknown_2",
)


class Clock(IntEnum):
    INTERNAL = FbClockValue.ClockValue.Internal
    INTERNAL_WITH_OUTPUT_ENABLED = FbClockValue.ClockValue.InternalWithOutputEnabled
    EXTERNAL = FbClockValue.ClockValue.External


class ApplyStatus(IntEnum):
    NOT_REQUESTED = FbApplyStatus.ApplyStatus.NotRequested
    PENDING = FbApplyStatus.ApplyStatus.Pending
    REJECTED = FbApplyStatus.ApplyStatus.Rejected
    SUBMITTED = FbApplyStatus.ApplyStatus.Submitted
    DRIVER_CALL_RETURNED = FbApplyStatus.ApplyStatus.DriverCallReturned
    APPLIED_UNVERIFIED = FbApplyStatus.ApplyStatus.AppliedUnverified
    VERIFIED_READBACK = FbApplyStatus.ApplyStatus.VerifiedReadback
    FAILED = FbApplyStatus.ApplyStatus.Failed


class ReadbackMode(IntEnum):
    UNKNOWN = FbReadbackMode.ReadbackMode.Unknown
    DEVICE_READBACK = FbReadbackMode.ReadbackMode.DeviceReadback
    APPLICATION_SHADOW = FbReadbackMode.ReadbackMode.ApplicationShadow
    UNAVAILABLE = FbReadbackMode.ReadbackMode.Unavailable


class ValueOrigin(IntEnum):
    UNKNOWN = FbValueOrigin.ValueOrigin.Unknown
    DRIVER_DEFAULT = FbValueOrigin.ValueOrigin.DriverDefault
    APPLICATION_REQUEST = FbValueOrigin.ValueOrigin.ApplicationRequest
    DEVICE_READBACK = FbValueOrigin.ValueOrigin.DeviceReadback
    APPLICATION_SHADOW = FbValueOrigin.ValueOrigin.ApplicationShadow


class RecordingPhase(IntEnum):
    IDLE = FbRecordingPhase.RecordingPhase.Idle
    STARTING = FbRecordingPhase.RecordingPhase.Starting
    RECORDING = FbRecordingPhase.RecordingPhase.Recording
    FLUSHING = FbRecordingPhase.RecordingPhase.Flushing
    COMPLETED = FbRecordingPhase.RecordingPhase.Completed
    FAILED = FbRecordingPhase.RecordingPhase.Failed


class SensorConfigurationPolicy(IntEnum):
    FREEZE_DURING_RECORDING = (
        FbSensorConfigurationPolicy.SensorConfigurationPolicy.FreezeDuringRecording
    )
    EXPLICIT_OVERRIDE_REQUIRED = (
        FbSensorConfigurationPolicy.SensorConfigurationPolicy.ExplicitOverrideRequired
    )


class VisualizationSamplingPolicy(IntEnum):
    REPLACE_LATEST = (
        FbVisualizationSamplingPolicy.VisualizationSamplingPolicy.ReplaceLatest
    )
    FIXED_RATE = FbVisualizationSamplingPolicy.VisualizationSamplingPolicy.FixedRate


class DisplayMode(IntEnum):
    MANUAL = FbDisplayMode.DisplayMode.Manual
    AUTOMATIC = FbDisplayMode.DisplayMode.Automatic


class DisplayPreset(IntEnum):
    BALANCED = FbDisplayPreset.DisplayPreset.Balanced
    DETAIL = FbDisplayPreset.DisplayPreset.Detail
    CONTEXT = FbDisplayPreset.DisplayPreset.Context


class ConfigurationError(ValueError):
    pass


@dataclass(frozen=True)
class Biases:
    pr: int = 0
    fo: int = 0
    hpf: int = 0
    diff_on: int = 0
    diff: int = 0
    diff_off: int = 0
    inv: int = 0
    refr: int = 0
    reqpuy: int = 0
    reqpux: int = 0
    sendreqpdy: int = 0
    unknown_1: int = 0
    unknown_2: int = 0


@dataclass(frozen=True)
class RateLimiter:
    reference_period_us: int
    maximum_events_per_period: int


@dataclass(frozen=True)
class DeviceSensorConfiguration:
    biases: Biases = field(default_factory=Biases)
    x_mask: tuple[int, ...] = (0,) * 20
    y_mask: tuple[int, ...] = (0,) * 12
    pixel_mask: tuple[int, ...] = (0,) * 21
    mask_intersection_only: bool = False
    enable_external_trigger: bool = True
    clock: Clock = Clock.INTERNAL
    rate_limiter: RateLimiter | None = None
    enable_output: bool = True


@dataclass(frozen=True)
class RingConfiguration:
    buffer_length: int = 131072
    ring_length: int = 4096
    parallel_submissions: int = 32


@dataclass(frozen=True)
class TransportOptions:
    iterator_timeout_seconds: float | None = None
    raw: bool = False
    serial_selector: str | None = None
    address_selector: str | None = None
    ring: RingConfiguration = field(default_factory=RingConfiguration)
    iterator_maximum_raw_packets: int = 64


@dataclass(frozen=True)
class VisualizationSettings:
    target_fps: int = 30
    accumulation_ms: int = 50
    sampling_policy: VisualizationSamplingPolicy = (
        VisualizationSamplingPolicy.REPLACE_LATEST
    )
    display_mode: DisplayMode = DisplayMode.MANUAL
    display_preset: DisplayPreset = DisplayPreset.BALANCED


@dataclass(frozen=True)
class RecordingState:
    phase: RecordingPhase = RecordingPhase.IDLE
    output_path: str | None = None
    session_generation: int = 0
    sensor_configuration_policy: SensorConfigurationPolicy = (
        SensorConfigurationPolicy.FREEZE_DURING_RECORDING
    )


@dataclass(frozen=True)
class ConfigurationState:
    session_generation: int
    request_id: int
    requested: DeviceSensorConfiguration
    current: DeviceSensorConfiguration | None = None
    current_origin: ValueOrigin = ValueOrigin.UNKNOWN
    applied: DeviceSensorConfiguration | None = None
    applied_origin: ValueOrigin = ValueOrigin.UNKNOWN
    apply_status: ApplyStatus = ApplyStatus.PENDING
    readback_mode: ReadbackMode = ReadbackMode.UNAVAILABLE
    acknowledged_request_id: int = 0
    transport: TransportOptions = field(default_factory=TransportOptions)
    visualization: VisualizationSettings = field(default_factory=VisualizationSettings)
    recording: RecordingState = field(default_factory=RecordingState)
    error: str | None = None


def _integer(value: object, name: str, minimum: int, maximum: int) -> int:
    if (
        isinstance(value, bool)
        or not isinstance(value, int)
        or not minimum <= value <= maximum
    ):
        raise ConfigurationError(f"{name} must be an integer in [{minimum}, {maximum}]")
    return value


def validate_sensor_configuration(
    configuration: DeviceSensorConfiguration,
    bias_bounds: Mapping[str, tuple[int, int]] | None = None,
) -> None:
    if not isinstance(configuration, DeviceSensorConfiguration):
        raise ConfigurationError("configuration must be DeviceSensorConfiguration")
    if not isinstance(configuration.biases, Biases):
        raise ConfigurationError("biases must be Biases")
    for name in BIAS_FIELDS:
        value = _integer(
            getattr(configuration.biases, name), f"biases.{name}", -32768, 32767
        )
        if bias_bounds is not None and name in bias_bounds:
            bounds = bias_bounds[name]
            if len(bounds) != 2 or bounds[0] > bounds[1]:
                raise ConfigurationError(f"invalid reported bounds for biases.{name}")
            if value < bounds[0] or value > bounds[1]:
                raise ConfigurationError(
                    f"biases.{name} outside device-reported bounds"
                )
    for name, vector, expected in (
        ("x_mask", configuration.x_mask, 20),
        ("y_mask", configuration.y_mask, 12),
        ("pixel_mask", configuration.pixel_mask, 21),
    ):
        if not isinstance(vector, tuple) or len(vector) != expected:
            raise ConfigurationError(
                f"{name} must contain exactly {expected} uint64 words"
            )
        for index, word in enumerate(vector):
            _integer(word, f"{name}[{index}]", 0, (1 << 64) - 1)
    for name in ("mask_intersection_only", "enable_external_trigger", "enable_output"):
        if type(getattr(configuration, name)) is not bool:
            raise ConfigurationError(f"{name} must be bool")
    if type(configuration.clock) is not Clock:
        raise ConfigurationError("clock must be Clock")
    if configuration.rate_limiter is not None:
        limiter = configuration.rate_limiter
        if not isinstance(limiter, RateLimiter):
            raise ConfigurationError("rate_limiter must be RateLimiter or None")
        _integer(
            limiter.reference_period_us, "rate_limiter.reference_period_us", 1, 200
        )
        _integer(
            limiter.maximum_events_per_period,
            "rate_limiter.maximum_events_per_period",
            0,
            (1 << 32) - 1,
        )


def validate_transport_options(options: TransportOptions) -> None:
    if not isinstance(options, TransportOptions) or not isinstance(
        options.ring, RingConfiguration
    ):
        raise ConfigurationError(
            "transport must be TransportOptions with RingConfiguration"
        )
    for name in ("buffer_length", "ring_length", "parallel_submissions"):
        _integer(getattr(options.ring, name), f"ring.{name}", 1, (1 << 64) - 1)
    _integer(
        options.iterator_maximum_raw_packets,
        "iterator_maximum_raw_packets",
        0,
        (1 << 64) - 1,
    )
    if options.iterator_timeout_seconds is not None:
        if isinstance(options.iterator_timeout_seconds, bool) or not isinstance(
            options.iterator_timeout_seconds, (float, int)
        ):
            raise ConfigurationError(
                "iterator_timeout_seconds must be finite numeric or None"
            )
        if (
            not math.isfinite(options.iterator_timeout_seconds)
            or options.iterator_timeout_seconds < 0
        ):
            raise ConfigurationError(
                "iterator_timeout_seconds must be finite and nonnegative"
            )
    if type(options.raw) is not bool:
        raise ConfigurationError("raw must be bool")
    for name in ("serial_selector", "address_selector"):
        value = getattr(options, name)
        if value is not None and not isinstance(value, str):
            raise ConfigurationError(f"{name} must be string or None")


def validate_configuration_state(
    state: ConfigurationState,
    *,
    expected_generation: int | None = None,
    last_request_id: int | None = None,
    bias_bounds: Mapping[str, tuple[int, int]] | None = None,
) -> None:
    if not isinstance(state, ConfigurationState):
        raise ConfigurationError("state must be ConfigurationState")
    _integer(state.session_generation, "session_generation", 1, (1 << 64) - 1)
    _integer(state.request_id, "request_id", 1, (1 << 64) - 1)
    if (
        expected_generation is not None
        and state.session_generation != expected_generation
    ):
        raise ConfigurationError("session generation mismatch")
    if last_request_id is not None and state.request_id <= last_request_id:
        raise ConfigurationError("request id must increase within a session")
    if not isinstance(state.apply_status, ApplyStatus):
        raise ConfigurationError("unknown apply status")
    if not isinstance(state.readback_mode, ReadbackMode):
        raise ConfigurationError("unknown readback mode")
    if not isinstance(state.current_origin, ValueOrigin) or not isinstance(
        state.applied_origin, ValueOrigin
    ):
        raise ConfigurationError("unknown configuration value origin")
    validate_sensor_configuration(state.requested, bias_bounds)
    if state.current is None:
        if state.current_origin is not ValueOrigin.UNKNOWN:
            raise ConfigurationError(
                "absent current configuration must have UNKNOWN origin"
            )
    else:
        validate_sensor_configuration(state.current, bias_bounds)
        if state.current_origin not in (
            ValueOrigin.APPLICATION_SHADOW,
            ValueOrigin.DEVICE_READBACK,
        ):
            raise ConfigurationError(
                "current configuration must be explicitly shadow or device readback"
            )
    if state.applied is None:
        if state.applied_origin is not ValueOrigin.UNKNOWN:
            raise ConfigurationError(
                "absent applied configuration must have UNKNOWN origin"
            )
    else:
        validate_sensor_configuration(state.applied, bias_bounds)
        if state.applied_origin not in (
            ValueOrigin.APPLICATION_SHADOW,
            ValueOrigin.DEVICE_READBACK,
        ):
            raise ConfigurationError(
                "applied configuration must be explicitly shadow or device readback"
            )
    _integer(state.acknowledged_request_id, "acknowledged_request_id", 0, (1 << 64) - 1)
    if state.acknowledged_request_id not in (0, state.request_id):
        raise ConfigurationError("acknowledgement must refer to this request")
    if state.apply_status in (
        ApplyStatus.APPLIED_UNVERIFIED,
        ApplyStatus.VERIFIED_READBACK,
    ) and (state.acknowledged_request_id != state.request_id or state.applied is None):
        raise ConfigurationError(
            "applied status requires matching acknowledgement and applied snapshot"
        )
    if state.apply_status is ApplyStatus.VERIFIED_READBACK and (
        state.applied_origin is not ValueOrigin.DEVICE_READBACK
        or state.readback_mode is not ReadbackMode.DEVICE_READBACK
    ):
        raise ConfigurationError("verified status requires device readback provenance")
    if (
        state.readback_mode is ReadbackMode.DEVICE_READBACK
        and state.applied_origin is ValueOrigin.APPLICATION_SHADOW
    ):
        raise ConfigurationError(
            "device readback mode conflicts with application-shadow provenance"
        )
    if state.recording.session_generation not in (0, state.session_generation):
        raise ConfigurationError("recording session generation mismatch")
    if state.error is not None and not isinstance(state.error, str):
        raise ConfigurationError("error must be string or None")
    validate_transport_options(state.transport)
    _integer(state.visualization.target_fps, "visualization.target_fps", 1, 65535)
    _integer(
        state.visualization.accumulation_ms,
        "visualization.accumulation_ms",
        0,
        (1 << 32) - 1,
    )
    if not isinstance(state.visualization.sampling_policy, VisualizationSamplingPolicy):
        raise ConfigurationError("unknown visualization sampling policy")
    if not isinstance(state.visualization.display_mode, DisplayMode):
        raise ConfigurationError("unknown display mode")
    if not isinstance(state.visualization.display_preset, DisplayPreset):
        raise ConfigurationError("unknown display preset")


def _create_u64_vector(builder: flatbuffers.Builder, values: tuple[int, ...]) -> int:
    builder.StartVector(8, len(values), 8)
    for value in reversed(values):
        builder.PrependUint64(value)
    return builder.EndVector()


def _build_sensor(
    builder: flatbuffers.Builder, config: DeviceSensorConfiguration
) -> int:
    bias_values = {name: getattr(config.biases, name) for name in BIAS_FIELDS}
    FbBiases.BiasesStart(builder)
    for name, value in reversed(tuple(bias_values.items())):
        getattr(
            FbBiases, f"BiasesAdd{''.join(part.title() for part in name.split('_'))}"
        )(builder, value)
    biases = FbBiases.BiasesEnd(builder)
    x_mask = _create_u64_vector(builder, config.x_mask)
    y_mask = _create_u64_vector(builder, config.y_mask)
    pixel_mask = _create_u64_vector(builder, config.pixel_mask)
    limiter = 0
    if config.rate_limiter is not None:
        FbRateLimiter.RateLimiterConfigurationStart(builder)
        FbRateLimiter.RateLimiterConfigurationAddReferencePeriodUs(
            builder, config.rate_limiter.reference_period_us
        )
        FbRateLimiter.RateLimiterConfigurationAddMaximumEventsPerPeriod(
            builder, config.rate_limiter.maximum_events_per_period
        )
        limiter = FbRateLimiter.RateLimiterConfigurationEnd(builder)
    FbSensorConfiguration.DeviceSensorConfigurationStart(builder)
    FbSensorConfiguration.DeviceSensorConfigurationAddBiases(builder, biases)
    FbSensorConfiguration.DeviceSensorConfigurationAddXMask(builder, x_mask)
    FbSensorConfiguration.DeviceSensorConfigurationAddYMask(builder, y_mask)
    FbSensorConfiguration.DeviceSensorConfigurationAddPixelMask(builder, pixel_mask)
    FbSensorConfiguration.DeviceSensorConfigurationAddMaskIntersectionOnly(
        builder, config.mask_intersection_only
    )
    FbSensorConfiguration.DeviceSensorConfigurationAddEnableExternalTrigger(
        builder, config.enable_external_trigger
    )
    FbSensorConfiguration.DeviceSensorConfigurationAddClock(builder, int(config.clock))
    if limiter:
        FbSensorConfiguration.DeviceSensorConfigurationAddRateLimiter(builder, limiter)
    FbSensorConfiguration.DeviceSensorConfigurationAddEnableOutput(
        builder, config.enable_output
    )
    return FbSensorConfiguration.DeviceSensorConfigurationEnd(builder)


def _build_transport(builder: flatbuffers.Builder, options: TransportOptions) -> int:
    serial = (
        builder.CreateString(options.serial_selector)
        if options.serial_selector is not None
        else 0
    )
    address = (
        builder.CreateString(options.address_selector)
        if options.address_selector is not None
        else 0
    )
    ring = options.ring
    FbRingConfiguration.RingConfigurationStart(builder)
    FbRingConfiguration.RingConfigurationAddBufferLength(builder, ring.buffer_length)
    FbRingConfiguration.RingConfigurationAddRingLength(builder, ring.ring_length)
    FbRingConfiguration.RingConfigurationAddParallelSubmissions(
        builder, ring.parallel_submissions
    )
    ring_offset = FbRingConfiguration.RingConfigurationEnd(builder)
    FbTransportOptions.TransportOptionsStart(builder)
    FbTransportOptions.TransportOptionsAddIteratorTimeoutSecondsPresent(
        builder, options.iterator_timeout_seconds is not None
    )
    FbTransportOptions.TransportOptionsAddIteratorTimeoutSeconds(
        builder, options.iterator_timeout_seconds or 0.0
    )
    FbTransportOptions.TransportOptionsAddRaw(builder, options.raw)
    if serial:
        FbTransportOptions.TransportOptionsAddSerialSelector(builder, serial)
    if address:
        FbTransportOptions.TransportOptionsAddAddressSelector(builder, address)
    FbTransportOptions.TransportOptionsAddRing(builder, ring_offset)
    FbTransportOptions.TransportOptionsAddIteratorMaximumRawPackets(
        builder, options.iterator_maximum_raw_packets
    )
    return FbTransportOptions.TransportOptionsEnd(builder)


def _build_state(
    builder: flatbuffers.Builder,
    state: ConfigurationState,
    schema_version: int = CONFIGURATION_SCHEMA_VERSION,
) -> int:
    requested = _build_sensor(builder, state.requested)
    current = _build_sensor(builder, state.current) if state.current is not None else 0
    applied = _build_sensor(builder, state.applied) if state.applied is not None else 0
    transport = _build_transport(builder, state.transport)
    output_path = (
        builder.CreateString(state.recording.output_path)
        if state.recording.output_path is not None
        else 0
    )
    recording = state.recording
    FbRecordingState.RecordingStateStart(builder)
    FbRecordingState.RecordingStateAddPhase(builder, int(recording.phase))
    if output_path:
        FbRecordingState.RecordingStateAddOutputPath(builder, output_path)
    FbRecordingState.RecordingStateAddSessionGeneration(
        builder, recording.session_generation or state.session_generation
    )
    FbRecordingState.RecordingStateAddSensorConfigurationPolicy(
        builder, int(recording.sensor_configuration_policy)
    )
    recording_offset = FbRecordingState.RecordingStateEnd(builder)
    visualization = state.visualization
    FbVisualizationSettings.VisualizationSettingsStart(builder)
    FbVisualizationSettings.VisualizationSettingsAddTargetFps(
        builder, visualization.target_fps
    )
    FbVisualizationSettings.VisualizationSettingsAddAccumulationMs(
        builder, visualization.accumulation_ms
    )
    FbVisualizationSettings.VisualizationSettingsAddSamplingPolicy(
        builder, int(visualization.sampling_policy)
    )
    FbVisualizationSettings.VisualizationSettingsAddDisplayMode(
        builder, int(visualization.display_mode)
    )
    FbVisualizationSettings.VisualizationSettingsAddDisplayPreset(
        builder, int(visualization.display_preset)
    )

    visualization_offset = FbVisualizationSettings.VisualizationSettingsEnd(builder)
    error = builder.CreateString(state.error) if state.error is not None else 0
    FbConfigurationState.ConfigurationStateStart(builder)
    FbConfigurationState.ConfigurationStateAddModel(builder, MODEL_EVK4)
    FbConfigurationState.ConfigurationStateAddConfigurationSchemaVersion(
        builder, schema_version
    )
    FbConfigurationState.ConfigurationStateAddSessionGeneration(
        builder, state.session_generation
    )
    FbConfigurationState.ConfigurationStateAddRequestId(builder, state.request_id)
    FbConfigurationState.ConfigurationStateAddRequested(builder, requested)
    if current:
        FbConfigurationState.ConfigurationStateAddCurrent(builder, current)
    FbConfigurationState.ConfigurationStateAddCurrentOrigin(
        builder, int(state.current_origin)
    )
    if applied:
        FbConfigurationState.ConfigurationStateAddApplied(builder, applied)
    FbConfigurationState.ConfigurationStateAddAppliedOrigin(
        builder, int(state.applied_origin)
    )
    FbConfigurationState.ConfigurationStateAddApplyStatus(
        builder, int(state.apply_status)
    )
    FbConfigurationState.ConfigurationStateAddReadbackMode(
        builder, int(state.readback_mode)
    )
    FbConfigurationState.ConfigurationStateAddAcknowledgedRequestId(
        builder, state.acknowledged_request_id
    )
    FbConfigurationState.ConfigurationStateAddTransport(builder, transport)
    FbConfigurationState.ConfigurationStateAddVisualization(
        builder, visualization_offset
    )
    FbConfigurationState.ConfigurationStateAddRecording(builder, recording_offset)
    if error:
        FbConfigurationState.ConfigurationStateAddError(builder, error)
    return FbConfigurationState.ConfigurationStateEnd(builder)


def _encode_configuration_for_test(
    state: ConfigurationState,
    *,
    schema_version: int = CONFIGURATION_SCHEMA_VERSION,
    protocol_version: int = PROTOCOL_VERSION,
) -> bytes:
    validate_configuration_state(state)
    builder = flatbuffers.Builder(1024)
    payload = _build_state(builder, state, schema_version)
    FbEnvelope.EnvelopeStart(builder)
    FbEnvelope.EnvelopeAddVersion(builder, protocol_version)
    FbEnvelope.EnvelopeAddPayloadType(builder, FbPayload.Payload.ConfigurationState)
    FbEnvelope.EnvelopeAddPayload(builder, payload)
    root = FbEnvelope.EnvelopeEnd(builder)
    builder.FinishSizePrefixed(root, file_identifier=b"PCAP")
    packet = bytes(builder.Output())
    if len(packet) > MAX_ENVELOPE_BYTES:
        raise ConfigurationError("configuration envelope exceeds 4 MiB")
    return packet


def encode_configuration_state(
    state: ConfigurationState,
    *,
    bias_bounds: Mapping[str, tuple[int, int]] | None = None,
) -> bytes:
    validate_configuration_state(state, bias_bounds=bias_bounds)
    return _encode_configuration_for_test(state)


def _decode_string(value: bytes | None) -> str | None:
    return value.decode("utf-8", "strict") if value is not None else None


def _decode_sensor(table: object) -> DeviceSensorConfiguration:
    biases_table = table.Biases()
    if biases_table is None:
        raise ConfigurationError("missing biases table")
    biases = Biases(
        **{
            name: getattr(
                biases_table, "".join(part.title() for part in name.split("_"))
            )()
            for name in BIAS_FIELDS
        }
    )
    if table.XMaskIsNone() or table.YMaskIsNone() or table.PixelMaskIsNone():
        raise ConfigurationError("missing required mask vector")
    x_mask = tuple(table.XMask(i) for i in range(table.XMaskLength()))
    y_mask = tuple(table.YMask(i) for i in range(table.YMaskLength()))
    pixel_mask = tuple(table.PixelMask(i) for i in range(table.PixelMaskLength()))
    limiter_table = table.RateLimiter()
    limiter = (
        RateLimiter(
            limiter_table.ReferencePeriodUs(), limiter_table.MaximumEventsPerPeriod()
        )
        if limiter_table
        else None
    )
    return DeviceSensorConfiguration(
        biases=biases,
        x_mask=x_mask,
        y_mask=y_mask,
        pixel_mask=pixel_mask,
        mask_intersection_only=table.MaskIntersectionOnly(),
        enable_external_trigger=table.EnableExternalTrigger(),
        clock=Clock(table.Clock()),
        rate_limiter=limiter,
        enable_output=table.EnableOutput(),
    )


def decode_configuration_state(
    packet: bytes,
    *,
    expected_generation: int | None = None,
    last_request_id: int | None = None,
    bias_bounds: Mapping[str, tuple[int, int]] | None = None,
) -> ConfigurationState:
    if len(packet) < 12 or len(packet) > MAX_ENVELOPE_BYTES:
        raise ConfigurationError("packet length outside 4 MiB envelope bounds")
    declared = struct.unpack_from("<I", packet)[0]
    if declared != len(packet) - 4:
        raise ConfigurationError("size-prefixed packet length mismatch")
    if not FbEnvelope.Envelope.EnvelopeBufferHasIdentifier(
        packet, 0, size_prefixed=True
    ):
        raise ConfigurationError("invalid PCAP file identifier")
    try:
        envelope = FbEnvelope.Envelope.GetRootAs(packet, 4)
        if envelope.Version() != PROTOCOL_VERSION:
            raise ConfigurationError(
                f"unsupported protocol version {envelope.Version()}"
            )
        if envelope.PayloadType() != FbPayload.Payload.ConfigurationState:
            raise ConfigurationError("unexpected payload type")
        payload = envelope.Payload()
        if payload is None:
            raise ConfigurationError("missing configuration payload")
        table = FbConfigurationState.ConfigurationState()
        table.Init(payload.Bytes, payload.Pos)
        if table.Model() != MODEL_EVK4:
            raise ConfigurationError("unsupported device model")
        if table.ConfigurationSchemaVersion() != CONFIGURATION_SCHEMA_VERSION:
            raise ConfigurationError(
                f"unsupported configuration schema version {table.ConfigurationSchemaVersion()}"
            )
        requested_table = table.Requested()
        if requested_table is None:
            raise ConfigurationError("missing requested sensor configuration")
        current_table = table.Current()
        applied_table = table.Applied()
        transport_table = table.Transport()
        visualization_table = table.Visualization()
        recording_table = table.Recording()
        if (
            transport_table is None
            or visualization_table is None
            or recording_table is None
        ):
            raise ConfigurationError("missing configuration group")
        ring_table = transport_table.Ring()
        if ring_table is None:
            raise ConfigurationError("missing ring configuration")
        timeout = (
            transport_table.IteratorTimeoutSeconds()
            if transport_table.IteratorTimeoutSecondsPresent()
            else None
        )
        transport = TransportOptions(
            iterator_timeout_seconds=timeout,
            raw=transport_table.Raw(),
            serial_selector=_decode_string(transport_table.SerialSelector()),
            address_selector=_decode_string(transport_table.AddressSelector()),
            ring=RingConfiguration(
                ring_table.BufferLength(),
                ring_table.RingLength(),
                ring_table.ParallelSubmissions(),
            ),
            iterator_maximum_raw_packets=transport_table.IteratorMaximumRawPackets(),
        )
        recording = RecordingState(
            phase=RecordingPhase(recording_table.Phase()),
            output_path=_decode_string(recording_table.OutputPath()),
            session_generation=recording_table.SessionGeneration(),
            sensor_configuration_policy=SensorConfigurationPolicy(
                recording_table.SensorConfigurationPolicy()
            ),
        )
        visualization = VisualizationSettings(
            target_fps=visualization_table.TargetFps(),
            accumulation_ms=visualization_table.AccumulationMs(),
            sampling_policy=VisualizationSamplingPolicy(
                visualization_table.SamplingPolicy()
            ),
            display_mode=DisplayMode(visualization_table.DisplayMode()),
            display_preset=DisplayPreset(visualization_table.DisplayPreset()),
        )
        error = _decode_string(table.Error())
        state = ConfigurationState(
            session_generation=table.SessionGeneration(),
            request_id=table.RequestId(),
            requested=_decode_sensor(requested_table),
            current=_decode_sensor(current_table) if current_table else None,
            current_origin=ValueOrigin(table.CurrentOrigin()),
            applied=_decode_sensor(applied_table) if applied_table else None,
            applied_origin=ValueOrigin(table.AppliedOrigin()),
            apply_status=ApplyStatus(table.ApplyStatus()),
            readback_mode=ReadbackMode(table.ReadbackMode()),
            acknowledged_request_id=table.AcknowledgedRequestId(),
            transport=transport,
            visualization=visualization,
            recording=recording,
            error=error,
        )
    except ConfigurationError:
        raise
    except (IndexError, OverflowError, struct.error, TypeError, ValueError) as error:
        raise ConfigurationError(
            "malformed or invalid configuration FlatBuffer"
        ) from error
    validate_configuration_state(
        state,
        expected_generation=expected_generation,
        last_request_id=last_request_id,
        bias_bounds=bias_bounds,
    )
    return state


@dataclass(frozen=True)
class CapabilityBounds:
    knowledge: int = FbConstraintKnowledge.ConstraintKnowledge.Unknown
    provenance: int = FbConstraintProvenance.ConstraintProvenance.Unknown
    minimum: object | None = None
    maximum: object | None = None
    tuple_length: int = 0
    minimum_provenance: int = FbConstraintProvenance.ConstraintProvenance.Unknown
    maximum_provenance: int = FbConstraintProvenance.ConstraintProvenance.Unknown


@dataclass(frozen=True)
class AttributeCapability:
    id: int
    field_path: str
    value_type: int
    unit: int
    readable: bool
    writable: bool
    default_provenance: int
    default_value: object | None
    default_is_absent: bool
    bounds: CapabilityBounds
    change_mode: int
    readback_mode: int
    dependency: str | None = None


@dataclass(frozen=True)
class Evk4DeviceCapabilities:
    configuration_schema_version: int
    driver_name: str
    driver_version: str
    width: int
    height: int
    readback_mode: int
    attributes: tuple[AttributeCapability, ...]
    features: tuple[tuple[int, int], ...]
    model: int = MODEL_EVK4


def _unknown_bounds() -> CapabilityBounds:
    return CapabilityBounds()


def _build_python_018_evk4_device_capabilities(
    driver_version: str,
    reported_bias_bounds: Mapping[str, tuple[int, int]] | None = None,
) -> Evk4DeviceCapabilities:
    if driver_version not in (PYTHON_DRIVER_VERSION, PATCHED_PYTHON_DRIVER_VERSION):
        raise ConfigurationError("unsupported Python EVK4 capability profile")
    if (
        not isinstance(driver_version, str)
        or not driver_version
        or len(driver_version.encode()) > 128
    ):
        raise ConfigurationError(
            "driver_version must be nonempty and at most 128 bytes"
        )
    attrs: list[AttributeCapability] = []

    def add(
        attribute_id: int,
        path: str,
        value_type: int,
        unit: int = FbAttributeUnit.AttributeUnit.Unspecified,
        *,
        readable: bool = False,
        writable: bool = True,
        default_provenance: int = FbDefaultProvenance.DefaultProvenance.NoDefault,
        default: object | None = None,
        absent: bool = True,
        bounds: CapabilityBounds | None = None,
        change: int = FbChangeMode.ChangeMode.Unknown,
        readback: int = FbReadbackMode.ReadbackMode.Unavailable,
        dependency: str | None = None,
    ) -> None:
        attrs.append(
            AttributeCapability(
                attribute_id,
                path,
                value_type,
                unit,
                readable,
                writable,
                default_provenance,
                default,
                absent,
                bounds or _unknown_bounds(),
                change,
                readback,
                dependency,
            )
        )

    vtype = FbAttributeValueType.AttributeValueType
    unit = FbAttributeUnit.AttributeUnit
    driver = FbDefaultProvenance.DefaultProvenance.DriverFactory
    host = FbDefaultProvenance.DefaultProvenance.HostTransport
    live = FbChangeMode.ChangeMode.LiveUpdate
    shadow = FbReadbackMode.ReadbackMode.ApplicationShadow
    sensor_dependency = "driver accepts full-configuration updates; per-field timing and atomicity are unverified"
    bias_names = (
        "pr",
        "fo",
        "hpf",
        "diff_on",
        "diff",
        "diff_off",
        "inv",
        "refr",
        "reqpuy",
        "reqpux",
        "sendreqpdy",
        "unknown_1",
        "unknown_2",
    )
    bias_ids = (
        FbAttributeId.AttributeId.BiasPr,
        FbAttributeId.AttributeId.BiasFo,
        FbAttributeId.AttributeId.BiasHpf,
        FbAttributeId.AttributeId.BiasDiffOn,
        FbAttributeId.AttributeId.BiasDiff,
        FbAttributeId.AttributeId.BiasDiffOff,
        FbAttributeId.AttributeId.BiasInv,
        FbAttributeId.AttributeId.BiasRefr,
        FbAttributeId.AttributeId.BiasReqpuy,
        FbAttributeId.AttributeId.BiasReqpux,
        FbAttributeId.AttributeId.BiasSendreqpdy,
        FbAttributeId.AttributeId.BiasUnknown1,
        FbAttributeId.AttributeId.BiasUnknown2,
    )
    for attribute_id, name in zip(bias_ids, bias_names, strict=True):
        bounds = _unknown_bounds()
        if reported_bias_bounds is not None and name in reported_bias_bounds:
            pair = reported_bias_bounds[name]
            if (
                not isinstance(pair, tuple)
                or len(pair) != 2
                or type(pair[0]) is not int
                or type(pair[1]) is not int
                or pair[0] > pair[1]
                or pair[0] < -32768
                or pair[1] > 32767
            ):
                raise ConfigurationError(
                    f"invalid device-reported bounds for biases.{name}"
                )
            bounds = CapabilityBounds(
                FbConstraintKnowledge.ConstraintKnowledge.Known,
                FbConstraintProvenance.ConstraintProvenance.DeviceReadback,
                pair[0],
                pair[1],
                0,
                FbConstraintProvenance.ConstraintProvenance.DeviceReadback,
                FbConstraintProvenance.ConstraintProvenance.DeviceReadback,
            )
        add(
            attribute_id,
            f"biases.{name}",
            vtype.Int16,
            default_provenance=driver,
            default=0,
            absent=False,
            bounds=bounds,
            change=live,
            readback=shadow,
            dependency="int16 is the serialization type, not an operational range; apply only with device-reported bounds and freeze during recording",
        )
    for attribute_id, name, length in (
        (14, "x_mask", 20),
        (15, "y_mask", 12),
        (16, "pixel_mask", 21),
    ):
        add(
            attribute_id,
            name,
            vtype.UInt64Vector,
            unit.BitWords,
            default_provenance=driver,
            default=(0,) * length,
            absent=False,
            bounds=CapabilityBounds(
                FbConstraintKnowledge.ConstraintKnowledge.Known,
                FbConstraintProvenance.ConstraintProvenance.WireType,
                tuple_length=length,
            ),
            change=live,
            readback=shadow,
            dependency="mask encoding is opaque except for the documented tuple cardinality and sensor geometry",
        )
    for attribute_id, name, default in (
        (17, "mask_intersection_only", False),
        (18, "enable_external_trigger", True),
        (21, "enable_output", True),
    ):
        add(
            attribute_id,
            name,
            vtype.Boolean,
            default_provenance=driver,
            default=default,
            absent=False,
            change=live,
            readback=shadow,
            dependency=sensor_dependency,
        )
    add(
        19,
        "clock",
        vtype.Clock,
        default_provenance=driver,
        default=Clock.INTERNAL,
        absent=False,
        change=live,
        readback=shadow,
        dependency="valid values are Internal, InternalWithOutputEnabled, External",
    )
    add(
        20,
        "rate_limiter",
        vtype.RateLimiter,
        default_provenance=driver,
        default=None,
        absent=True,
        change=live,
        readback=shadow,
        dependency="None is the driver default; when present reference_period_us is 1..=200 and maximum_events_per_period is uint32 with no documented hardware maximum",
    )
    for attribute_id, path, default, field_unit in (
        (22, "ring.buffer_length", 131072, unit.Bytes),
        (23, "ring.ring_length", 4096, unit.Buffers),
        (24, "ring.parallel_submissions", 32, unit.Transfers),
        (29, "iterator_maximum_raw_packets", 64, unit.Packets),
    ):
        add(
            attribute_id,
            path,
            vtype.UInt64,
            field_unit,
            default_provenance=host,
            default=default,
            absent=False,
            change=FbChangeMode.ChangeMode.ReopenRequired,
            readback=shadow,
            dependency="open-time host transport option; changing requires close and reopen",
        )
    add(
        25,
        "iterator_timeout_seconds",
        vtype.Float64,
        unit.Seconds,
        default_provenance=host,
        change=FbChangeMode.ChangeMode.ReopenRequired,
        readback=shadow,
        dependency="None selects driver behavior; open-time option requires reopen",
    )
    add(
        26,
        "raw",
        vtype.Boolean,
        default_provenance=host,
        default=False,
        absent=False,
        change=FbChangeMode.ChangeMode.ReopenRequired,
        readback=shadow,
        dependency="open-time packet mode; changing requires reopen",
    )
    for attribute_id, path in ((27, "serial_selector"), (28, "address_selector")):
        add(
            attribute_id,
            path,
            vtype.String,
            default_provenance=host,
            change=FbChangeMode.ChangeMode.ReopenRequired,
            readback=shadow,
            dependency="open-time selector; changing requires reopen; address selection is not an EVK4 Ethernet control",
        )
    readonly = FbReadbackMode.ReadbackMode.DeviceReadback
    telemetry = (
        (30, "serial", vtype.String, unit.Unspecified),
        (31, "width", vtype.UInt16, unit.Pixels),
        (32, "height", vtype.UInt16, unit.Pixels),
        (33, "name", vtype.String, unit.Unspecified),
        (34, "connection", vtype.Connection, unit.Unspecified),
        (35, "temperature_celsius", vtype.Float64, unit.Celsius),
        (36, "illuminance", vtype.Int64, unit.Unspecified),
        (37, "backlog", vtype.UInt64, unit.Packets),
        (38, "overflow", vtype.Boolean, unit.Unspecified),
        (39, "system_time", vtype.Float64, unit.Seconds),
        (40, "raw_packets", vtype.UInt64, unit.Packets),
        (41, "dropped_packets", vtype.UInt64, unit.Packets),
        (42, "current_sensor_time", vtype.UInt64, unit.Microseconds),
    )
    for attribute_id, path, value_type, field_unit in telemetry:
        bounds = (
            CapabilityBounds(
                FbConstraintKnowledge.ConstraintKnowledge.Known,
                FbConstraintProvenance.ConstraintProvenance.Geometry,
            )
            if attribute_id in (31, 32)
            else _unknown_bounds()
        )
        add(
            attribute_id,
            path,
            value_type,
            field_unit,
            readable=True,
            writable=False,
            bounds=bounds,
            change=FbChangeMode.ChangeMode.ReadOnly,
            readback=readonly,
        )
    add(
        43,
        "clear_backlog.until",
        vtype.UInt64,
        writable=True,
        change=live,
        readback=FbReadbackMode.ReadbackMode.Unavailable,
        dependency="mutates the software ring backlog only; not sensor configuration",
    )
    attrs.sort(key=lambda attribute: attribute.id)
    descriptor = Evk4DeviceCapabilities(
        CONFIGURATION_SCHEMA_VERSION,
        "neuromorphic_drivers",
        driver_version,
        1280,
        720,
        FbReadbackMode.ReadbackMode.Unavailable,
        tuple(attrs),
        (
            (
                FbFeatureId.FeatureId.NoiseFilter,
                FbFeatureSupport.FeatureSupport.NotImplemented,
            ),
            (
                FbFeatureId.FeatureId.AntiFlicker,
                FbFeatureSupport.FeatureSupport.NotImplemented,
            ),
            (
                FbFeatureId.FeatureId.AutoExposure,
                FbFeatureSupport.FeatureSupport.NotDeviceFeature,
            ),
        ),
    )
    _validate_device_capabilities(descriptor, canonical=False)
    return descriptor


def _native_evk4_device_capabilities(
    reported_bias_bounds: Mapping[str, tuple[int, int]] | None,
) -> Evk4DeviceCapabilities:
    if reported_bias_bounds is not None and any(
        name in reported_bias_bounds for name in ("diff_on", "diff_off")
    ):
        raise ConfigurationError(
            "native threshold representation bounds cannot imply sensor-safe limits"
        )
    descriptor = _build_python_018_evk4_device_capabilities(
        PYTHON_DRIVER_VERSION, reported_bias_bounds
    )
    attributes = {attribute.id: attribute for attribute in descriptor.attributes}
    defaults = FbDefaultProvenance.DefaultProvenance
    changes = FbChangeMode.ChangeMode
    readbacks = FbReadbackMode.ReadbackMode

    def update(identifier: int, **changes: object) -> None:
        attributes[identifier] = replace(attributes[identifier], **changes)

    bias_defaults = (124, 83, 0, 102, 77, 73, 91, 20, 140, 124, 148, 116, 81)
    bias_dependencies = (
        "Raw BiasPr register exists in the driver, but IMX636 applicability is unqualified; no control is exposed",
        "Raw 8-bit bandwidth bias register; no calibrated unit or bound is available",
        "Raw 8-bit high-pass bias register; no calibrated unit or bound is available",
        "Unsigned 8-bit raw register representation only (0..=255); not a sensor-qualified safe range or calibrated contrast percentage",
        "Raw 8-bit register; SDK recommends not changing this value",
        "Unsigned 8-bit raw register representation only (0..=255); not a sensor-qualified safe range or calibrated contrast percentage",
        "Raw 8-bit register exposed by the pinned driver; user-facing sensor semantics are undocumented",
        "Raw 8-bit refractory bias register; not a time value",
        "Raw 8-bit register exposed by the pinned driver; user-facing sensor semantics are undocumented",
        "Raw 8-bit register exposed by the pinned driver; user-facing sensor semantics are undocumented",
        "Raw 8-bit register exposed by the pinned driver; user-facing sensor semantics are undocumented",
        "Raw 8-bit register exposed by the pinned driver; user-facing sensor semantics are undocumented",
        "Raw 8-bit register exposed by the pinned driver; user-facing sensor semantics are undocumented",
    )
    for identifier, (default, dependency) in enumerate(
        zip(bias_defaults, bias_dependencies, strict=True), start=1
    ):
        writable = identifier != 1
        update(
            identifier,
            writable=writable,
            default_provenance=defaults.DriverCompiledConfiguration,
            default_value=default,
            default_is_absent=False,
            bounds=(
                CapabilityBounds(
                    knowledge=FbConstraintKnowledge.ConstraintKnowledge.Known,
                    provenance=FbConstraintProvenance.ConstraintProvenance.WireType,
                    minimum=0,
                    maximum=255,
                    tuple_length=0,
                    minimum_provenance=FbConstraintProvenance.ConstraintProvenance.WireType,
                    maximum_provenance=FbConstraintProvenance.ConstraintProvenance.WireType,
                )
                if identifier in (4, 6)
                else attributes[identifier].bounds
            ),
            change_mode=changes.LiveUpdate if writable else changes.Unknown,
            readback_mode=readbacks.ApplicationShadow
            if writable
            else readbacks.Unavailable,
            dependency=dependency,
        )
    for identifier in (14, 15, 16):
        update(
            identifier,
            default_provenance=defaults.DriverCompiledConfiguration,
            dependency=(
                "64 packed 21-bit, one-based sensor indices; zero disables a slot"
                if identifier == 16
                else "fixed-width row or column mask; sensor-specific bit geometry is validated"
            ),
        )
    for identifier, dependency in (
        (17, "Live-updatable line-mask intersection mode; not a rectangle ROI"),
        (18, "EVK4 external-trigger input is applied only during device open"),
        (21, "EVK4 event output enable is live-updatable; it is not Trigger Out"),
    ):
        update(
            identifier,
            default_provenance=defaults.DriverCompiledConfiguration,
            change_mode=(
                changes.ReopenRequired if identifier == 18 else changes.LiveUpdate
            ),
            dependency=dependency,
        )
    update(
        19,
        default_provenance=defaults.DriverCompiledConfiguration,
        change_mode=changes.ReopenRequired,
        dependency="EVK4 timing mode is applied only during device open; InternalWithOutputEnabled enables 1 MHz sync output, not Trigger Out",
    )
    update(
        20,
        default_provenance=defaults.DriverCompiledConfiguration,
        change_mode=changes.ReopenRequired,
        dependency="EVK4 ERC is applied only during device open; app period is 1..=200 microseconds and count must fit its 22-bit register",
    )
    for identifier, default in ((22, 32768), (23, 128), (24, 16)):
        update(
            identifier,
            writable=False,
            default_provenance=defaults.HostTransport,
            default_value=default,
            default_is_absent=False,
            change_mode=changes.ReopenRequired,
            dependency="fixed in this native worker; changing transport requires a new open-time API",
        )
    update(
        25,
        writable=False,
        default_provenance=defaults.HostTransport,
        default_value=0.1,
        default_is_absent=False,
        change_mode=changes.ReopenRequired,
        dependency="fixed 100 ms native EVT3 read timeout; no live setter",
    )
    update(
        26,
        writable=False,
        default_provenance=defaults.HostTransport,
        default_value=False,
        default_is_absent=False,
        change_mode=changes.ReadOnly,
        dependency="native worker decodes EVT3; no raw-packet mode setter",
    )
    for identifier in (27, 28):
        update(
            identifier,
            writable=False,
            default_provenance=defaults.NoDefault,
            default_value=None,
            default_is_absent=True,
            dependency=(
                "native worker opens the first supported device; serial selection is not exposed in its launch API"
                if identifier == 27
                else "address selector is not mapped by the native adapter"
            ),
        )
    update(
        29,
        writable=False,
        default_provenance=defaults.NoDefault,
        default_value=None,
        default_is_absent=True,
        change_mode=changes.Unknown,
        dependency="raw-packet mode is unavailable in the decoded EVT3 adapter",
    )
    native_readable = {30, 31, 32, 33, 37, 42}
    device_readback = {30, 37, 42}
    application_shadow = {31, 32, 33}
    for identifier in range(30, 43):
        readable = identifier in native_readable
        update(
            identifier,
            readable=readable,
            writable=False,
            default_provenance=defaults.NoDefault,
            default_value=None,
            default_is_absent=True,
            change_mode=changes.ReadOnly,
            readback_mode=(
                readbacks.DeviceReadback
                if identifier in device_readback
                else readbacks.ApplicationShadow
                if identifier in application_shadow
                else readbacks.Unavailable
            ),
            dependency=None if readable else "not surfaced by the pinned native worker",
        )
    update(
        43,
        writable=False,
        default_provenance=defaults.NoDefault,
        default_value=None,
        default_is_absent=True,
        change_mode=changes.Unknown,
        readback_mode=readbacks.Unavailable,
        dependency="native camera does not expose a software backlog clear operation",
    )
    return replace(
        descriptor,
        driver_version=NATIVE_DRIVER_VERSION,
        attributes=tuple(attributes[identifier] for identifier in range(1, 44)),
    )


def _native_evk3_hd_device_capabilities() -> Evk4DeviceCapabilities:
    descriptor = _native_evk4_device_capabilities(None)
    attributes = {attribute.id: attribute for attribute in descriptor.attributes}
    defaults = FbDefaultProvenance.DefaultProvenance
    changes = FbChangeMode.ChangeMode
    readbacks = FbReadbackMode.ReadbackMode

    def update(identifier: int, **changes: object) -> None:
        attributes[identifier] = replace(attributes[identifier], **changes)

    bias_defaults = (
        0x69,
        None,
        0x00,
        0x73,
        0x50,
        0x34,
        None,
        0x44,
        0x94,
        None,
        None,
        None,
        None,
    )
    for identifier, default in enumerate(bias_defaults, start=1):
        if identifier == 2:
            dependency = "EVK3 uses separate fo_p and fo_n registers; no canonical shared BiasFo mapping exists"
        elif identifier == 1:
            dependency = "EVK3 driver profile contains a raw PR register, but user-facing applicability is unqualified"
        elif identifier in (4, 6):
            dependency = (
                "Raw ON/OFF threshold registers; not calibrated contrast percentages"
            )
        elif identifier == 5:
            dependency = "Raw register; SDK recommends not changing this value"
        elif identifier in (7, 9):
            dependency = "EVK3 profile exists but the native adapter has no model-specific configuration route"
        elif default is not None:
            dependency = "EVK3 driver compiled profile; this worker does not expose an EVK3 configuration route"
        else:
            dependency = "Field has no corresponding EVK3 configuration value"
        update(
            identifier,
            writable=False,
            default_provenance=(
                defaults.DriverCompiledConfiguration
                if default is not None
                else defaults.NoDefault
            ),
            default_value=default,
            default_is_absent=default is None,
            bounds=_unknown_bounds(),
            change_mode=changes.Unknown,
            readback_mode=readbacks.Unavailable,
            dependency=dependency,
        )
    common_dependency = "neuromorphic-drivers exposes this EVK3 field, but the native worker has no EVK3 configuration-state schema or apply route"
    for identifier in (14, 15, 17, 20):
        update(
            identifier,
            writable=False,
            readback_mode=readbacks.Unavailable,
            dependency=common_dependency,
        )
    for identifier in (16, 18, 19, 21):
        update(
            identifier,
            writable=False,
            default_provenance=defaults.NoDefault,
            default_value=None,
            default_is_absent=True,
            change_mode=changes.Unknown,
            readback_mode=readbacks.Unavailable,
            dependency="not present in the pinned EVK3 HD driver configuration",
        )
    return replace(
        descriptor,
        model=MODEL_EVK3,
        attributes=tuple(attributes[identifier] for identifier in range(1, 44)),
    )


def _canonical_device_capabilities(
    model: int,
    driver_name: str,
    driver_version: str,
    reported_bias_bounds: Mapping[str, tuple[int, int]] | None,
) -> Evk4DeviceCapabilities:
    if driver_name != DRIVER_NAME:
        raise ConfigurationError("unsupported capability driver identity")
    if model == MODEL_EVK4 and driver_version in (
        PYTHON_DRIVER_VERSION,
        PATCHED_PYTHON_DRIVER_VERSION,
    ):
        return _build_python_018_evk4_device_capabilities(
            driver_version, reported_bias_bounds
        )
    if model == MODEL_EVK4 and driver_version == NATIVE_DRIVER_VERSION:
        return _native_evk4_device_capabilities(reported_bias_bounds)
    if model == MODEL_EVK3 and driver_version == NATIVE_DRIVER_VERSION:
        if reported_bias_bounds:
            raise ConfigurationError(
                "EVK3 capability profile has no bias-bound readback"
            )
        return _native_evk3_hd_device_capabilities()
    raise ConfigurationError("unsupported model and driver capability profile")


def evk4_device_capabilities(
    driver_version: str = PYTHON_DRIVER_VERSION,
    reported_bias_bounds: Mapping[str, tuple[int, int]] | None = None,
) -> Evk4DeviceCapabilities:
    descriptor = _canonical_device_capabilities(
        MODEL_EVK4, DRIVER_NAME, driver_version, reported_bias_bounds
    )
    _validate_device_capabilities(descriptor, canonical=True)
    return descriptor


def evk3_hd_device_capabilities(
    driver_version: str = NATIVE_DRIVER_VERSION,
) -> Evk4DeviceCapabilities:
    descriptor = _canonical_device_capabilities(
        MODEL_EVK3, DRIVER_NAME, driver_version, None
    )
    _validate_device_capabilities(descriptor, canonical=True)
    return descriptor


def _value_matches(value_type: int, value: object) -> bool:
    kinds = FbAttributeValueType.AttributeValueType
    if value_type in (
        kinds.Int16,
        kinds.UInt16,
        kinds.UInt32,
        kinds.UInt64,
        kinds.Int64,
    ):
        if type(value) is not int:
            return False
        limits = {
            kinds.Int16: (-32768, 32767),
            kinds.UInt16: (0, 65535),
            kinds.UInt32: (0, (1 << 32) - 1),
            kinds.UInt64: (0, (1 << 64) - 1),
            kinds.Int64: (-(1 << 63), (1 << 63) - 1),
        }
        return limits[value_type][0] <= value <= limits[value_type][1]
    if value_type == kinds.Float64:
        return type(value) in (int, float) and math.isfinite(value)
    if value_type == kinds.Boolean:
        return type(value) is bool
    if value_type == kinds.Clock:
        return type(value) is Clock
    if value_type == kinds.UInt64Vector:
        return isinstance(value, tuple) and all(
            type(item) is int and 0 <= item < (1 << 64) for item in value
        )
    if value_type == kinds.RateLimiter:
        return value is None or isinstance(value, RateLimiter)
    if value_type == kinds.String:
        return isinstance(value, str) and len(value.encode()) <= 1024
    if value_type == kinds.Connection:
        return (
            type(value) is int
            and 0 <= value <= FbConnectionKind.ConnectionKind.Ethernet
        )
    return False


def _validate_device_capabilities(
    descriptor: Evk4DeviceCapabilities, *, canonical: bool
) -> None:
    if not isinstance(descriptor, Evk4DeviceCapabilities):
        raise ConfigurationError("descriptor must be Evk4DeviceCapabilities")
    _integer(
        descriptor.configuration_schema_version,
        "configuration_schema_version",
        1,
        65535,
    )
    if descriptor.configuration_schema_version != CONFIGURATION_SCHEMA_VERSION:
        raise ConfigurationError("unsupported configuration schema version")
    if (
        descriptor.driver_name != DRIVER_NAME
        or not descriptor.driver_version
        or len(descriptor.driver_version.encode()) > 128
        or descriptor.model not in (MODEL_EVK4, MODEL_EVK3)
    ):
        raise ConfigurationError("invalid driver or model identity")
    _integer(descriptor.width, "width", 1, 65535)
    _integer(descriptor.height, "height", 1, 65535)
    if descriptor.readback_mode != FbReadbackMode.ReadbackMode.Unavailable:
        raise ConfigurationError(
            "EVK4 configuration readback is unavailable in driver 0.18.2"
        )
    ids = [attribute.id for attribute in descriptor.attributes]
    if len(ids) != 43 or set(ids) != set(range(1, 44)):
        raise ConfigurationError(
            "capability IDs must enumerate each supported ID 1..43 exactly once"
        )
    vtype = FbAttributeValueType.AttributeValueType
    expected_types = {
        **{identifier: vtype.Int16 for identifier in range(1, 14)},
        14: vtype.UInt64Vector,
        15: vtype.UInt64Vector,
        16: vtype.UInt64Vector,
        17: vtype.Boolean,
        18: vtype.Boolean,
        19: vtype.Clock,
        20: vtype.RateLimiter,
        21: vtype.Boolean,
        22: vtype.UInt64,
        23: vtype.UInt64,
        24: vtype.UInt64,
        25: vtype.Float64,
        26: vtype.Boolean,
        27: vtype.String,
        28: vtype.String,
        29: vtype.UInt64,
        30: vtype.String,
        31: vtype.UInt16,
        32: vtype.UInt16,
        33: vtype.String,
        34: vtype.Connection,
        35: vtype.Float64,
        36: vtype.Int64,
        37: vtype.UInt64,
        38: vtype.Boolean,
        39: vtype.Float64,
        40: vtype.UInt64,
        41: vtype.UInt64,
        42: vtype.UInt64,
        43: vtype.UInt64,
    }
    for attribute in descriptor.attributes:
        if attribute.value_type != expected_types[attribute.id]:
            raise ConfigurationError(
                f"value type does not match stable ID {attribute.id}"
            )
        if (
            not isinstance(attribute.field_path, str)
            or not attribute.field_path
            or len(attribute.field_path.encode()) > 256
        ):
            raise ConfigurationError("invalid attribute field path")
        if attribute.default_is_absent != (attribute.default_value is None):
            raise ConfigurationError("default absence flag conflicts with value")
        if attribute.default_value is not None and not _value_matches(
            attribute.value_type, attribute.default_value
        ):
            raise ConfigurationError(
                f"default value has wrong type for {attribute.field_path}"
            )
        if (
            attribute.default_provenance
            == FbDefaultProvenance.DefaultProvenance.NoDefault
            and not attribute.default_is_absent
        ):
            raise ConfigurationError("no-default provenance conflicts with a value")
        if (
            attribute.dependency is not None
            and len(attribute.dependency.encode()) > 1024
        ):
            raise ConfigurationError("dependency text exceeds limit")
        bounds = attribute.bounds
        if bounds.knowledge != FbConstraintKnowledge.ConstraintKnowledge.Known and (
            bounds.minimum is not None
            or bounds.maximum is not None
            or bounds.tuple_length
        ):
            raise ConfigurationError("unknown bounds cannot contain numeric limits")
        if (bounds.minimum is None) != (bounds.maximum is None):
            raise ConfigurationError("bounds require both endpoints")
        if bounds.minimum is not None and (
            not _value_matches(attribute.value_type, bounds.minimum)
            or not _value_matches(attribute.value_type, bounds.maximum)
        ):
            raise ConfigurationError("bounds value type mismatch")
        if (
            attribute.value_type == FbAttributeValueType.AttributeValueType.UInt64Vector
            and (
                bounds.tuple_length == 0
                or (
                    attribute.default_value is not None
                    and len(attribute.default_value) != bounds.tuple_length
                )
            )
        ):
            raise ConfigurationError(
                "vector default does not match advertised tuple length"
            )
        if (
            attribute.writable
            and attribute.change_mode == FbChangeMode.ChangeMode.ReadOnly
        ):
            raise ConfigurationError("writable attribute cannot be read-only")
    expected_features = {
        FbFeatureId.FeatureId.NoiseFilter: FbFeatureSupport.FeatureSupport.NotImplemented,
        FbFeatureId.FeatureId.AntiFlicker: FbFeatureSupport.FeatureSupport.NotImplemented,
        FbFeatureId.FeatureId.AutoExposure: FbFeatureSupport.FeatureSupport.NotDeviceFeature,
    }
    if len(descriptor.features) != 3 or dict(descriptor.features) != expected_features:
        raise ConfigurationError(
            "feature support inventory is unsupported or duplicated"
        )
    if canonical:
        device_readback = FbConstraintProvenance.ConstraintProvenance.DeviceReadback
        attributes_by_id = {
            attribute.id: attribute for attribute in descriptor.attributes
        }
        reported_bias_bounds = {}
        for identifier, name in enumerate(BIAS_FIELDS, start=1):
            bounds = attributes_by_id[identifier].bounds
            native_threshold_representation = (
                descriptor.model == MODEL_EVK4
                and descriptor.driver_version == NATIVE_DRIVER_VERSION
                and identifier in (4, 6)
            )
            if native_threshold_representation:
                wire_type = FbConstraintProvenance.ConstraintProvenance.WireType
                if (
                    bounds.knowledge != FbConstraintKnowledge.ConstraintKnowledge.Known
                    or bounds.provenance != wire_type
                    or bounds.minimum != 0
                    or bounds.maximum != 255
                    or bounds.tuple_length != 0
                    or bounds.minimum_provenance != wire_type
                    or bounds.maximum_provenance != wire_type
                ):
                    raise ConfigurationError(
                        "native threshold wire representation bounds are invalid"
                    )
                continue
            if bounds.knowledge == FbConstraintKnowledge.ConstraintKnowledge.Known:
                if (
                    bounds.provenance != device_readback
                    or bounds.minimum_provenance != device_readback
                    or bounds.maximum_provenance != device_readback
                    or bounds.tuple_length != 0
                    or bounds.minimum is None
                    or bounds.maximum is None
                    or bounds.minimum > bounds.maximum
                ):
                    raise ConfigurationError(
                        "known bias bounds require a valid device readback"
                    )
                reported_bias_bounds[name] = (bounds.minimum, bounds.maximum)
        expected = _canonical_device_capabilities(
            descriptor.model,
            descriptor.driver_name,
            descriptor.driver_version,
            reported_bias_bounds or None,
        )
        if descriptor != expected:
            raise ConfigurationError(
                "capability metadata differs from the canonical device profile"
            )


def validate_device_capabilities(descriptor: Evk4DeviceCapabilities) -> None:
    _validate_device_capabilities(descriptor, canonical=True)


def _build_capability_value(
    builder: flatbuffers.Builder, value_type: int, value: object
) -> tuple[int, int]:
    av = FbAttributeValue.AttributeValue
    if value_type == FbAttributeValueType.AttributeValueType.Int16:
        FbInt16Value.Int16ValueStart(builder)
        FbInt16Value.Int16ValueAddValue(builder, value)
        offset = FbInt16Value.Int16ValueEnd(builder)
        kind = av.Int16Value
    elif value_type == FbAttributeValueType.AttributeValueType.UInt16:
        FbUInt16Value.UInt16ValueStart(builder)
        FbUInt16Value.UInt16ValueAddValue(builder, value)
        offset = FbUInt16Value.UInt16ValueEnd(builder)
        kind = av.UInt16Value
    elif value_type == FbAttributeValueType.AttributeValueType.UInt32:
        FbUInt32Value.UInt32ValueStart(builder)
        FbUInt32Value.UInt32ValueAddValue(builder, value)
        offset = FbUInt32Value.UInt32ValueEnd(builder)
        kind = av.UInt32Value
    elif value_type == FbAttributeValueType.AttributeValueType.UInt64:
        FbUInt64Value.UInt64ValueStart(builder)
        FbUInt64Value.UInt64ValueAddValue(builder, value)
        offset = FbUInt64Value.UInt64ValueEnd(builder)
        kind = av.UInt64Value
    elif value_type == FbAttributeValueType.AttributeValueType.Int64:
        FbInt64Value.Int64ValueStart(builder)
        FbInt64Value.Int64ValueAddValue(builder, value)
        offset = FbInt64Value.Int64ValueEnd(builder)
        kind = av.Int64Value
    elif value_type == FbAttributeValueType.AttributeValueType.Float64:
        FbFloat64Value.Float64ValueStart(builder)
        FbFloat64Value.Float64ValueAddValue(builder, value)
        offset = FbFloat64Value.Float64ValueEnd(builder)
        kind = av.Float64Value
    elif value_type == FbAttributeValueType.AttributeValueType.Boolean:
        FbBooleanValue.BooleanValueStart(builder)
        FbBooleanValue.BooleanValueAddValue(builder, value)
        offset = FbBooleanValue.BooleanValueEnd(builder)
        kind = av.BooleanValue
    elif value_type == FbAttributeValueType.AttributeValueType.Clock:
        FbClockValueData.ClockValueDataStart(builder)
        FbClockValueData.ClockValueDataAddValue(builder, int(value))
        offset = FbClockValueData.ClockValueDataEnd(builder)
        kind = av.ClockValueData
    elif value_type == FbAttributeValueType.AttributeValueType.UInt64Vector:
        offset = _create_u64_vector(builder, tuple(value))
        FbUInt64VectorValue.UInt64VectorValueStart(builder)
        FbUInt64VectorValue.UInt64VectorValueAddValues(builder, offset)
        offset = FbUInt64VectorValue.UInt64VectorValueEnd(builder)
        kind = av.UInt64VectorValue
    elif value_type == FbAttributeValueType.AttributeValueType.RateLimiter:
        raise ConfigurationError("nullable rate-limiter default must be absent")
    elif value_type == FbAttributeValueType.AttributeValueType.String:
        string = builder.CreateString(value)
        FbStringValue.StringValueStart(builder)
        FbStringValue.StringValueAddValue(builder, string)
        offset = FbStringValue.StringValueEnd(builder)
        kind = av.StringValue
    elif value_type == FbAttributeValueType.AttributeValueType.Connection:
        FbConnectionValue.ConnectionValueStart(builder)
        FbConnectionValue.ConnectionValueAddValue(builder, value)
        offset = FbConnectionValue.ConnectionValueEnd(builder)
        kind = av.ConnectionValue
    else:
        raise ConfigurationError("unknown capability value type")
    return kind, offset


def _build_capability_attribute(
    builder: flatbuffers.Builder, attribute: AttributeCapability
) -> int:
    path = builder.CreateString(attribute.field_path)
    dependency = (
        builder.CreateString(attribute.dependency)
        if attribute.dependency is not None
        else 0
    )
    default_kind, default_offset = (0, 0)
    if attribute.default_value is not None:
        default_kind, default_offset = _build_capability_value(
            builder, attribute.value_type, attribute.default_value
        )
    bounds = attribute.bounds
    min_kind, min_offset = (0, 0)
    max_kind, max_offset = (0, 0)
    if bounds.minimum is not None:
        min_kind, min_offset = _build_capability_value(
            builder, attribute.value_type, bounds.minimum
        )
        max_kind, max_offset = _build_capability_value(
            builder, attribute.value_type, bounds.maximum
        )
    FbAttributeBounds.AttributeBoundsStart(builder)
    FbAttributeBounds.AttributeBoundsAddKnowledge(builder, bounds.knowledge)
    FbAttributeBounds.AttributeBoundsAddProvenance(builder, bounds.provenance)
    FbAttributeBounds.AttributeBoundsAddMinimumType(builder, min_kind)
    if min_offset:
        FbAttributeBounds.AttributeBoundsAddMinimum(builder, min_offset)
    FbAttributeBounds.AttributeBoundsAddMaximumType(builder, max_kind)
    if max_offset:
        FbAttributeBounds.AttributeBoundsAddMaximum(builder, max_offset)
    FbAttributeBounds.AttributeBoundsAddTupleLength(builder, bounds.tuple_length)
    FbAttributeBounds.AttributeBoundsAddMinimumProvenance(
        builder, bounds.minimum_provenance
    )
    FbAttributeBounds.AttributeBoundsAddMaximumProvenance(
        builder, bounds.maximum_provenance
    )
    bounds_offset = FbAttributeBounds.AttributeBoundsEnd(builder)
    FbAttributeCapability.AttributeCapabilityStart(builder)
    FbAttributeCapability.AttributeCapabilityAddId(builder, attribute.id)
    FbAttributeCapability.AttributeCapabilityAddFieldPath(builder, path)
    FbAttributeCapability.AttributeCapabilityAddValueType(builder, attribute.value_type)
    FbAttributeCapability.AttributeCapabilityAddUnit(builder, attribute.unit)
    FbAttributeCapability.AttributeCapabilityAddReadable(builder, attribute.readable)
    FbAttributeCapability.AttributeCapabilityAddWritable(builder, attribute.writable)
    FbAttributeCapability.AttributeCapabilityAddDefaultProvenance(
        builder, attribute.default_provenance
    )
    FbAttributeCapability.AttributeCapabilityAddDefaultValueType(builder, default_kind)
    if default_offset:
        FbAttributeCapability.AttributeCapabilityAddDefaultValue(
            builder, default_offset
        )
    FbAttributeCapability.AttributeCapabilityAddDefaultIsAbsent(
        builder, attribute.default_is_absent
    )
    FbAttributeCapability.AttributeCapabilityAddBounds(builder, bounds_offset)
    FbAttributeCapability.AttributeCapabilityAddChangeMode(
        builder, attribute.change_mode
    )
    FbAttributeCapability.AttributeCapabilityAddReadbackMode(
        builder, attribute.readback_mode
    )
    if dependency:
        FbAttributeCapability.AttributeCapabilityAddDependency(builder, dependency)
    return FbAttributeCapability.AttributeCapabilityEnd(builder)


def encode_device_capabilities(descriptor: Evk4DeviceCapabilities) -> bytes:
    validate_device_capabilities(descriptor)
    builder = flatbuffers.Builder(2048)
    attribute_offsets = [
        _build_capability_attribute(builder, item) for item in descriptor.attributes
    ]
    builder.StartVector(4, len(attribute_offsets), 4)
    for offset in reversed(attribute_offsets):
        builder.PrependUOffsetTRelative(offset)
    attributes = builder.EndVector()
    feature_offsets = []
    for feature_id, support in descriptor.features:
        FbFeatureCapability.FeatureCapabilityStart(builder)
        FbFeatureCapability.FeatureCapabilityAddId(builder, feature_id)
        FbFeatureCapability.FeatureCapabilityAddSupport(builder, support)
        feature_offsets.append(FbFeatureCapability.FeatureCapabilityEnd(builder))
    builder.StartVector(4, len(feature_offsets), 4)
    for offset in reversed(feature_offsets):
        builder.PrependUOffsetTRelative(offset)
    features = builder.EndVector()
    driver_name = builder.CreateString(descriptor.driver_name)
    driver_version = builder.CreateString(descriptor.driver_version)
    FbDeviceCapabilities.DeviceCapabilitiesStart(builder)
    FbDeviceCapabilities.DeviceCapabilitiesAddModel(builder, descriptor.model)
    FbDeviceCapabilities.DeviceCapabilitiesAddConfigurationSchemaVersion(
        builder, descriptor.configuration_schema_version
    )
    FbDeviceCapabilities.DeviceCapabilitiesAddDriverName(builder, driver_name)
    FbDeviceCapabilities.DeviceCapabilitiesAddDriverVersion(builder, driver_version)
    FbDeviceCapabilities.DeviceCapabilitiesAddWidth(builder, descriptor.width)
    FbDeviceCapabilities.DeviceCapabilitiesAddHeight(builder, descriptor.height)
    FbDeviceCapabilities.DeviceCapabilitiesAddReadbackMode(
        builder, descriptor.readback_mode
    )
    FbDeviceCapabilities.DeviceCapabilitiesAddAttributes(builder, attributes)
    FbDeviceCapabilities.DeviceCapabilitiesAddFeatures(builder, features)
    payload = FbDeviceCapabilities.DeviceCapabilitiesEnd(builder)
    FbEnvelope.EnvelopeStart(builder)
    FbEnvelope.EnvelopeAddVersion(builder, PROTOCOL_VERSION)
    FbEnvelope.EnvelopeAddPayloadType(builder, FbPayload.Payload.DeviceCapabilities)
    FbEnvelope.EnvelopeAddPayload(builder, payload)
    root = FbEnvelope.EnvelopeEnd(builder)
    builder.FinishSizePrefixed(root, file_identifier=b"PCAP")
    packet = bytes(builder.Output())
    if len(packet) > MAX_ENVELOPE_BYTES:
        raise ConfigurationError("capability envelope exceeds 4 MiB")
    return packet


def _decode_capability_value(kind: int, table: object, expected_type: int) -> object:
    union_to_type = {
        FbAttributeValue.AttributeValue.Int16Value: FbAttributeValueType.AttributeValueType.Int16,
        FbAttributeValue.AttributeValue.UInt16Value: FbAttributeValueType.AttributeValueType.UInt16,
        FbAttributeValue.AttributeValue.UInt32Value: FbAttributeValueType.AttributeValueType.UInt32,
        FbAttributeValue.AttributeValue.UInt64Value: FbAttributeValueType.AttributeValueType.UInt64,
        FbAttributeValue.AttributeValue.Int64Value: FbAttributeValueType.AttributeValueType.Int64,
        FbAttributeValue.AttributeValue.Float64Value: FbAttributeValueType.AttributeValueType.Float64,
        FbAttributeValue.AttributeValue.BooleanValue: FbAttributeValueType.AttributeValueType.Boolean,
        FbAttributeValue.AttributeValue.ClockValueData: FbAttributeValueType.AttributeValueType.Clock,
        FbAttributeValue.AttributeValue.UInt64VectorValue: FbAttributeValueType.AttributeValueType.UInt64Vector,
        FbAttributeValue.AttributeValue.RateLimiterValue: FbAttributeValueType.AttributeValueType.RateLimiter,
        FbAttributeValue.AttributeValue.StringValue: FbAttributeValueType.AttributeValueType.String,
        FbAttributeValue.AttributeValue.ConnectionValue: FbAttributeValueType.AttributeValueType.Connection,
    }
    if union_to_type.get(kind) != expected_type:
        raise ConfigurationError("capability union type does not match declared type")
    loaders = {
        FbAttributeValue.AttributeValue.Int16Value: (FbInt16Value.Int16Value, "Value"),
        FbAttributeValue.AttributeValue.UInt16Value: (
            FbUInt16Value.UInt16Value,
            "Value",
        ),
        FbAttributeValue.AttributeValue.UInt32Value: (
            FbUInt32Value.UInt32Value,
            "Value",
        ),
        FbAttributeValue.AttributeValue.UInt64Value: (
            FbUInt64Value.UInt64Value,
            "Value",
        ),
        FbAttributeValue.AttributeValue.Int64Value: (FbInt64Value.Int64Value, "Value"),
        FbAttributeValue.AttributeValue.Float64Value: (
            FbFloat64Value.Float64Value,
            "Value",
        ),
        FbAttributeValue.AttributeValue.BooleanValue: (
            FbBooleanValue.BooleanValue,
            "Value",
        ),
        FbAttributeValue.AttributeValue.ClockValueData: (
            FbClockValueData.ClockValueData,
            "Value",
        ),
        FbAttributeValue.AttributeValue.UInt64VectorValue: (
            FbUInt64VectorValue.UInt64VectorValue,
            "Values",
        ),
        FbAttributeValue.AttributeValue.RateLimiterValue: (
            FbRateLimiterValue.RateLimiterValue,
            None,
        ),
        FbAttributeValue.AttributeValue.StringValue: (
            FbStringValue.StringValue,
            "Value",
        ),
        FbAttributeValue.AttributeValue.ConnectionValue: (
            FbConnectionValue.ConnectionValue,
            "Value",
        ),
    }
    if kind not in loaders:
        raise ConfigurationError("unknown capability value union")
    klass, accessor = loaders[kind]
    item = klass()
    item.Init(table.Bytes, table.Pos)
    if kind == FbAttributeValue.AttributeValue.UInt64VectorValue:
        return tuple(item.Values(i) for i in range(item.ValuesLength()))
    if kind == FbAttributeValue.AttributeValue.RateLimiterValue:
        return RateLimiter(item.ReferencePeriodUs(), item.MaximumEventsPerPeriod())
    value = getattr(item, accessor)()
    if kind == FbAttributeValue.AttributeValue.ClockValueData:
        return Clock(value)
    if kind == FbAttributeValue.AttributeValue.StringValue:
        return value.decode("utf-8", "strict")
    return value


def decode_device_capabilities(packet: bytes) -> Evk4DeviceCapabilities:
    if len(packet) < 12 or len(packet) > MAX_ENVELOPE_BYTES:
        raise ConfigurationError("packet length outside 4 MiB envelope bounds")
    if struct.unpack_from("<I", packet)[0] != len(packet) - 4:
        raise ConfigurationError("size-prefixed packet length mismatch")
    if not FbEnvelope.Envelope.EnvelopeBufferHasIdentifier(
        packet, 0, size_prefixed=True
    ):
        raise ConfigurationError("invalid PCAP file identifier")
    try:
        envelope = FbEnvelope.Envelope.GetRootAs(packet, 4)
        if envelope.Version() != PROTOCOL_VERSION:
            raise ConfigurationError(
                f"unsupported protocol version {envelope.Version()}"
            )
        if envelope.PayloadType() != FbPayload.Payload.DeviceCapabilities:
            raise ConfigurationError("unexpected payload type")
        payload = envelope.Payload()
        if payload is None:
            raise ConfigurationError("missing capabilities payload")
        table = FbDeviceCapabilities.DeviceCapabilities()
        table.Init(payload.Bytes, payload.Pos)
        if table.Model() not in (MODEL_EVK4, MODEL_EVK3):
            raise ConfigurationError("unsupported device model")
        attrs = []
        for index in range(table.AttributesLength()):
            item = table.Attributes(index)
            default_table = item.DefaultValue()
            default = (
                _decode_capability_value(
                    item.DefaultValueType(), default_table, item.ValueType()
                )
                if default_table is not None
                else None
            )
            bounds_table = item.Bounds()
            if bounds_table is None:
                raise ConfigurationError("missing attribute bounds metadata")
            minimum_table = bounds_table.Minimum()
            maximum_table = bounds_table.Maximum()
            minimum = (
                _decode_capability_value(
                    bounds_table.MinimumType(), minimum_table, item.ValueType()
                )
                if minimum_table is not None
                else None
            )
            maximum = (
                _decode_capability_value(
                    bounds_table.MaximumType(), maximum_table, item.ValueType()
                )
                if maximum_table is not None
                else None
            )
            bounds = CapabilityBounds(
                bounds_table.Knowledge(),
                bounds_table.Provenance(),
                minimum,
                maximum,
                bounds_table.TupleLength(),
                bounds_table.MinimumProvenance(),
                bounds_table.MaximumProvenance(),
            )
            path = item.FieldPath()
            dependency = item.Dependency()
            attrs.append(
                AttributeCapability(
                    item.Id(),
                    path.decode("utf-8", "strict") if path else "",
                    item.ValueType(),
                    item.Unit(),
                    item.Readable(),
                    item.Writable(),
                    item.DefaultProvenance(),
                    default,
                    item.DefaultIsAbsent(),
                    bounds,
                    item.ChangeMode(),
                    item.ReadbackMode(),
                    dependency.decode("utf-8", "strict") if dependency else None,
                )
            )
        features = tuple(
            (table.Features(i).Id(), table.Features(i).Support())
            for i in range(table.FeaturesLength())
        )
        driver_name = table.DriverName()
        driver_version = table.DriverVersion()
        descriptor = Evk4DeviceCapabilities(
            table.ConfigurationSchemaVersion(),
            driver_name.decode("utf-8", "strict") if driver_name else "",
            driver_version.decode("utf-8", "strict") if driver_version else "",
            table.Width(),
            table.Height(),
            table.ReadbackMode(),
            tuple(attrs),
            features,
            model=table.Model(),
        )
    except ConfigurationError:
        raise
    except (
        IndexError,
        OverflowError,
        struct.error,
        TypeError,
        ValueError,
        AttributeError,
    ) as error:
        raise ConfigurationError(
            "malformed or invalid capability FlatBuffer"
        ) from error
    validate_device_capabilities(descriptor)
    return descriptor
