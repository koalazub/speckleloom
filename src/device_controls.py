from __future__ import annotations

import importlib.metadata
import json
import os
import pathlib
import re
import tempfile
import threading
from collections.abc import Callable, Mapping
from dataclasses import dataclass, replace
from enum import Enum
from typing import Self

from neuromorphic_drivers.generated.devices import prophesee_evk4 as evk4

from configuration import (
    ApplyStatus,
    Biases,
    Clock,
    ConfigurationError,
    ConfigurationState,
    DeviceSensorConfiguration,
    Evk4DeviceCapabilities,
    RateLimiter,
    ReadbackMode,
    RecordingPhase,
    RecordingState,
    TransportOptions,
    ValueOrigin,
    VisualizationSettings,
    encode_configuration_state,
    encode_device_capabilities,
    evk4_device_capabilities,
    validate_configuration_state,
    validate_sensor_configuration,
)

AUTO_TUNING_ENABLED = False
PRESET_SCHEMA_VERSION = 1
DRIVER_NAME = "neuromorphic_drivers"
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
ACTIVE_RECORDING_PHASES = frozenset(
    (
        RecordingPhase.STARTING,
        RecordingPhase.RECORDING,
        RecordingPhase.FLUSHING,
        RecordingPhase.FAILED,
    )
)
TRANSPORT_FIELDS = (
    ("iterator_timeout_seconds", lambda options: options.iterator_timeout_seconds),
    ("raw", lambda options: options.raw),
    ("serial_selector", lambda options: options.serial_selector),
    ("address_selector", lambda options: options.address_selector),
    ("ring.buffer_length", lambda options: options.ring.buffer_length),
    ("ring.ring_length", lambda options: options.ring.ring_length),
    ("ring.parallel_submissions", lambda options: options.ring.parallel_submissions),
    (
        "iterator_maximum_raw_packets",
        lambda options: options.iterator_maximum_raw_packets,
    ),
)


@dataclass(frozen=True)
class SensorPreset:
    name: str
    label: str
    configuration: DeviceSensorConfiguration
    origin: ValueOrigin


class DeviceApplyFailure(RuntimeError):
    def __init__(self, state: ConfigurationState):
        self.state = state
        super().__init__(state.error or "EVK4 configuration update failed")


class ConfigurationStateDeliveryFailure(RuntimeError):
    def __init__(self, state: ConfigurationState):
        self.state = state
        super().__init__("configuration state delivery failed")


class NativeConfigurationStatus(Enum):
    QUEUED = "queued"
    APPLIED = "applied"
    SUPERSEDED = "superseded"
    ERROR = "error"
    CLOSED = "closed"
    UNKNOWN = "unknown"


@dataclass(frozen=True)
class ConfigurationTicketResult:
    session_generation: int
    request_id: int
    ticket: int
    status: NativeConfigurationStatus
    error: str | None = None
    waiter_cancelled: bool = False


@dataclass(frozen=True)
class ConfigurationSubmission:
    state: ConfigurationState
    ticket: int
    lease: ApplyLease


class ApplyLease:
    def __init__(self, ownership_lock: threading.Lock, request: ConfigurationState):
        self.session_generation = request.session_generation
        self.request_id = request.request_id
        self._ownership_lock = ownership_lock
        self._release_lock = threading.Lock()
        self._released = False

    def matches(self, session_generation: int, request_id: int) -> bool:
        with self._release_lock:
            return (
                not self._released
                and self.session_generation == session_generation
                and self.request_id == request_id
            )

    def release(self) -> None:
        with self._release_lock:
            if self._released:
                return
            self._released = True
            self._ownership_lock.release()

    def __enter__(self) -> Self:
        return self

    def __exit__(
        self, exception_type: object, exception: object, traceback: object
    ) -> None:
        self.release()


class ApplyOwnership:
    def __init__(self) -> None:
        self._lock = threading.Lock()

    def try_acquire(self, request: ConfigurationState) -> ApplyLease | None:
        if not isinstance(request, ConfigurationState):
            raise ConfigurationError(
                "apply ownership requires a typed configuration request"
            )
        if request.apply_status is not ApplyStatus.PENDING:
            raise ConfigurationError("apply ownership requires a pending request")
        if not self._lock.acquire(blocking=False):
            return None
        return ApplyLease(self._lock, request)


