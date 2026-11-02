from __future__ import annotations

import hashlib
from dataclasses import dataclass, replace

from configuration import (
    MAX_ENVELOPE_BYTES,
    ApplyStatus,
    ConfigurationState,
    Evk4DeviceCapabilities,
    ReadbackMode,
    ValueOrigin,
    decode_configuration_state,
    decode_device_capabilities,
    encode_configuration_state,
    encode_device_capabilities,
    validate_configuration_state,
)

CONFIGURATION_STATE_ATTACHMENT = "configuration-state.pcapmsg"
DEVICE_CAPABILITIES_ATTACHMENT = "device-capabilities.pcapmsg"
FLATBUFFERS_MEDIA_TYPE = "application/x-flatbuffers"
MAX_CONFIGURATION_METADATA_FIELDS = 16
MAX_CONFIGURATION_METADATA_TEXT_BYTES = 4096
MAX_CONFIGURATION_METADATA_BYTES = (
    MAX_CONFIGURATION_METADATA_FIELDS * MAX_CONFIGURATION_METADATA_TEXT_BYTES
)
MAX_RECORDING_CONFIGURATION_BYTES = (
    2 * MAX_ENVELOPE_BYTES + MAX_CONFIGURATION_METADATA_BYTES
)


def _attachment_records(
    state_packet: bytes | None, capabilities_packet: bytes | None
) -> tuple[tuple[str, str, bytes], ...]:
    records: list[tuple[str, str, bytes]] = []
    if state_packet is not None:
        records.append(
            (CONFIGURATION_STATE_ATTACHMENT, FLATBUFFERS_MEDIA_TYPE, state_packet)
        )
    if capabilities_packet is not None:
        records.append(
            (
                DEVICE_CAPABILITIES_ATTACHMENT,
                FLATBUFFERS_MEDIA_TYPE,
                capabilities_packet,
            )
        )
    return tuple(records)


def _metadata(
    state_packet: bytes | None, capabilities_packet: bytes | None
) -> tuple[tuple[str, str], ...]:
    state = (
        decode_configuration_state(state_packet) if state_packet is not None else None
    )
    capabilities = (
        decode_device_capabilities(capabilities_packet)
        if capabilities_packet is not None
        else None
    )
    if state is not None and encode_configuration_state(state) != state_packet:
        raise ValueError("configuration state packet is not canonical")
    if (
        capabilities is not None
        and encode_device_capabilities(capabilities) != capabilities_packet
    ):
        raise ValueError("device capabilities packet is not canonical")
    values = {
        "configuration_state_status": "available"
        if state is not None
        else "unavailable",
        "configuration_state_sha256": (
            hashlib.sha256(state_packet).hexdigest()
            if state_packet is not None
            else "unavailable"
        ),
        "configuration_acknowledged_application_status": "unavailable",
        "configuration_acknowledged_application_sha256": "unavailable",
        "configuration_acknowledged_application_request_id": "unavailable",
        "device_capabilities_status": (
            "available" if capabilities is not None else "unavailable"
        ),
        "device_capabilities_sha256": (
            hashlib.sha256(capabilities_packet).hexdigest()
            if capabilities_packet is not None
            else "unavailable"
        ),
    }
    if state is not None:
        values.update(
            {
                "configuration_session_generation": str(state.session_generation),
                "configuration_request_id": str(state.request_id),
                "configuration_apply_status": state.apply_status.name,
                "configuration_acknowledged_request_id": str(
                    state.acknowledged_request_id
                ),
                "configuration_readback_mode": state.readback_mode.name,
                "configuration_current_origin": state.current_origin.name,
                "configuration_applied_origin": state.applied_origin.name,
                "configuration_recording_phase": state.recording.phase.name,
                "configuration_sensor_policy": (
                    state.recording.sensor_configuration_policy.name
                ),
            }
        )
    return tuple(sorted(values.items()))


def _retained_bytes(
    state_packet: bytes | None,
    capabilities_packet: bytes | None,
    metadata: tuple[tuple[str, str], ...],
) -> int:
    attachments = _attachment_records(state_packet, capabilities_packet)
    attachment_bytes = sum(
        len(name.encode("utf-8")) + len(media_type.encode("utf-8")) + len(packet)
        for name, media_type, packet in attachments
    )
    metadata_bytes = sum(
        len(key.encode("utf-8")) + len(value.encode("utf-8")) for key, value in metadata
    )
    return attachment_bytes + metadata_bytes


