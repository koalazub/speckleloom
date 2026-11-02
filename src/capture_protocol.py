from __future__ import annotations

import struct
from dataclasses import dataclass
from enum import IntEnum
from typing import BinaryIO

import flatbuffers

from binding_bootstrap import (
    FbAcquisition,
    FbCommand,
    FbCommandKind,
    FbDevice,
    FbDeviceList,
    FbDiagnostics,
    FbEnvelope,
    FbFrame,
    FbPayload,
    FbPreview,
    FbRecording,
    FbRecordingPhase,
    FbSessionError,
    FbSessionFinished,
    FbSessionReady,
    FbVisualization,
    FbVisualizationPhase,
)
from binding_bootstrap import FbSource as FbSource

MAX_PACKET_BYTES = 4 * 1024 * 1024
VERSION = 1


class CommandKind(IntEnum):
    START_RECORDING = FbCommandKind.CommandKind.StartRecording
    STOP_RECORDING = FbCommandKind.CommandKind.StopRecording
    PAUSE_PREVIEW = FbCommandKind.CommandKind.PausePreview
    RESUME_PREVIEW = FbCommandKind.CommandKind.ResumePreview
    SHUTDOWN = FbCommandKind.CommandKind.Shutdown
    ENABLE_RERUN = FbCommandKind.CommandKind.EnableRerun
    DISABLE_RERUN = FbCommandKind.CommandKind.DisableRerun


@dataclass(frozen=True)
class Command:
    kind: CommandKind
    path: str = ""
    accumulation_ms: int = 0


@dataclass(frozen=True)
class DeviceInfo:
    name: str
    serial: str
    width: int = 0
    height: int = 0
    error: str = ""


@dataclass(frozen=True)
class AcquisitionState:
    sensor_clock_us: int = 0
    total_events: int = 0
    positive_events: int = 0
    negative_events: int = 0
    total_rate_hz: float = 0.0
    positive_rate_hz: float = 0.0
    negative_rate_hz: float = 0.0
    backlog: int = 0
    dropped_packets: int = 0
    delivery_latency_ms: float = 0.0
    driver_status_available: bool = False
    dropped_packets_available: bool = False


@dataclass(frozen=True)
class RecordingState:
    phase: int = FbRecordingPhase.RecordingPhase.Idle
    path: str = ""
    bytes_written: int = 0
    events_written: int = 0
    triggers_written: int = 0
    queue_bytes: int = 0
    finalized: bool = False
    error: str = ""


@dataclass(frozen=True)
class PreviewState:
    sequence: int = 0
    fps: float = 30.0
    accumulation_ms: int = 50
    paused: bool = False
    skipped_batches: int = 0
    processing_ms: float = 0.0


@dataclass(frozen=True)
class VisualizationState:
    phase: int = FbVisualizationPhase.VisualizationPhase.Disabled
    sampled_events: int = 0
    skipped_batches: int = 0
    queue_bytes: int = 0
    error: str = ""


def _envelope(builder: flatbuffers.Builder, kind: int, payload: int) -> bytes:
    FbEnvelope.EnvelopeStart(builder)
    FbEnvelope.EnvelopeAddVersion(builder, VERSION)
    FbEnvelope.EnvelopeAddPayloadType(builder, kind)
    FbEnvelope.EnvelopeAddPayload(builder, payload)
    root = FbEnvelope.EnvelopeEnd(builder)
    builder.FinishSizePrefixed(root, file_identifier=b"PCAP")
    packet = bytes(builder.Output())
    if len(packet) > MAX_PACKET_BYTES:
        raise ValueError("protocol packet exceeds 4 MiB")
    return packet