def deliver_configuration_state(
    emit_state: Callable[[ConfigurationState], bool] | None,
    state: ConfigurationState,
) -> None:
    if emit_state is None:
        return
    try:
        delivered = emit_state(state)
    except Exception as error:
        raise ConfigurationStateDeliveryFailure(state) from error
    if type(delivered) is not bool or not delivered:
        raise ConfigurationStateDeliveryFailure(state)


def driver_version() -> str:
    return importlib.metadata.version("neuromorphic-drivers")


def driver_default_configuration() -> DeviceSensorConfiguration:
    return from_driver_configuration(evk4.Configuration())


def from_driver_configuration(
    driver_configuration: evk4.Configuration,
) -> DeviceSensorConfiguration:
    if not isinstance(driver_configuration, evk4.Configuration):
        raise ConfigurationError("driver configuration must be EVK4 Configuration")
    driver_clock = {
        evk4.Clock.INTERNAL: Clock.INTERNAL,
        evk4.Clock.INTERNAL_WITH_OUTPUT_ENABLED: Clock.INTERNAL_WITH_OUTPUT_ENABLED,
        evk4.Clock.EXTERNAL: Clock.EXTERNAL,
    }
    try:
        clock = driver_clock[driver_configuration.clock]
    except (KeyError, TypeError) as error:
        raise ConfigurationError("unsupported EVK4 driver clock") from error
    limiter = driver_configuration.rate_limiter
    configuration = DeviceSensorConfiguration(
        biases=Biases(
            **{name: getattr(driver_configuration.biases, name) for name in BIAS_FIELDS}
        ),
        x_mask=tuple(driver_configuration.x_mask),
        y_mask=tuple(driver_configuration.y_mask),
        pixel_mask=tuple(driver_configuration.pixel_mask),
        mask_intersection_only=driver_configuration.mask_intersection_only,
        enable_external_trigger=driver_configuration.enable_external_trigger,
        clock=clock,
        rate_limiter=(
            RateLimiter(limiter.reference_period_us, limiter.maximum_events_per_period)
            if limiter is not None
            else None
        ),
        enable_output=driver_configuration.enable_output,
    )
    validate_sensor_configuration(configuration)
    return configuration


def to_driver_configuration(
    configuration: DeviceSensorConfiguration,
    *,
    bias_bounds: Mapping[str, tuple[int, int]] | None = None,
) -> evk4.Configuration:
    validate_sensor_configuration(configuration, bias_bounds)
    driver_clock = {
        Clock.INTERNAL: evk4.Clock.INTERNAL,
        Clock.INTERNAL_WITH_OUTPUT_ENABLED: evk4.Clock.INTERNAL_WITH_OUTPUT_ENABLED,
        Clock.EXTERNAL: evk4.Clock.EXTERNAL,
    }
    limiter = configuration.rate_limiter
    result = evk4.Configuration(
        biases=evk4.Biases(
            **{name: getattr(configuration.biases, name) for name in BIAS_FIELDS}
        ),
        x_mask=tuple(configuration.x_mask),
        y_mask=tuple(configuration.y_mask),
        pixel_mask=tuple(configuration.pixel_mask),
        mask_intersection_only=configuration.mask_intersection_only,
        enable_external_trigger=configuration.enable_external_trigger,
        clock=driver_clock[configuration.clock],
        rate_limiter=(
            evk4.RateLimiter(
                limiter.reference_period_us,
                limiter.maximum_events_per_period,
            )
            if limiter is not None
            else None
        ),
        enable_output=configuration.enable_output,
    )
    result.serialize()
    return result