@dataclass(frozen=True)
class RecordingConfigurationSnapshot:
    configuration_state_packet: bytes | None
    device_capabilities_packet: bytes | None
    metadata: tuple[tuple[str, str], ...]
    retained_bytes: int

    def __post_init__(self) -> None:
        packets = (
            self.configuration_state_packet,
            self.device_capabilities_packet,
        )
        for packet in packets:
            if packet is not None and type(packet) is not bytes:
                raise TypeError("configuration attachments must be immutable bytes")
            if packet is not None and len(packet) > MAX_ENVELOPE_BYTES:
                raise ValueError(
                    "configuration attachment exceeds the 4 MiB envelope limit"
                )
        packet_bytes = sum(len(packet) for packet in packets if packet is not None)
        if packet_bytes > 2 * MAX_ENVELOPE_BYTES:
            raise ValueError("combined configuration attachments exceed 8 MiB")
        if (
            not isinstance(self.metadata, tuple)
            or len(self.metadata) > MAX_CONFIGURATION_METADATA_FIELDS
        ):
            raise ValueError("configuration metadata exceeds its field limit")
        if any(
            not isinstance(item, tuple)
            or len(item) != 2
            or not all(isinstance(value, str) for value in item)
            for item in self.metadata
        ):
            raise TypeError("configuration metadata must be immutable string pairs")
        metadata_keys = tuple(key for key, _ in self.metadata)
        if len(set(metadata_keys)) != len(metadata_keys) or any(
            not key for key in metadata_keys
        ):
            raise ValueError("configuration metadata keys must be unique and nonempty")
        if any(
            len(value.encode("utf-8")) > MAX_CONFIGURATION_METADATA_TEXT_BYTES
            or len(key.encode("utf-8")) > MAX_CONFIGURATION_METADATA_TEXT_BYTES
            for key, value in self.metadata
        ):
            raise ValueError("configuration metadata text exceeds the replay limit")
        decoded_state = (
            decode_configuration_state(self.configuration_state_packet)
            if self.configuration_state_packet is not None
            else None
        )
        if (
            decoded_state is not None
            and _request_only_state(decoded_state) != decoded_state
        ):
            raise ValueError(
                "configuration state packet contains unacknowledged application data"
            )
        expected_metadata = _metadata(*packets)
        if self.metadata != expected_metadata:
            raise ValueError("configuration metadata does not match its typed packets")
        expected_bytes = _retained_bytes(*packets, self.metadata)
        if self.retained_bytes != expected_bytes:
            raise ValueError("configuration retained-byte count is inconsistent")
        if self.retained_bytes > MAX_RECORDING_CONFIGURATION_BYTES:
            raise ValueError("recording configuration exceeds its retained-byte limit")

    @property
    def attachments(self) -> tuple[tuple[str, str, bytes], ...]:
        return _attachment_records(
            self.configuration_state_packet,
            self.device_capabilities_packet,
        )


def _request_only_state(state: ConfigurationState | None) -> ConfigurationState | None:
    if state is None:
        return None
    validate_configuration_state(state)
    if (
        state.apply_status is ApplyStatus.VERIFIED_READBACK
        or state.readback_mode is ReadbackMode.DEVICE_READBACK
    ):
        raise ValueError("EVK4 configuration readback is unavailable")
    status = (
        ApplyStatus.DRIVER_CALL_RETURNED
        if state.apply_status is ApplyStatus.APPLIED_UNVERIFIED
        else state.apply_status
    )
    current = (
        state.current
        if state.current is not None
        and state.current_origin is ValueOrigin.APPLICATION_SHADOW
        else None
    )
    current_origin = (
        ValueOrigin.APPLICATION_SHADOW if current is not None else ValueOrigin.UNKNOWN
    )
    return replace(
        state,
        current=current,
        current_origin=current_origin,
        applied=None,
        applied_origin=ValueOrigin.UNKNOWN,
        apply_status=status,
        readback_mode=ReadbackMode.UNAVAILABLE,
        acknowledged_request_id=0,
    )


def build_recording_configuration_snapshot(
    state: ConfigurationState | None,
    capabilities: Evk4DeviceCapabilities | None,
) -> RecordingConfigurationSnapshot:
    recordable_state = _request_only_state(state)
    state_packet = (
        encode_configuration_state(recordable_state)
        if recordable_state is not None
        else None
    )
    capabilities_packet = (
        encode_device_capabilities(capabilities) if capabilities is not None else None
    )
    metadata = _metadata(state_packet, capabilities_packet)
    return RecordingConfigurationSnapshot(
        state_packet,
        capabilities_packet,
        metadata,
        _retained_bytes(state_packet, capabilities_packet, metadata),
    )


def unavailable_recording_configuration() -> RecordingConfigurationSnapshot:
    return build_recording_configuration_snapshot(None, None)
