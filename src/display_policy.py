from __future__ import annotations

from collections import deque
from collections.abc import Mapping
from dataclasses import dataclass, replace
from enum import StrEnum
from statistics import median

from binding_bootstrap import Source
from capture_data import EventBatch
from configuration import (
    Evk4DeviceCapabilities,
    FbConstraintKnowledge,
    FbConstraintProvenance,
    RecordingPhase,
    validate_device_capabilities,
)
from event_visualization import VisualizationConfig


class DisplayPolicyError(ValueError):
    pass


class PolicyProvenance(StrEnum):
    APPLICATION_POLICY = "application_policy"
    EVENT_BATCH_SENSOR_CLOCK = "event_batch_sensor_clock"
    UNKNOWN = "unknown"


@dataclass(frozen=True)
class DisplayWindowBounds:
    minimum_us: int
    maximum_us: int
    step_us: int
    provenance: PolicyProvenance

    def __post_init__(self) -> None:
        if (
            type(self.minimum_us) is not int
            or type(self.maximum_us) is not int
            or type(self.step_us) is not int
            or self.minimum_us <= 0
            or self.maximum_us < self.minimum_us
            or self.step_us <= 0
            or (self.maximum_us - self.minimum_us) % self.step_us
        ):
            raise DisplayPolicyError("display bounds must be an aligned positive range")
        if self.provenance is not PolicyProvenance.APPLICATION_POLICY:
            raise DisplayPolicyError(
                "display bounds require application-policy provenance"
            )


@dataclass(frozen=True)
class DisplayAdjustmentPolicy:
    bounds: DisplayWindowBounds = DisplayWindowBounds(
        minimum_us=5_000,
        maximum_us=500_000,
        step_us=5_000,
        provenance=PolicyProvenance.APPLICATION_POLICY,
    )
    target_events: int = 5_000
    statistic_batch_limit: int = 9
    enabled: bool = True
    sensor_tuning_enabled: bool = False
    deadband_fraction: float = 0.2
    maximum_updates_per_sensor_span: int = 4
    update_budget_span_us: int = 100_000

    def __post_init__(self) -> None:
        if not isinstance(self.bounds, DisplayWindowBounds):
            raise DisplayPolicyError("bounds must be DisplayWindowBounds")
        if type(self.target_events) is not int or self.target_events < 1:
            raise DisplayPolicyError("target_events must be a positive integer")
        if (
            type(self.statistic_batch_limit) is not int
            or not 1 <= self.statistic_batch_limit <= 255
        ):
            raise DisplayPolicyError("statistic_batch_limit must be in [1, 255]")
        if (
            type(self.enabled) is not bool
            or type(self.sensor_tuning_enabled) is not bool
        ):
            raise DisplayPolicyError("policy switches must be bool")
        if (
            type(self.deadband_fraction) not in (int, float)
            or not 0.0 <= self.deadband_fraction < 1.0
        ):
            raise DisplayPolicyError("deadband_fraction must be finite in [0, 1)")
        if (
            type(self.maximum_updates_per_sensor_span) is not int
            or not 1 <= self.maximum_updates_per_sensor_span <= 255
            or type(self.update_budget_span_us) is not int
            or not 1 <= self.update_budget_span_us <= (1 << 63) - 1
        ):
            raise DisplayPolicyError(
                "sensor-time update budget must be finite and positive"
            )


@dataclass(frozen=True)
class DisplayPolicyPreset:
    name: str
    label: str
    policy: DisplayAdjustmentPolicy
    provenance: PolicyProvenance


@dataclass(frozen=True)
class DisplayAdjustment:
    configuration: VisualizationConfig
    observed_batch_count: int
    median_event_rate_per_us: float
    target_events: int
    provenance: PolicyProvenance


def inspect_display_policy_presets() -> tuple[DisplayPolicyPreset, ...]:
    return (
        DisplayPolicyPreset(
            name="balanced",
            label="Application display policy; sensor-time event batches, not calibration",
            policy=DisplayAdjustmentPolicy(),
            provenance=PolicyProvenance.APPLICATION_POLICY,
        ),
        DisplayPolicyPreset(
            name="detail",
            label="Shorter display window for dense event batches; not sensor tuning",
            policy=DisplayAdjustmentPolicy(
                bounds=DisplayWindowBounds(
                    minimum_us=5_000,
                    maximum_us=250_000,
                    step_us=5_000,
                    provenance=PolicyProvenance.APPLICATION_POLICY,
                ),
                target_events=2_500,
            ),
            provenance=PolicyProvenance.APPLICATION_POLICY,
        ),
        DisplayPolicyPreset(
            name="context",
            label="Longer display window for sparse event batches; not sensor tuning",
            policy=DisplayAdjustmentPolicy(
                bounds=DisplayWindowBounds(
                    minimum_us=10_000,
                    maximum_us=1_000_000,
                    step_us=10_000,
                    provenance=PolicyProvenance.APPLICATION_POLICY,
                ),
                target_events=7_500,
            ),
            provenance=PolicyProvenance.APPLICATION_POLICY,
        ),
    )