def normalize_reported_bias_bounds(
    bounds: evk4.BiasesBounds,
) -> dict[str, tuple[int, int]]:
    if not isinstance(bounds, evk4.BiasesBounds):
        raise ConfigurationError("bounds must be driver-reported EVK4 BiasesBounds")
    normalized: dict[str, tuple[int, int]] = {}
    for name in BIAS_FIELDS:
        item = getattr(bounds, name)
        if not isinstance(item, evk4.Bounds):
            raise ConfigurationError(f"biases.{name} bounds have an unexpected type")
        minimum = item.minimum
        maximum = item.maximum
        if (
            type(minimum) is not int
            or type(maximum) is not int
            or minimum < -32768
            or maximum > 32767
            or minimum > maximum
        ):
            raise ConfigurationError(f"biases.{name} bounds are invalid")
        normalized[name] = (minimum, maximum)
    return normalized


def capability_descriptor(
    bias_bounds: Mapping[str, tuple[int, int]] | None = None,
) -> Evk4DeviceCapabilities:
    return evk4_device_capabilities(driver_version(), reported_bias_bounds=bias_bounds)


def capability_packet(
    bias_bounds: Mapping[str, tuple[int, int]] | None = None,
) -> bytes:
    return encode_device_capabilities(capability_descriptor(bias_bounds))


def state_packet(state: ConfigurationState) -> bytes:
    return encode_configuration_state(state)


def transport_reopen_changes(
    current: TransportOptions, requested: TransportOptions
) -> tuple[str, ...]:
    return tuple(
        path
        for path, get_value in TRANSPORT_FIELDS
        if get_value(current) != get_value(requested)
    )


def inspect_builtin_presets() -> tuple[SensorPreset, ...]:
    return (
        SensorPreset(
            name="driver-defaults",
            label="Driver constructor defaults; not hardware readback",
            configuration=driver_default_configuration(),
            origin=ValueOrigin.DRIVER_DEFAULT,
        ),
    )


def _preset_name(name: str) -> str:
    if (
        not isinstance(name, str)
        or re.fullmatch(r"[a-z0-9][a-z0-9_-]{0,47}", name) is None
    ):
        raise ConfigurationError(
            "preset name must be 1-48 lowercase letters, digits, _ or -"
        )
    return name


def _configuration_document(
    configuration: DeviceSensorConfiguration,
) -> dict[str, object]:
    validate_sensor_configuration(configuration)
    limiter = configuration.rate_limiter
    return {
        "biases": {name: getattr(configuration.biases, name) for name in BIAS_FIELDS},
        "x_mask": list(configuration.x_mask),
        "y_mask": list(configuration.y_mask),
        "pixel_mask": list(configuration.pixel_mask),
        "mask_intersection_only": configuration.mask_intersection_only,
        "enable_external_trigger": configuration.enable_external_trigger,
        "clock": int(configuration.clock),
        "rate_limiter": (
            {
                "reference_period_us": limiter.reference_period_us,
                "maximum_events_per_period": limiter.maximum_events_per_period,
            }
            if limiter is not None
            else None
        ),
        "enable_output": configuration.enable_output,
    }


def _configuration_from_document(value: object) -> DeviceSensorConfiguration:
    expected = {
        "biases",
        "x_mask",
        "y_mask",
        "pixel_mask",
        "mask_intersection_only",
        "enable_external_trigger",
        "clock",
        "rate_limiter",
        "enable_output",
    }
    if not isinstance(value, dict) or set(value) != expected:
        raise ConfigurationError("preset configuration fields do not match schema")
    biases = value["biases"]
    if not isinstance(biases, dict) or set(biases) != set(BIAS_FIELDS):
        raise ConfigurationError("preset biases do not match schema")
    for field_name in ("x_mask", "y_mask", "pixel_mask"):
        if not isinstance(value[field_name], list):
            raise ConfigurationError(f"preset {field_name} must be a list")
    clock_value = value["clock"]
    if type(clock_value) is not int:
        raise ConfigurationError("preset clock must be an integer enum value")
    try:
        clock = Clock(clock_value)
    except ValueError as error:
        raise ConfigurationError("preset clock is unsupported") from error
    limiter_value = value["rate_limiter"]
    if limiter_value is None:
        limiter = None
    else:
        if not isinstance(limiter_value, dict) or set(limiter_value) != {
            "reference_period_us",
            "maximum_events_per_period",
        }:
            raise ConfigurationError("preset rate limiter does not match schema")
        limiter = RateLimiter(
            limiter_value["reference_period_us"],
            limiter_value["maximum_events_per_period"],
        )
    configuration = DeviceSensorConfiguration(
        biases=Biases(**biases),
        x_mask=tuple(value["x_mask"]),
        y_mask=tuple(value["y_mask"]),
        pixel_mask=tuple(value["pixel_mask"]),
        mask_intersection_only=value["mask_intersection_only"],
        enable_external_trigger=value["enable_external_trigger"],
        clock=clock,
        rate_limiter=limiter,
        enable_output=value["enable_output"],
    )
    validate_sensor_configuration(configuration)
    return configuration


