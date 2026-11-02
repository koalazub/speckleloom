from __future__ import annotations

import pathlib
import struct
import sys
import tempfile
import unittest
from dataclasses import replace

import numpy as np

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

from mcap.reader import make_reader

import configuration
from capture_data import EventBatch, RecordingSink, TriggerBatch
from capture_protocol import DeviceInfo
from capture_protocol import FbSource as WireSource
from capture_protocol import RecordingState as WorkerRecordingState
from capture_worker import _recording_configuration_snapshot, _start_record
from recording_configuration import (
    CONFIGURATION_STATE_ATTACHMENT,
    DEVICE_CAPABILITIES_ATTACHMENT,
    FLATBUFFERS_MEDIA_TYPE,
    MAX_RECORDING_CONFIGURATION_BYTES,
    build_recording_configuration_snapshot,
    unavailable_recording_configuration,
)
from test_configuration import FIXTURE_STATE


class RecordingConfigurationTests(unittest.TestCase):
    def test_snapshot_preserves_exact_state_shadow_readback_and_capabilities(self):
        capabilities = configuration.evk4_device_capabilities("0.18.2")
        snapshot = build_recording_configuration_snapshot(FIXTURE_STATE, capabilities)
        attachments = {
            name: (media_type, packet)
            for name, media_type, packet in snapshot.attachments
        }
        state_media_type, state_packet = attachments[CONFIGURATION_STATE_ATTACHMENT]
        capabilities_media_type, capabilities_packet = attachments[
            DEVICE_CAPABILITIES_ATTACHMENT
        ]
        self.assertEqual(state_media_type, FLATBUFFERS_MEDIA_TYPE)
        self.assertIs(type(state_packet), bytes)
        self.assertEqual(capabilities_media_type, FLATBUFFERS_MEDIA_TYPE)
        self.assertIs(type(capabilities_packet), bytes)
        recorded = configuration.decode_configuration_state(state_packet)
        recorded_capabilities = configuration.decode_device_capabilities(
            capabilities_packet
        )
        self.assertEqual(recorded, FIXTURE_STATE)
        self.assertEqual(
            configuration.encode_configuration_state(recorded), state_packet
        )
        self.assertEqual(recorded_capabilities, capabilities)
        self.assertEqual(
            dict(snapshot.metadata)["configuration_session_generation"], "41"
        )
        self.assertEqual(dict(snapshot.metadata)["configuration_request_id"], "9")
        self.assertEqual(
            dict(snapshot.metadata)["configuration_apply_status"],
            FIXTURE_STATE.apply_status.name,
        )
        self.assertEqual(
            dict(snapshot.metadata)["configuration_acknowledged_request_id"],
            str(FIXTURE_STATE.acknowledged_request_id),
        )
        self.assertEqual(
            dict(snapshot.metadata)["configuration_acknowledged_application_status"],
            "available",
        )
        self.assertEqual(
            dict(snapshot.metadata)["configuration_current_origin"],
            "APPLICATION_SHADOW",
        )
        self.assertEqual(
            dict(snapshot.metadata)["configuration_readback_mode"],
            FIXTURE_STATE.readback_mode.name,
        )
        self.assertGreater(snapshot.retained_bytes, 0)
        self.assertLessEqual(snapshot.retained_bytes, MAX_RECORDING_CONFIGURATION_BYTES)

    def test_production_start_snapshot_round_trips_nonempty_state_and_mcap_payloads(
        self,
    ):
        requested_state = replace(
            FIXTURE_STATE,
            current=FIXTURE_STATE.applied,
            current_origin=configuration.ValueOrigin.APPLICATION_SHADOW,
        )
        events = EventBatch(
            np.array([100, 101], dtype=np.uint64),
            np.array([3, 7], dtype=np.uint16),
            np.array([5, 9], dtype=np.uint16),
            np.array([True, False], dtype=np.bool_),
        )
        triggers = TriggerBatch(
            np.array([102], dtype=np.uint64),
            np.array([4], dtype=np.uint8),
            np.array([True], dtype=np.bool_),
        )
        expected_payloads = {
            "/events": events.encode(),
            "/triggers": triggers.encode(),
        }
        with tempfile.TemporaryDirectory() as temporary:
            for start_kind in ("initial", "commanded"):
                with self.subTest(start_kind=start_kind):
                    path = pathlib.Path(temporary) / f"{start_kind}.mcap"
                    starting = WorkerRecordingState(
                        phase=configuration.RecordingPhase.STARTING,
                        path=str(path),
                    )
                    snapshot = _recording_configuration_snapshot(
                        requested_state,
                        None,
                        starting,
                        requested_state.session_generation,
                        WireSource.Source.Synthetic,
                    )
                    sink = _start_record(
                        str(path),
                        DeviceInfo("Synthetic fixture", "", 32, 24),
                        "synthetic",
                        snapshot,
                    )
                    sink.submit(
                        "/events", int(events.t[-1]), expected_payloads["/events"]
                    )
                    sink.submit(
                        "/triggers", int(triggers.t[-1]), expected_payloads["/triggers"]
                    )
                    sink.finish()

                    expected_snapshot = build_recording_configuration_snapshot(
                        replace(
                            requested_state,
                            recording=replace(
                                requested_state.recording,
                                phase=configuration.RecordingPhase.STARTING,
                                output_path=str(path),
                                session_generation=requested_state.session_generation,
                            ),
                        ),
                        None,
                    )
                    with path.open("rb") as stream:
                        reader = make_reader(stream, validate_crcs=True)
                        metadata = {
                            record.name: record.metadata
                            for record in reader.iter_metadata()
                        }
                        attachments = {
                            item.name: item for item in reader.iter_attachments()
                        }
                        messages = [
                            (channel.topic, message.data)
                            for _, channel, message in reader.iter_messages()
                        ]
                        self.assertIsNotNone(reader.get_summary())

                    configuration_metadata = metadata["recording_configuration"]
                    self.assertEqual(
                        configuration_metadata["configuration_state_status"],
                        "available",
                    )
                    self.assertEqual(
                        configuration_metadata["configuration_session_generation"],
                        str(requested_state.session_generation),
                    )
                    self.assertEqual(
                        configuration_metadata["configuration_request_id"],
                        str(requested_state.request_id),
                    )
                    self.assertEqual(
                        configuration_metadata["configuration_current_origin"],
                        "APPLICATION_SHADOW",
                    )
                    self.assertEqual(
                        configuration_metadata["configuration_readback_mode"],
                        requested_state.readback_mode.name,
                    )
                    self.assertEqual(
                        configuration_metadata["configuration_acknowledged_request_id"],
                        str(requested_state.acknowledged_request_id),
                    )
                    self.assertEqual(
                        configuration_metadata["device_capabilities_status"],
                        "unavailable",
                    )
                    configuration_attachment = attachments[
                        CONFIGURATION_STATE_ATTACHMENT
                    ]
                    self.assertEqual(
                        configuration_attachment.media_type, FLATBUFFERS_MEDIA_TYPE
                    )
                    self.assertEqual(
                        configuration_attachment.data,
                        expected_snapshot.configuration_state_packet,
                    )
                    recorded = configuration.decode_configuration_state(
                        configuration_attachment.data
                    )
                    self.assertEqual(
                        configuration.encode_configuration_state(recorded),
                        expected_snapshot.configuration_state_packet,
                    )
                    self.assertEqual(
                        attachments["device.pcapmsg"].media_type,
                        FLATBUFFERS_MEDIA_TYPE,
                    )
                    self.assertNotIn(DEVICE_CAPABILITIES_ATTACHMENT, attachments)
                    self.assertCountEqual(messages, expected_payloads.items())
                    event_payload = next(
                        payload for topic, payload in messages if topic == "/events"
                    )
                    trigger_payload = next(
                        payload for topic, payload in messages if topic == "/triggers"
                    )
                    self.assertEqual(struct.unpack_from("<I", event_payload, 4)[0], 2)
                    self.assertEqual(struct.unpack_from("<I", trigger_payload, 4)[0], 1)
                    self.assertEqual(sink.events_written, 2)
                    self.assertEqual(sink.triggers_written, 1)

    def test_pending_and_failed_requests_keep_the_previous_shadow_and_no_ack(self):
        requested = replace(
            FIXTURE_STATE.requested,
            biases=replace(FIXTURE_STATE.requested.biases, pr=8),
        )
        pending = replace(
            FIXTURE_STATE,
            current=FIXTURE_STATE.applied,
            current_origin=configuration.ValueOrigin.APPLICATION_SHADOW,
            request_id=10,
            requested=requested,
            applied=None,
            applied_origin=configuration.ValueOrigin.UNKNOWN,
            apply_status=configuration.ApplyStatus.PENDING,
            readback_mode=configuration.ReadbackMode.UNAVAILABLE,
            acknowledged_request_id=0,
            error=None,
        )
        failed = replace(
            pending,
            apply_status=configuration.ApplyStatus.FAILED,
            error="configuration update failed",
        )
        with tempfile.TemporaryDirectory() as temporary:
            for state in (pending, failed):
                with self.subTest(status=state.apply_status):
                    snapshot = build_recording_configuration_snapshot(state, None)
                    attachments = {
                        name: (media_type, packet)
                        for name, media_type, packet in snapshot.attachments
                    }
                    media_type, packet = attachments[CONFIGURATION_STATE_ATTACHMENT]
                    self.assertEqual(media_type, FLATBUFFERS_MEDIA_TYPE)
                    self.assertIs(type(packet), bytes)
                    recorded = configuration.decode_configuration_state(packet)
                    self.assertEqual(recorded, state)
                    path = pathlib.Path(temporary) / f"{state.apply_status.name}.mcap"
                    sink = RecordingSink(
                        path,
                        "Synthetic fixture",
                        "",
                        32,
                        24,
                        "synthetic",
                        configuration_snapshot=snapshot,
                    )
                    sink.finish()
                    with path.open("rb") as stream:
                        reader = make_reader(stream, validate_crcs=True)
                        metadata = {
                            record.name: record.metadata
                            for record in reader.iter_metadata()
                        }
                        written_attachments = {
                            item.name: item for item in reader.iter_attachments()
                        }
                        self.assertIsNotNone(reader.get_summary())
                    written_state = configuration.decode_configuration_state(
                        written_attachments[CONFIGURATION_STATE_ATTACHMENT].data
                    )
                    self.assertEqual(written_state, state)
                    self.assertEqual(
                        metadata["recording_configuration"][
                            "configuration_apply_status"
                        ],
                        state.apply_status.name,
                    )
                    self.assertEqual(
                        metadata["recording_configuration"][
                            "configuration_acknowledged_request_id"
                        ],
                        "0",
                    )
                    self.assertEqual(
                        written_attachments[CONFIGURATION_STATE_ATTACHMENT].media_type,
                        FLATBUFFERS_MEDIA_TYPE,
                    )

    def test_absent_configuration_defaults_are_persisted_by_recording_sink(self):
        snapshot = unavailable_recording_configuration()
        self.assertIsNone(snapshot.configuration_state_packet)
        self.assertIsNone(snapshot.device_capabilities_packet)
        self.assertEqual(
            dict(snapshot.metadata)["configuration_state_status"], "unavailable"
        )
        self.assertEqual(
            dict(snapshot.metadata)["configuration_state_missing_reason"],
            "not_available_at_recording_start",
        )
        self.assertEqual(
            dict(snapshot.metadata)["device_capabilities_status"], "unavailable"
        )
        self.assertEqual(
            dict(snapshot.metadata)["device_capabilities_missing_reason"],
            "not_available_at_recording_start",
        )
        self.assertEqual(snapshot.attachments, ())
        with tempfile.TemporaryDirectory() as temporary:
            path = pathlib.Path(temporary) / "unavailable.mcap"
            sink = RecordingSink(path, "Synthetic fixture", "", 32, 24, "synthetic")
            sink.finish()
            with path.open("rb") as stream:
                reader = make_reader(stream, validate_crcs=True)
                metadata = {
                    record.name: record.metadata for record in reader.iter_metadata()
                }
                attachments = {item.name: item for item in reader.iter_attachments()}
                summary = reader.get_summary()
            self.assertIsNotNone(summary)
            self.assertEqual(
                metadata["recording_configuration"]["configuration_state_status"],
                "unavailable",
            )
            self.assertEqual(
                metadata["recording_configuration"][
                    "configuration_state_missing_reason"
                ],
                "not_available_at_recording_start",
            )
            self.assertEqual(
                metadata["recording_configuration"]["device_capabilities_status"],
                "unavailable",
            )
            self.assertEqual(
                metadata["recording_configuration"][
                    "device_capabilities_missing_reason"
                ],
                "not_available_at_recording_start",
            )
            self.assertNotIn(CONFIGURATION_STATE_ATTACHMENT, attachments)
            self.assertNotIn(DEVICE_CAPABILITIES_ATTACHMENT, attachments)
            self.assertIn("device.pcapmsg", attachments)
            self.assertIn("completion.pcapmsg", attachments)


if __name__ == "__main__":
    unittest.main()
