from __future__ import annotations

import importlib
import pathlib
import struct
import sys
import tempfile
import unittest
from dataclasses import replace

SRC = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(SRC))
sys.path.insert(0, str(SRC / "fbgen"))

wire_payload = importlib.import_module("Capture.Wire.Payload")
wire_error = importlib.import_module("Capture.Wire.SessionError")
wire_ready = importlib.import_module("Capture.Wire.SessionReady")
wire_source = importlib.import_module("Capture.Wire.Source")
evk4 = importlib.import_module("neuromorphic_drivers.generated.devices.prophesee_evk4")
capture_protocol = importlib.import_module("capture_protocol")
capture_worker = importlib.import_module("capture_worker")
configuration = importlib.import_module("configuration")
device_controls = importlib.import_module("device_controls")
control_transport = importlib.import_module("control_transport")
worker_tests = importlib.import_module("test_capture_worker")


INITIAL_REQUEST_ID = control_transport.INITIAL_CONFIGURATION_REQUEST_ID
FIRST_REQUEST_ID = control_transport.FIRST_CONFIGURATION_REQUEST_ID
ControlProtocolError = control_transport.ControlProtocolError


def _request(
    session_generation: int, request_id: int
) -> configuration.ConfigurationState:
    return configuration.ConfigurationState(
        session_generation=session_generation,
        request_id=request_id,
        requested=device_controls.driver_default_configuration(),
        apply_status=configuration.ApplyStatus.PENDING,
        recording=configuration.RecordingState(session_generation=session_generation),
    )


def _payload_type(envelope) -> int:
    return envelope.PayloadType()


def _error_fields(envelope) -> tuple[str, str]:
    raw = envelope.Payload()
    table = wire_error.SessionError()
    table.Init(raw.Bytes, raw.Pos)
    category = table.Category()
    message = table.Message()
    return (
        category.decode("utf-8") if category else "",
        message.decode("utf-8") if message else "",
    )