class PresetStore:
    def __init__(self, directory: pathlib.Path):
        self.directory = pathlib.Path(directory)
        self._lock = threading.RLock()

    def names(self) -> tuple[str, ...]:
        with self._lock:
            if not self.directory.exists():
                return ()
            return tuple(
                sorted(
                    path.stem
                    for path in self.directory.glob("*.json")
                    if path.is_file()
                )
            )

    def save(self, name: str, configuration: DeviceSensorConfiguration) -> pathlib.Path:
        name = _preset_name(name)
        document = {
            "schema_version": PRESET_SCHEMA_VERSION,
            "driver_name": DRIVER_NAME,
            "driver_version": driver_version(),
            "name": name,
            "configuration": _configuration_document(configuration),
        }
        with self._lock:
            self.directory.mkdir(parents=True, exist_ok=True)
            target = self.directory / f"{name}.json"
            temporary_name: str | None = None
            try:
                with tempfile.NamedTemporaryFile(
                    mode="w",
                    encoding="utf-8",
                    dir=self.directory,
                    prefix=f".{name}.",
                    suffix=".tmp",
                    delete=False,
                ) as stream:
                    temporary_name = stream.name
                    json.dump(document, stream, sort_keys=True, separators=(",", ":"))
                    stream.flush()
                    os.fsync(stream.fileno())
                os.replace(temporary_name, target)
            finally:
                if temporary_name is not None:
                    pathlib.Path(temporary_name).unlink(missing_ok=True)
        return target

    def load(self, name: str) -> DeviceSensorConfiguration:
        name = _preset_name(name)
        path = self.directory / f"{name}.json"
        with self._lock:
            try:
                document = json.loads(path.read_text(encoding="utf-8"))
            except (OSError, json.JSONDecodeError) as error:
                raise ConfigurationError(f"cannot read preset {name}") from error
        expected = {
            "schema_version",
            "driver_name",
            "driver_version",
            "name",
            "configuration",
        }
        if not isinstance(document, dict) or set(document) != expected:
            raise ConfigurationError("preset metadata does not match schema")
        if (
            type(document["schema_version"]) is not int
            or document["schema_version"] != PRESET_SCHEMA_VERSION
            or document["driver_name"] != DRIVER_NAME
            or document["driver_version"] != driver_version()
            or document["name"] != name
        ):
            raise ConfigurationError("preset schema or driver identity mismatch")
        return _configuration_from_document(document["configuration"])


def _error_text(error: BaseException) -> str:
    text = f"{type(error).__name__}: {error}"
    return text.encode("utf-8", "replace")[:1024].decode("utf-8", "ignore")


