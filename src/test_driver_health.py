from __future__ import annotations

import unittest

from neuromorphic_drivers.status import RingStatus, Status

import capture_protocol as protocol
from capture_worker import _driver_health


class DriverHealthTests(unittest.TestCase):
    def _round_trip_health(self, health):
        acquisition = protocol.AcquisitionState(
            backlog=health[0],
            dropped_packets=health[1],
            delivery_latency_ms=health[2],
            driver_status_available=health[3],
            dropped_packets_available=health[4],
        )
        packet = protocol.encode_diagnostics(
            acquisition,
            protocol.RecordingState(),
            protocol.PreviewState(),
            protocol.VisualizationState(),
        )
        envelope = protocol.FbEnvelope.Envelope.GetRootAs(packet, 4)
        payload = envelope.Payload()
        diagnostics = protocol.FbDiagnostics.Diagnostics()
        diagnostics.Init(payload.Bytes, payload.Pos)
        return diagnostics.Acquisition()

    def test_nested_sdk_ring_and_delay_are_used(self):
        ring = RingStatus(
            system_time=100.0,
            backlog=7,
            raw_packets=12,
            clutch_engaged=False,
            current_t=500,
            dropped_packets=3,
        )
        self.assertEqual(
            _driver_health(Status(100.125, ring)), (7, 3, 125.0, True, True)
        )

    def test_sdk_timeout_status_is_unavailable(self):
        self.assertEqual(_driver_health(Status(100.0, None)), (0, 0, 0.0, False, False))

    def test_absent_status_is_unavailable(self):
        self.assertEqual(_driver_health(None), (0, 0, 0.0, False, False))

    def test_real_zero_health_remains_available(self):
        ring = RingStatus(100.0, 0, 1, False, 500, 0)
        self.assertEqual(_driver_health(Status(100.0, ring)), (0, 0, 0.0, True, True))

    def test_missing_drop_count_preserves_backlog_and_latency(self):
        ring = RingStatus(100.0, 7, 12, False, 500, None)
        health = _driver_health(Status(100.125, ring))
        self.assertEqual(health, (7, 0, 125.0, True, False))
        encoded_acquisition = self._round_trip_health(health)
        self.assertTrue(encoded_acquisition.DriverStatusAvailable())
        self.assertEqual(encoded_acquisition.Backlog(), 7)
        self.assertEqual(encoded_acquisition.DeliveryLatencyMs(), 125.0)
        self.assertFalse(encoded_acquisition.DroppedPacketsAvailable())
        self.assertEqual(encoded_acquisition.DroppedPackets(), 0)

    def test_measured_zero_drop_count_is_available(self):
        ring = RingStatus(100.0, 7, 12, False, 500, 0)
        health = _driver_health(Status(100.125, ring))
        self.assertEqual(health, (7, 0, 125.0, True, True))
        encoded_acquisition = self._round_trip_health(health)
        self.assertTrue(encoded_acquisition.DroppedPacketsAvailable())
        self.assertEqual(encoded_acquisition.DroppedPackets(), 0)