class ControlTransportTests(unittest.TestCase):
    def test_initial_state_and_actual_driver_serialization_preserve_provenance(self):
        generation = 912345678
        state = control_transport.initial_configuration_state(
            session_generation=generation,
            transport=configuration.TransportOptions(),
            visualization=configuration.VisualizationSettings(),
            recording=configuration.RecordingState(),
        )
        self.assertEqual(state.request_id, INITIAL_REQUEST_ID)
        self.assertEqual(state.apply_status, configuration.ApplyStatus.NOT_REQUESTED)
        self.assertEqual(state.acknowledged_request_id, 0)
        self.assertIsNone(state.current)
        self.assertIsNone(state.applied)
        self.assertEqual(state.current_origin, configuration.ValueOrigin.UNKNOWN)
        self.assertEqual(state.applied_origin, configuration.ValueOrigin.UNKNOWN)
        self.assertEqual(state.readback_mode, configuration.ReadbackMode.UNAVAILABLE)
        self.assertEqual(state.recording.session_generation, generation)
        state_packet = configuration.encode_configuration_state(state)
        self.assertEqual(configuration.decode_configuration_state(state_packet), state)

        controls = device_controls.DeviceControls(generation)
        capabilities = configuration.decode_device_capabilities(
            controls.capabilities_packet()
        )
        first_bias = capabilities.attributes[0]
        self.assertEqual(first_bias.field_path, "biases.pr")
        self.assertEqual(
            first_bias.bounds.knowledge,
            configuration.FbConstraintKnowledge.ConstraintKnowledge.Unknown,
        )
        self.assertEqual(
            first_bias.default_provenance,
            configuration.FbDefaultProvenance.DefaultProvenance.DriverFactory,
        )
        self.assertEqual(
            capabilities.readback_mode,
            configuration.FbReadbackMode.ReadbackMode.Unavailable,
        )

        driver_configuration = device_controls.to_driver_configuration(
            device_controls.driver_default_configuration()
        )
        self.assertIs(type(driver_configuration), evk4.Configuration)
        self.assertTrue(driver_configuration.serialize())

    def test_control_adapter_and_order_validation(self):
        command_packet = capture_protocol.encode_command(
            capture_protocol.Command(capture_protocol.CommandKind.PAUSE_PREVIEW)
        )
        self.assertIsInstance(
            control_transport.decode_control_message(command_packet),
            capture_protocol.Command,
        )
        request = _request(17, FIRST_REQUEST_ID)
        state_packet = configuration.encode_configuration_state(request)
        self.assertEqual(
            control_transport.decode_control_message(state_packet), request
        )

        with self.assertRaises(ControlProtocolError):
            malformed = struct.pack("<I", 8) + b"BAD!xxxx"
            control_transport.decode_control_message(malformed)
        with self.assertRaisesRegex(ControlProtocolError, "unexpected control payload"):
            control_transport.decode_control_message(
                device_controls.DeviceControls(17).capabilities_packet()
            )
        with self.assertRaisesRegex(
            ControlProtocolError, "session generation mismatch"
        ):
            control_transport.validate_control_request(
                _request(18, FIRST_REQUEST_ID),
                session_generation=17,
                last_request_id=INITIAL_REQUEST_ID,
            )
        with self.assertRaisesRegex(ControlProtocolError, "request id must increase"):
            control_transport.validate_control_request(
                _request(17, INITIAL_REQUEST_ID),
                session_generation=17,
                last_request_id=INITIAL_REQUEST_ID,
            )

    def test_binary_worker_rejects_malformed_stale_and_non_camera_controls(self):
        with tempfile.TemporaryDirectory() as temporary:
            child = worker_tests.run_worker(
                "synthetic",
                "--duration",
                "15",
                "--width",
                "16",
                "--height",
                "12",
                "--preview-fps",
                "1",
                cwd=pathlib.Path(temporary),
            )
            reader = worker_tests.WorkerPacketReader(child)
            try:
                ready = reader.wait_for(
                    lambda packet: (
                        packet.PayloadType() == wire_payload.Payload.SessionReady
                    )
                )
                raw = ready.Payload()
                session = wire_ready.SessionReady()
                session.Init(raw.Bytes, raw.Pos)
                self.assertEqual(session.Source(), wire_source.Source.Synthetic)

                initial_packet = reader.wait_for(
                    lambda packet: (
                        packet.PayloadType() == wire_payload.Payload.ConfigurationState
                    )
                )
                initial = configuration.decode_configuration_state(
                    initial_packet._tab.Bytes
                )
                self.assertEqual(
                    initial.apply_status, configuration.ApplyStatus.NOT_REQUESTED
                )
                self.assertIsNone(initial.current)
                self.assertIsNone(initial.applied)
                self.assertEqual(
                    initial.readback_mode, configuration.ReadbackMode.UNAVAILABLE
                )
                self.assertEqual(initial.acknowledged_request_id, 0)

                invalid_packets = (
                    (
                        struct.pack("<I", 8) + b"BAD!xxxx",
                        "control",
                        "invalid PCAP file identifier",
                    ),
                    (
                        configuration.encode_configuration_state(
                            _request(initial.session_generation + 1, FIRST_REQUEST_ID)
                        ),
                        "configuration",
                        "session generation mismatch",
                    ),
                    (
                        device_controls.DeviceControls(
                            initial.session_generation
                        ).capabilities_packet(),
                        "control",
                        "unexpected control payload type",
                    ),
                )
                for packet, expected_category, expected_message in invalid_packets:
                    self.assertLessEqual(len(packet), capture_protocol.MAX_PACKET_BYTES)
                    child.stdin.write(packet)
                    child.stdin.flush()
                    envelope = reader.wait_for(
                        lambda result: (
                            result.PayloadType() == wire_payload.Payload.SessionError
                            and expected_message in _error_fields(result)[1]
                        )
                    )
                    category, message = _error_fields(envelope)
                    self.assertEqual(category, expected_category)
                    self.assertIn(expected_message, message)

                sensor_request = replace(
                    initial,
                    request_id=FIRST_REQUEST_ID,
                    apply_status=configuration.ApplyStatus.PENDING,
                    requested=replace(
                        initial.requested,
                        enable_output=not initial.requested.enable_output,
                    ),
                )
                sensor_packet = configuration.encode_configuration_state(sensor_request)
                self.assertLessEqual(
                    len(sensor_packet), capture_protocol.MAX_PACKET_BYTES
                )
                child.stdin.write(sensor_packet)
                child.stdin.flush()
                sensor_error = reader.wait_for(
                    lambda packet: (
                        packet.PayloadType() == wire_payload.Payload.SessionError
                        and "sensor configuration is unavailable"
                        in _error_fields(packet)[1]
                    )
                )
                self.assertEqual(_error_fields(sensor_error)[0], "configuration")
                unsafe_display_request = replace(
                    sensor_request,
                    visualization=replace(
                        initial.visualization,
                        accumulation_ms=initial.visualization.accumulation_ms + 1,
                    ),
                )
                child.stdin.write(
                    configuration.encode_configuration_state(unsafe_display_request)
                )
                child.stdin.flush()
                rejected_packet = reader.wait_for(
                    lambda packet: (
                        packet.PayloadType() == wire_payload.Payload.ConfigurationState
                        and configuration.decode_configuration_state(
                            packet._tab.Bytes
                        ).request_id
                        == sensor_request.request_id
                    )
                )
                rejected = configuration.decode_configuration_state(
                    rejected_packet._tab.Bytes
                )
                self.assertEqual(
                    rejected.apply_status, configuration.ApplyStatus.REJECTED
                )
                self.assertEqual(
                    rejected.session_generation, initial.session_generation
                )
                self.assertEqual(rejected.acknowledged_request_id, 0)
                self.assertEqual(rejected.visualization, initial.visualization)
                self.assertEqual(rejected.transport, initial.transport)
                self.assertIsNone(rejected.current)
                self.assertIsNone(rejected.applied)
                self.assertEqual(
                    rejected.readback_mode, configuration.ReadbackMode.UNAVAILABLE
                )
                self.assertIn("cannot change sensor", rejected.error)
                worker_tests.send_command(
                    child, capture_protocol.CommandKind.RESUME_PREVIEW
                )
                reader.wait_for(
                    lambda packet: packet.PayloadType() == wire_payload.Payload.Frame
                )

                worker_tests.send_command(child, capture_protocol.CommandKind.SHUTDOWN)
                _, stderr = worker_tests.finish_worker(child, reader=reader)
                output_types = [_payload_type(packet) for packet in reader.packets]
                self.assertEqual(child.returncode, 0, stderr.decode("utf-8", "replace"))
                self.assertNotIn(wire_payload.Payload.DeviceCapabilities, output_types)
                self.assertEqual(
                    output_types.count(wire_payload.Payload.SessionError),
                    len(invalid_packets) + 1,
                )
                self.assertEqual(
                    output_types.count(wire_payload.Payload.ConfigurationState), 2
                )
                self.assertEqual(
                    output_types.count(wire_payload.Payload.SessionFinished), 1
                )
                self.assertFalse(pathlib.Path(temporary, "capture.mcap").exists())
            finally:
                if child.poll() is None:
                    worker_tests.stop_worker(child)


if __name__ == "__main__":
    unittest.main()