class DeviceControls:
    def __init__(
        self,
        session_generation: int,
        *,
        active_transport: TransportOptions | None = None,
        visualization: VisualizationSettings | None = None,
        initial_application_shadow: DeviceSensorConfiguration | None = None,
        bias_bounds: Mapping[str, tuple[int, int]] | None = None,
    ):
        if type(session_generation) is not int or not 1 <= session_generation < 1 << 64:
            raise ConfigurationError("session_generation must be a positive uint64")
        if bias_bounds is not None:
            evk4_device_capabilities(driver_version(), reported_bias_bounds=bias_bounds)
            if initial_application_shadow is not None:
                validate_sensor_configuration(initial_application_shadow, bias_bounds)
        self._session_generation = session_generation
        self._active_transport = (
            active_transport if active_transport is not None else TransportOptions()
        )
        self._visualization = (
            visualization if visualization is not None else VisualizationSettings()
        )
        self._shadow = initial_application_shadow
        self._applied: DeviceSensorConfiguration | None = None
        self._bias_bounds = dict(bias_bounds) if bias_bounds is not None else None
        self._last_request_id = 0
        self._pending: tuple[ConfigurationState, evk4.Configuration] | None = None
        self._ticketed_submission: ConfigurationSubmission | None = None
        self._state: ConfigurationState | None = None
        self._lock = threading.RLock()
        self._apply_ownership = ApplyOwnership()

    @property
    def state(self) -> ConfigurationState | None:
        with self._lock:
            return self._state

    @property
    def pending(self) -> bool:
        with self._lock:
            return self._pending is not None

    def capabilities_packet(self) -> bytes:
        return capability_packet(self._bias_bounds)

    def new_request(
        self,
        request_id: int,
        configuration: DeviceSensorConfiguration,
        recording: RecordingState,
    ) -> ConfigurationState:
        return ConfigurationState(
            session_generation=self._session_generation,
            request_id=request_id,
            requested=configuration,
            apply_status=ApplyStatus.PENDING,
            readback_mode=ReadbackMode.UNAVAILABLE,
            transport=self._active_transport,
            visualization=self._visualization,
            recording=recording,
        )

    def request_for_preset(
        self,
        name: str,
        request_id: int,
        recording: RecordingState,
    ) -> ConfigurationState:
        for preset in inspect_builtin_presets():
            if preset.name == name:
                return self.new_request(request_id, preset.configuration, recording)
        raise ConfigurationError(f"unknown built-in preset {name}")

    def reset_request(
        self, request_id: int, recording: RecordingState
    ) -> ConfigurationState:
        return self.new_request(request_id, driver_default_configuration(), recording)

    def revert_request(
        self, request_id: int, recording: RecordingState
    ) -> ConfigurationState:
        with self._lock:
            if self._applied is None:
                raise ConfigurationError(
                    "no driver-acknowledged application shadow to revert"
                )
            configuration = self._applied
        return self.new_request(request_id, configuration, recording)

    def _make_state(
        self,
        request: ConfigurationState,
        recording: RecordingState,
        status: ApplyStatus,
        *,
        error: str | None = None,
        acknowledged_request_id: int = 0,
        current: DeviceSensorConfiguration | None = None,
        applied: DeviceSensorConfiguration | None = None,
    ) -> ConfigurationState:
        current = self._shadow if current is None else current
        applied = self._applied if applied is None else applied
        current_origin = (
            ValueOrigin.APPLICATION_SHADOW
            if current is not None
            else ValueOrigin.UNKNOWN
        )
        applied_origin = (
            ValueOrigin.APPLICATION_SHADOW
            if applied is not None
            else ValueOrigin.UNKNOWN
        )
        normalized_recording = replace(
            recording, session_generation=self._session_generation
        )
        return ConfigurationState(
            session_generation=self._session_generation,
            request_id=request.request_id,
            requested=request.requested,
            current=current,
            current_origin=current_origin,
            applied=applied,
            applied_origin=applied_origin,
            apply_status=status,
            readback_mode=ReadbackMode.UNAVAILABLE,
            acknowledged_request_id=acknowledged_request_id,
            transport=self._active_transport,
            visualization=self._visualization,
            recording=normalized_recording,
            error=error,
        )

    def _reject(
        self,
        request: ConfigurationState,
        recording: RecordingState,
        message: str,
    ) -> ConfigurationState:
        state = self._make_state(
            request,
            recording,
            ApplyStatus.REJECTED,
            error=message,
        )
        self._state = state
        return state

    def submit_request(
        self,
        request: ConfigurationState,
        recording: RecordingState,
    ) -> ConfigurationState:
        with self._lock:
            validate_configuration_state(
                request,
                expected_generation=self._session_generation,
                last_request_id=self._last_request_id,
            )
            if request.apply_status is not ApplyStatus.PENDING:
                raise ConfigurationError(
                    "configuration request must have Pending status"
                )
            if (
                request.current is not None
                or request.applied is not None
                or request.current_origin is not ValueOrigin.UNKNOWN
                or request.applied_origin is not ValueOrigin.UNKNOWN
                or request.acknowledged_request_id != 0
                or request.error is not None
            ):
                raise ConfigurationError(
                    "configuration request cannot claim current or applied state"
                )
            if recording.session_generation not in (0, self._session_generation):
                raise ConfigurationError("recording session generation mismatch")
            if self._pending is not None:
                raise ConfigurationError("one configuration request is already pending")
            self._last_request_id = request.request_id
            if recording.phase in ACTIVE_RECORDING_PHASES:
                return self._reject(
                    request,
                    recording,
                    "sensor configuration is frozen while recording starts, records, flushes, or has failed",
                )
            reopen_fields = transport_reopen_changes(
                self._active_transport, request.transport
            )
            if reopen_fields:
                return self._reject(
                    request,
                    recording,
                    "transport changes require device reopen: "
                    + ", ".join(reopen_fields),
                )
            if request.visualization != self._visualization:
                return self._reject(
                    request,
                    recording,
                    "visualization settings are not applied by the EVK4 sensor control service",
                )
            if request.requested.biases != (
                self._shadow.biases if self._shadow is not None else None
            ):
                if self._bias_bounds is None:
                    return self._reject(
                        request,
                        recording,
                        "hardware bias bounds are unknown; bias changes are disabled",
                    )
                changed_biases = tuple(
                    name
                    for name in BIAS_FIELDS
                    if self._shadow is None
                    or getattr(request.requested.biases, name)
                    != getattr(self._shadow.biases, name)
                )
                missing_bounds = tuple(
                    name for name in changed_biases if name not in self._bias_bounds
                )
                if missing_bounds:
                    return self._reject(
                        request,
                        recording,
                        "hardware bias bounds are unknown for: "
                        + ", ".join(missing_bounds),
                    )
            try:
                validate_sensor_configuration(
                    request.requested, bias_bounds=self._bias_bounds
                )
                driver_configuration = to_driver_configuration(
                    request.requested, bias_bounds=self._bias_bounds
                )
            except ConfigurationError as error:
                return self._reject(request, recording, str(error))
            pending_state = self._make_state(request, recording, ApplyStatus.PENDING)
            self._pending = (pending_state, driver_configuration)
            self._state = pending_state
            return pending_state

    def _claim_pending_apply(
        self,
    ) -> tuple[ConfigurationState, evk4.Configuration, ApplyLease]:
        with self._lock:
            if self._pending is None:
                raise ConfigurationError("no pending configuration request")
            pending_state, driver_configuration = self._pending
            lease = self._apply_ownership.try_acquire(pending_state)
            if lease is None:
                raise ConfigurationError(
                    "configuration request is already being applied"
                )
            return pending_state, driver_configuration, lease

    def submit_pending_ticket(
        self,
        submit_ticket: Callable[[evk4.Configuration, ConfigurationState], int],
        recording: RecordingState,
        *,
        start_waiter: Callable[[int, ConfigurationState], None],
        emit_state: Callable[[ConfigurationState], bool] | None = None,
    ) -> ConfigurationSubmission:
        pending_state, driver_configuration, lease = self._claim_pending_apply()
        try:
            with self._lock:
                if self._pending is None or self._pending[0] is not pending_state:
                    raise ConfigurationError(
                        "pending configuration request changed before ticket submission"
                    )
                if recording.phase in ACTIVE_RECORDING_PHASES:
                    rejected = self._reject(
                        pending_state,
                        recording,
                        "sensor configuration is frozen while recording starts, records, flushes, or has failed",
                    )
                    self._pending = None
                    lease.release()
                    return ConfigurationSubmission(rejected, 0, lease)
                if recording.session_generation not in (0, self._session_generation):
                    rejected = self._reject(
                        pending_state,
                        recording,
                        "recording session generation mismatch",
                    )
                    self._pending = None
                    lease.release()
                    return ConfigurationSubmission(rejected, 0, lease)
                submitted = self._make_state(
                    pending_state, recording, ApplyStatus.SUBMITTED
                )
                self._state = submitted
            deliver_configuration_state(emit_state, submitted)
            ticket = submit_ticket(driver_configuration, submitted)
            if type(ticket) is not int or ticket < 0:
                raise ConfigurationError(
                    "native configuration submission returned an invalid ticket"
                )
            submission = ConfigurationSubmission(submitted, ticket, lease)
            with self._lock:
                if (
                    self._pending is None
                    or self._pending[0] is not pending_state
                    or not lease.matches(
                        self._session_generation, pending_state.request_id
                    )
                ):
                    raise ConfigurationError(
                        "configuration request lost ownership during ticket submission"
                    )
                self._ticketed_submission = submission
                self._state = submitted
            start_waiter(ticket, submitted)
            return submission
        except BaseException as error:
            failed = self._make_state(
                pending_state,
                recording,
                ApplyStatus.FAILED,
                error=_error_text(error),
            )
            with self._lock:
                if self._pending is not None and self._pending[0] is pending_state:
                    self._pending = None
                if (
                    self._ticketed_submission is not None
                    and self._ticketed_submission.lease is lease
                ):
                    self._ticketed_submission = None
                if lease.matches(self._session_generation, pending_state.request_id):
                    self._state = failed
            lease.release()
            if isinstance(error, Exception):
                raise DeviceApplyFailure(failed) from error
            raise

    def reconcile_ticket_completion(
        self,
        result: ConfigurationTicketResult,
        recording: RecordingState,
        *,
        emit_state: Callable[[ConfigurationState], bool] | None = None,
    ) -> ConfigurationState | None:
        with self._lock:
            submission = self._ticketed_submission
            if submission is None:
                return None
            request = submission.state
            if (
                result.session_generation != request.session_generation
                or result.request_id != request.request_id
                or result.ticket != submission.ticket
                or request.session_generation != self._session_generation
                or self._pending is None
                or self._pending[0].request_id != request.request_id
            ):
                return None
            if result.waiter_cancelled:
                return self._state
            if result.status is NativeConfigurationStatus.QUEUED:
                return self._state
            lease = submission.lease
            if result.status is NativeConfigurationStatus.APPLIED:
                requested = request.requested
                terminal = self._make_state(
                    request,
                    recording,
                    ApplyStatus.APPLIED_UNVERIFIED,
                    acknowledged_request_id=request.request_id,
                    current=requested,
                    applied=requested,
                )
                self._shadow = requested
                self._applied = requested
            else:
                message = result.error or {
                    NativeConfigurationStatus.SUPERSEDED: "native configuration request was superseded",
                    NativeConfigurationStatus.ERROR: "native configuration request failed",
                    NativeConfigurationStatus.CLOSED: "camera closed before configuration completed",
                    NativeConfigurationStatus.UNKNOWN: "native configuration ended with an unknown status",
                }.get(
                    result.status, "native configuration ended without acknowledgement"
                )
                terminal = self._make_state(
                    request,
                    recording,
                    ApplyStatus.FAILED,
                    error=message,
                )
            self._pending = None
            self._ticketed_submission = None
            self._state = terminal
        lease.release()
        deliver_configuration_state(emit_state, terminal)
        return terminal

    def close_pending_ticket(
        self, recording: RecordingState
    ) -> ConfigurationState | None:
        with self._lock:
            submission = self._ticketed_submission
            if submission is None:
                return None
            state = self._make_state(
                submission.state,
                recording,
                ApplyStatus.FAILED,
                error="camera closed before configuration completed",
            )
            self._ticketed_submission = None
            self._pending = None
            self._state = state
        submission.lease.release()
        return state

    def apply_pending(
        self,
        device: evk4.PropheseeEvk4Device,
        recording: RecordingState,
        *,
        emit_state: Callable[[ConfigurationState], bool] | None = None,
    ) -> ConfigurationState:
        pending_state, driver_configuration, lease = self._claim_pending_apply()
        with lease:
            with self._lock:
                if self._pending is None or self._pending[0] is not pending_state:
                    raise ConfigurationError(
                        "pending configuration request changed during apply"
                    )
                if recording.phase in ACTIVE_RECORDING_PHASES:
                    rejected = self._reject(
                        pending_state,
                        recording,
                        "sensor configuration is frozen while recording starts, records, flushes, or has failed",
                    )
                    self._pending = None
                    return rejected
                if recording.session_generation not in (0, self._session_generation):
                    rejected = self._reject(
                        pending_state,
                        recording,
                        "recording session generation mismatch",
                    )
                    self._pending = None
                    return rejected
                if pending_state.session_generation != self._session_generation:
                    rejected = self._reject(
                        pending_state,
                        recording,
                        "configuration session generation changed before apply",
                    )
                    self._pending = None
                    return rejected
                submitted = self._make_state(
                    pending_state, recording, ApplyStatus.SUBMITTED
                )
                self._state = submitted
            try:
                deliver_configuration_state(emit_state, submitted)
            except BaseException as error:
                failed = self._make_state(
                    pending_state,
                    recording,
                    ApplyStatus.FAILED,
                    error=f"state delivery failed before driver call: {_error_text(error)}",
                )
                with self._lock:
                    if self._pending is not None and self._pending[0] is pending_state:
                        self._pending = None
                        if lease.matches(
                            self._session_generation, pending_state.request_id
                        ):
                            self._state = failed
                        elif self._state is submitted:
                            self._state = None
                if isinstance(error, Exception):
                    raise ConfigurationStateDeliveryFailure(failed) from error
                raise
            with self._lock:
                still_owned = (
                    lease.matches(self._session_generation, pending_state.request_id)
                    and self._pending is not None
                    and self._pending[0] is pending_state
                )
                if not still_owned:
                    if self._pending is not None and self._pending[0] is pending_state:
                        self._pending = None
                    if self._state is submitted:
                        self._state = None
                    raise ConfigurationError(
                        "configuration request lost ownership before driver call"
                    )
            try:
                device.update_configuration(driver_configuration)
            except BaseException as error:
                failed = self._make_state(
                    pending_state,
                    recording,
                    ApplyStatus.FAILED,
                    error=_error_text(error),
                )
                with self._lock:
                    if self._pending is not None and self._pending[0] is pending_state:
                        self._pending = None
                        if lease.matches(
                            self._session_generation, pending_state.request_id
                        ):
                            self._state = failed
                        elif self._state is submitted:
                            self._state = None
                if isinstance(error, Exception):
                    failure = DeviceApplyFailure(failed)
                    try:
                        deliver_configuration_state(emit_state, failed)
                    except ConfigurationStateDeliveryFailure as delivery_error:
                        raise delivery_error from failure
                    raise failure from error
                raise
            with self._lock:
                still_owned = (
                    lease.matches(self._session_generation, pending_state.request_id)
                    and self._pending is not None
                    and self._pending[0] is pending_state
                )
                if not still_owned:
                    if self._pending is not None and self._pending[0] is pending_state:
                        self._pending = None
                    if self._state is submitted:
                        self._state = None
                    raise ConfigurationError(
                        "configuration apply completed after its session generation changed"
                    )
                requested = pending_state.requested
                returned = self._make_state(
                    pending_state,
                    recording,
                    ApplyStatus.DRIVER_CALL_RETURNED,
                    acknowledged_request_id=pending_state.request_id,
                )
                applied = self._make_state(
                    pending_state,
                    recording,
                    ApplyStatus.APPLIED_UNVERIFIED,
                    acknowledged_request_id=pending_state.request_id,
                    current=requested,
                    applied=requested,
                )
                self._shadow = requested
                self._applied = requested
                self._pending = None
                self._state = applied
            deliver_configuration_state(emit_state, returned)
            deliver_configuration_state(emit_state, applied)
            return applied