def sensor_tuning_prerequisites_met(
    policy: DisplayAdjustmentPolicy,
    recording_phase: RecordingPhase | None,
    *,
    source: Source | None,
    capabilities: Evk4DeviceCapabilities | None,
    verified_bias_bounds: Mapping[str, tuple[int, int]] | None,
) -> bool:
    if not policy.sensor_tuning_enabled:
        return False
    if source is not Source.Camera:
        return False
    if recording_phase not in (RecordingPhase.IDLE, RecordingPhase.COMPLETED):
        return False
    if capabilities is None or verified_bias_bounds is None:
        return False
    try:
        validate_device_capabilities(capabilities)
    except (TypeError, ValueError):
        return False
    if set(verified_bias_bounds) != {
        attribute.field_path.removeprefix("biases.")
        for attribute in capabilities.attributes[:13]
    }:
        return False
    for attribute in capabilities.attributes[:13]:
        bounds = attribute.bounds
        pair = verified_bias_bounds.get(attribute.field_path.removeprefix("biases."))
        if (
            not attribute.writable
            or bounds.knowledge != FbConstraintKnowledge.ConstraintKnowledge.Known
            or bounds.provenance
            != FbConstraintProvenance.ConstraintProvenance.DeviceReadback
            or bounds.minimum_provenance
            != FbConstraintProvenance.ConstraintProvenance.DeviceReadback
            or bounds.maximum_provenance
            != FbConstraintProvenance.ConstraintProvenance.DeviceReadback
            or type(pair) is not tuple
            or len(pair) != 2
            or pair != (bounds.minimum, bounds.maximum)
        ):
            return False
    return True


class AutomaticDisplayController:
    def __init__(self, policy: DisplayAdjustmentPolicy | None = None) -> None:
        self.policy = policy or DisplayAdjustmentPolicy()
        self._batch_rates: deque[float] = deque(
            maxlen=self.policy.statistic_batch_limit
        )
        self._update_times_us: deque[int] = deque(
            maxlen=self.policy.maximum_updates_per_sensor_span
        )
        self._last_sensor_time_us: int | None = None

    @property
    def retained_batch_count(self) -> int:
        return len(self._batch_rates)

    @property
    def retained_update_count(self) -> int:
        return len(self._update_times_us)

    def reset_source(self) -> None:
        self._batch_rates.clear()
        self._update_times_us.clear()
        self._last_sensor_time_us = None

    def observe(
        self,
        batch: EventBatch,
        current: VisualizationConfig,
    ) -> DisplayAdjustment | None:
        if not isinstance(batch, EventBatch):
            raise DisplayPolicyError(
                "automatic adjustment requires a canonical EventBatch"
            )
        if not isinstance(current, VisualizationConfig):
            raise DisplayPolicyError("current must be VisualizationConfig")
        if not self.policy.enabled or batch.count < 2:
            return None
        span_us = int(batch.t[-1]) - int(batch.t[0])
        if span_us <= 0:
            return None
        sensor_time_us = int(batch.t[-1])
        if (
            self._last_sensor_time_us is not None
            and sensor_time_us < self._last_sensor_time_us
        ):
            self.reset_source()
        self._last_sensor_time_us = sensor_time_us
        self._batch_rates.append(batch.count / span_us)
        rate = median(self._batch_rates)
        raw_window = self.policy.target_events / rate
        bounds = self.policy.bounds
        bounded = min(bounds.maximum_us, max(bounds.minimum_us, raw_window))
        steps = round((bounded - bounds.minimum_us) / bounds.step_us)
        display_window_us = bounds.minimum_us + steps * bounds.step_us
        display_window_us = min(
            bounds.maximum_us, max(bounds.minimum_us, display_window_us)
        )
        deadband_us = max(
            bounds.step_us,
            int(current.display_window_us * self.policy.deadband_fraction),
        )
        if abs(display_window_us - current.display_window_us) < deadband_us:
            return None
        cutoff_us = sensor_time_us - self.policy.update_budget_span_us
        while self._update_times_us and self._update_times_us[0] <= cutoff_us:
            self._update_times_us.popleft()
        if len(self._update_times_us) >= self.policy.maximum_updates_per_sensor_span:
            return None
        self._update_times_us.append(sensor_time_us)
        return DisplayAdjustment(
            configuration=replace(current, display_window_us=display_window_us),
            observed_batch_count=len(self._batch_rates),
            median_event_rate_per_us=rate,
            target_events=self.policy.target_events,
            provenance=PolicyProvenance.EVENT_BATCH_SENSOR_CLOCK,
        )