def encode_command(command: Command) -> bytes:
    if command.accumulation_ms < 0 or command.accumulation_ms > 10_000:
        raise ValueError("accumulation_ms outside protocol range")
    builder = flatbuffers.Builder(128)
    path = builder.CreateString(command.path) if command.path else 0
    FbCommand.CommandStart(builder)
    FbCommand.CommandAddKind(builder, int(command.kind))
    if path:
        FbCommand.CommandAddPath(builder, path)
    FbCommand.CommandAddAccumulationMs(builder, command.accumulation_ms)
    payload = FbCommand.CommandEnd(builder)
    return _envelope(builder, FbPayload.Payload.Command, payload)


def encode_error(category: str, message: str) -> bytes:
    builder = flatbuffers.Builder(256)
    category_offset = builder.CreateString(category)
    message_offset = builder.CreateString(message[:8192])
    FbSessionError.SessionErrorStart(builder)
    FbSessionError.SessionErrorAddCategory(builder, category_offset)
    FbSessionError.SessionErrorAddMessage(builder, message_offset)
    payload = FbSessionError.SessionErrorEnd(builder)
    return _envelope(builder, FbPayload.Payload.SessionError, payload)


def encode_finished(
    total_events: int, elapsed_seconds: float, error: str = ""
) -> bytes:
    builder = flatbuffers.Builder(128)
    error_offset = builder.CreateString(error[:8192]) if error else 0
    FbSessionFinished.SessionFinishedStart(builder)
    FbSessionFinished.SessionFinishedAddTotalEvents(builder, total_events)
    FbSessionFinished.SessionFinishedAddElapsedSeconds(builder, elapsed_seconds)
    if error_offset:
        FbSessionFinished.SessionFinishedAddError(builder, error_offset)
    payload = FbSessionFinished.SessionFinishedEnd(builder)
    return _envelope(builder, FbPayload.Payload.SessionFinished, payload)


def encode_ready(source: int, device: DeviceInfo, sensor_clock_us: int = 0) -> bytes:
    builder = flatbuffers.Builder(256)
    name = builder.CreateString(device.name)
    serial = builder.CreateString(device.serial)
    error = builder.CreateString(device.error) if device.error else 0
    FbDevice.DeviceStart(builder)
    FbDevice.DeviceAddName(builder, name)
    FbDevice.DeviceAddSerial(builder, serial)
    FbDevice.DeviceAddWidth(builder, device.width)
    FbDevice.DeviceAddHeight(builder, device.height)
    if error:
        FbDevice.DeviceAddError(builder, error)
    device_offset = FbDevice.DeviceEnd(builder)
    FbSessionReady.SessionReadyStart(builder)
    FbSessionReady.SessionReadyAddSource(builder, source)
    FbSessionReady.SessionReadyAddDevice(builder, device_offset)
    FbSessionReady.SessionReadyAddSensorClockUs(builder, sensor_clock_us)
    payload = FbSessionReady.SessionReadyEnd(builder)
    return _envelope(builder, FbPayload.Payload.SessionReady, payload)


def encode_devices(devices: list[DeviceInfo]) -> bytes:
    builder = flatbuffers.Builder(1024)
    offsets = []
    for device in devices:
        name = builder.CreateString(device.name)
        serial = builder.CreateString(device.serial)
        error = builder.CreateString(device.error) if device.error else 0
        FbDevice.DeviceStart(builder)
        FbDevice.DeviceAddName(builder, name)
        FbDevice.DeviceAddSerial(builder, serial)
        FbDevice.DeviceAddWidth(builder, device.width)
        FbDevice.DeviceAddHeight(builder, device.height)
        if error:
            FbDevice.DeviceAddError(builder, error)
        offsets.append(FbDevice.DeviceEnd(builder))
    FbDeviceList.DeviceListStartDevicesVector(builder, len(offsets))
    for offset in reversed(offsets):
        builder.PrependUOffsetTRelative(offset)
    vector = builder.EndVector()
    FbDeviceList.DeviceListStart(builder)
    FbDeviceList.DeviceListAddDevices(builder, vector)
    payload = FbDeviceList.DeviceListEnd(builder)
    return _envelope(builder, FbPayload.Payload.DeviceList, payload)


