from __future__ import annotations

import struct
from dataclasses import replace

import capture_protocol
from configuration import (
    ApplyStatus,
    ConfigurationState,
    DeviceSensorConfiguration,
    ReadbackMode,
    RecordingState,
    TransportOptions,
    ValueOrigin,
    VisualizationSettings,
    decode_configuration_state,
    validate_configuration_state,
)
from device_controls import driver_default_configuration
from replay_analysis_protocol import (
    ReplayAnalysisRequest,
    ReplayExportCancelRequest,
    decode_replay_analysis_request,
    decode_replay_export_cancel_request,
)

INITIAL_CONFIGURATION_REQUEST_ID = 1
FIRST_CONFIGURATION_REQUEST_ID = 2


class ControlProtocolError(ValueError):
    def __init__(
        self,
        message: str,
        *,
        category: str = "control",
        fatal: bool = False,
    ) -> None:
        self.category = category
        self.fatal = fatal
        super().__init__(message)


def decode_control_message(
    packet: bytes,
) -> (
    capture_protocol.Command
    | ConfigurationState
    | ReplayAnalysisRequest
    | ReplayExportCancelRequest
):
    if not isinstance(packet, bytes):
        raise ControlProtocolError("control packet must be bytes")
    if len(packet) < 12 or len(packet) > capture_protocol.MAX_PACKET_BYTES:
        raise ControlProtocolError("packet length outside bounds")
    size = struct.unpack_from("<I", packet, 0)[0]
    if size != len(packet) - 4:
        raise ControlProtocolError("size-prefixed packet length mismatch")
    if not capture_protocol.FbEnvelope.Envelope.EnvelopeBufferHasIdentifier(
        packet, 0, size_prefixed=True
    ):
        raise ControlProtocolError("invalid PCAP file identifier")
    try:
        envelope = capture_protocol.FbEnvelope.Envelope.GetRootAs(packet, 4)
        if envelope.Version() != capture_protocol.VERSION:
            raise ControlProtocolError("unsupported protocol version")
        payload_type = envelope.PayloadType()
        if payload_type == capture_protocol.FbPayload.Payload.Command:
            try:
                return capture_protocol.decode_command(packet)
            except Exception as error:
                raise ControlProtocolError(
                    f"invalid Command payload: {type(error).__name__}: {error}",
                    category="command",
                ) from error
        if payload_type == capture_protocol.FbPayload.Payload.ConfigurationState:
            try:
                return decode_configuration_state(packet)
            except Exception as error:
                raise ControlProtocolError(
                    f"invalid ConfigurationState payload: {type(error).__name__}: {error}",
                    category="configuration",
                ) from error
        if payload_type == capture_protocol.FbPayload.Payload.ReplayAnalysisRequest:
            try:
                return decode_replay_analysis_request(packet)
            except Exception as error:
                raise ControlProtocolError(
                    f"invalid ReplayAnalysisRequest payload: {type(error).__name__}: {error}",
                    category="replay_analysis",
                ) from error
        if payload_type == capture_protocol.FbPayload.Payload.ReplayExportCancelRequest:
            try:
                return decode_replay_export_cancel_request(packet)
            except Exception as error:
                raise ControlProtocolError(
                    f"invalid ReplayExportCancelRequest payload: {type(error).__name__}: {error}",
                    category="replay_analysis",
                ) from error
        raise ControlProtocolError(f"unexpected control payload type: {payload_type}")
    except ControlProtocolError:
        raise
    except Exception as error:
        raise ControlProtocolError(
            f"malformed PCAP envelope: {type(error).__name__}: {error}"
        ) from error


def validate_control_request(
    request: ConfigurationState,
    *,
    session_generation: int,
    last_request_id: int,
) -> None:
    try:
        validate_configuration_state(
            request,
            expected_generation=session_generation,
            last_request_id=last_request_id,
        )
    except Exception as error:
        raise ControlProtocolError(
            f"configuration request rejected: {type(error).__name__}: {error}",
            category="configuration",
        ) from error


def initial_configuration_state(
    *,
    session_generation: int,
    transport: TransportOptions,
    visualization: VisualizationSettings,
    recording: RecordingState,
    initial_application_shadow: DeviceSensorConfiguration | None = None,
) -> ConfigurationState:
    requested = (
        initial_application_shadow
        if initial_application_shadow is not None
        else driver_default_configuration()
    )
    state = ConfigurationState(
        session_generation=session_generation,
        request_id=INITIAL_CONFIGURATION_REQUEST_ID,
        requested=requested,
        current=initial_application_shadow,
        current_origin=(
            ValueOrigin.APPLICATION_SHADOW
            if initial_application_shadow is not None
            else ValueOrigin.UNKNOWN
        ),
        applied=None,
        applied_origin=ValueOrigin.UNKNOWN,
        apply_status=ApplyStatus.NOT_REQUESTED,
        readback_mode=ReadbackMode.UNAVAILABLE,
        acknowledged_request_id=0,
        transport=transport,
        visualization=visualization,
        recording=replace(recording, session_generation=session_generation),
        error=None,
    )
    validate_configuration_state(state, expected_generation=session_generation)
    return state