def decode_command(packet: bytes) -> Command:
    if len(packet) < 12 or len(packet) > MAX_PACKET_BYTES:
        raise ValueError("packet length outside bounds")
    size = struct.unpack_from("<I", packet, 0)[0]
    if size != len(packet) - 4:
        raise ValueError("size-prefixed packet length mismatch")
    if not FbEnvelope.Envelope.EnvelopeBufferHasIdentifier(
        packet, 0, size_prefixed=True
    ):
        raise ValueError("invalid PCAP file identifier")
    envelope = FbEnvelope.Envelope.GetRootAs(packet, 4)
    if (
        envelope.Version() != VERSION
        or envelope.PayloadType() != FbPayload.Payload.Command
    ):
        raise ValueError("unsupported command envelope")
    payload = envelope.Payload()
    if payload is None:
        raise ValueError("missing command payload")
    command = FbCommand.Command()
    command.Init(payload.Bytes, payload.Pos)
    try:
        kind = CommandKind(command.Kind())
    except ValueError as error:
        raise ValueError("unknown command kind") from error
    path = command.Path() or ""
    if isinstance(path, bytes):
        path = path.decode("utf-8", "strict")
    accumulation = int(command.AccumulationMs())
    if accumulation > 10_000:
        raise ValueError("accumulation_ms outside protocol range")
    return Command(kind, path, accumulation)


def read_packet(stream: BinaryIO) -> bytes | None:
    prefix = stream.read(4)
    if not prefix:
        return None
    if len(prefix) != 4:
        raise ValueError("truncated size prefix")
    size = struct.unpack("<I", prefix)[0]
    if size < 8 or size > MAX_PACKET_BYTES - 4:
        raise ValueError("packet length outside bounds")
    body = bytearray()
    while len(body) < size:
        part = stream.read(size - len(body))
        if not part:
            raise ValueError("truncated packet body")
        body.extend(part)
    return prefix + body


def encode_frame(frame: object) -> bytes:
    builder = flatbuffers.Builder(len(frame.pixels) + 128)
    pixels = builder.CreateByteVector(frame.pixels)
    FbFrame.FrameStart(builder)
    FbFrame.FrameAddSequence(builder, frame.sequence)
    FbFrame.FrameAddWidth(builder, frame.width)
    FbFrame.FrameAddHeight(builder, frame.height)
    FbFrame.FrameAddSensorWidth(builder, frame.sensor_width)
    FbFrame.FrameAddSensorHeight(builder, frame.sensor_height)
    FbFrame.FrameAddSensorClockUs(builder, frame.sensor_clock_us)
    FbFrame.FrameAddPixels(builder, pixels)
    payload = FbFrame.FrameEnd(builder)
    return _envelope(builder, FbPayload.Payload.Frame, payload)


def encode_diagnostics(
    acq: AcquisitionState,
    rec: RecordingState,
    preview: PreviewState,
    visualization: VisualizationState,
) -> bytes:
    builder = flatbuffers.Builder(512)
    FbAcquisition.AcquisitionDiagnosticsStart(builder)
    FbAcquisition.AcquisitionDiagnosticsAddSensorClockUs(builder, acq.sensor_clock_us)
    FbAcquisition.AcquisitionDiagnosticsAddTotalEvents(builder, acq.total_events)
    FbAcquisition.AcquisitionDiagnosticsAddPositiveEvents(builder, acq.positive_events)
    FbAcquisition.AcquisitionDiagnosticsAddNegativeEvents(builder, acq.negative_events)
    FbAcquisition.AcquisitionDiagnosticsAddTotalRateHz(builder, acq.total_rate_hz)
    FbAcquisition.AcquisitionDiagnosticsAddPositiveRateHz(builder, acq.positive_rate_hz)
    FbAcquisition.AcquisitionDiagnosticsAddNegativeRateHz(builder, acq.negative_rate_hz)
    FbAcquisition.AcquisitionDiagnosticsAddBacklog(builder, acq.backlog)
    FbAcquisition.AcquisitionDiagnosticsAddDroppedPackets(builder, acq.dropped_packets)
    FbAcquisition.AcquisitionDiagnosticsAddDeliveryLatencyMs(
        builder, acq.delivery_latency_ms
    )
    FbAcquisition.AcquisitionDiagnosticsAddDriverStatusAvailable(
        builder, acq.driver_status_available
    )
    FbAcquisition.AcquisitionDiagnosticsAddDroppedPacketsAvailable(
        builder, acq.dropped_packets_available
    )
    acq_offset = FbAcquisition.AcquisitionDiagnosticsEnd(builder)

    path = builder.CreateString(rec.path) if rec.path else 0
    error = builder.CreateString(rec.error[:8192]) if rec.error else 0
    FbRecording.RecordingDiagnosticsStart(builder)
    FbRecording.RecordingDiagnosticsAddPhase(builder, rec.phase)
    if path:
        FbRecording.RecordingDiagnosticsAddPath(builder, path)
    FbRecording.RecordingDiagnosticsAddBytesWritten(builder, rec.bytes_written)
    FbRecording.RecordingDiagnosticsAddEventsWritten(builder, rec.events_written)
    FbRecording.RecordingDiagnosticsAddTriggersWritten(builder, rec.triggers_written)
    FbRecording.RecordingDiagnosticsAddQueueBytes(builder, rec.queue_bytes)
    FbRecording.RecordingDiagnosticsAddFinalized(builder, rec.finalized)
    if error:
        FbRecording.RecordingDiagnosticsAddError(builder, error)
    rec_offset = FbRecording.RecordingDiagnosticsEnd(builder)

    FbPreview.PreviewDiagnosticsStart(builder)
    FbPreview.PreviewDiagnosticsAddSequence(builder, preview.sequence)
    FbPreview.PreviewDiagnosticsAddFps(builder, preview.fps)
    FbPreview.PreviewDiagnosticsAddAccumulationMs(builder, preview.accumulation_ms)
    FbPreview.PreviewDiagnosticsAddPaused(builder, preview.paused)
    FbPreview.PreviewDiagnosticsAddSkippedBatches(builder, preview.skipped_batches)
    FbPreview.PreviewDiagnosticsAddProcessingMs(builder, preview.processing_ms)
    preview_offset = FbPreview.PreviewDiagnosticsEnd(builder)

    viz_error = (
        builder.CreateString(visualization.error[:8192]) if visualization.error else 0
    )
    FbVisualization.VisualizationDiagnosticsStart(builder)
    FbVisualization.VisualizationDiagnosticsAddPhase(builder, visualization.phase)
    FbVisualization.VisualizationDiagnosticsAddSampledEvents(
        builder, visualization.sampled_events
    )
    FbVisualization.VisualizationDiagnosticsAddSkippedBatches(
        builder, visualization.skipped_batches
    )
    FbVisualization.VisualizationDiagnosticsAddQueueBytes(
        builder, visualization.queue_bytes
    )
    if viz_error:
        FbVisualization.VisualizationDiagnosticsAddError(builder, viz_error)
    viz_offset = FbVisualization.VisualizationDiagnosticsEnd(builder)

    FbDiagnostics.DiagnosticsStart(builder)
    FbDiagnostics.DiagnosticsAddAcquisition(builder, acq_offset)
    FbDiagnostics.DiagnosticsAddRecording(builder, rec_offset)
    FbDiagnostics.DiagnosticsAddPreview(builder, preview_offset)
    FbDiagnostics.DiagnosticsAddVisualization(builder, viz_offset)
    payload = FbDiagnostics.DiagnosticsEnd(builder)
    return _envelope(builder, FbPayload.Payload.Diagnostics, payload)
