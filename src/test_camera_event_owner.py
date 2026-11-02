import threading
import unittest

from camera_event_owner import (
    MAX_CONFIGURATION_WAITERS,
    BoundedCompletionQueue,
    CameraCapabilityError,
    CameraEventOwner,
    ConfigurationCompletion,
    completion_outcome,
)
from configuration import RecordingState
from device_controls import (
    DeviceControls,
    NativeConfigurationStatus,
    driver_default_configuration,
)


class CameraEventOwnerTests(unittest.TestCase):
    def test_completion_queue_preserves_order_and_bounds_pending_items(self):
        completions = BoundedCompletionQueue(capacity=2)
        first = ConfigurationCompletion(11, "applied", None, None)
        second = ConfigurationCompletion(12, "superseded", None, None)

        completions.publish(first)
        completions.publish(second)

        self.assertEqual(completions._items.qsize(), 2)
        self.assertEqual(completions.take_all(), (first, second))
        self.assertEqual(completions.take_all(), ())

    def test_native_terminal_states_distinguish_register_return_from_readback(self):
        applied = ConfigurationCompletion(21, "applied", None, None)
        queued = ConfigurationCompletion(22, "queued", None, None)
        superseded = ConfigurationCompletion(23, "superseded", None, None)
        failed = ConfigurationCompletion(24, "error", "register write failed", None)
        unavailable = ConfigurationCompletion(25, None, None, None)
        cancellation_controls = DeviceControls(63)
        cancellation_request = cancellation_controls.new_request(
            8,
            driver_default_configuration(),
            RecordingState(session_generation=63),
        )
        cancelled = ConfigurationCompletion(
            26, "queued", None, cancellation_request, True
        )

        self.assertEqual(completion_outcome(applied), "applied")
        self.assertEqual(completion_outcome(queued), "queued")
        self.assertEqual(completion_outcome(superseded), "superseded")
        self.assertEqual(completion_outcome(failed), "error")
        self.assertEqual(completion_outcome(unavailable), "unavailable")
        self.assertEqual(completion_outcome(cancelled), "cancelled")
        cancelled_result = cancelled.ticket_result()
        self.assertIs(cancelled_result.status, NativeConfigurationStatus.QUEUED)
        self.assertTrue(cancelled_result.waiter_cancelled)

    def test_concrete_owner_cancels_joins_and_drains_waiter_before_repeated_stop(self):
        started = threading.Event()
        condition = threading.Condition()
        state = {"cancelled": False}

        class EventWaitHandle:
            def cancel(self):
                with condition:
                    state["cancelled"] = True
                    condition.notify_all()

            def wait(self):
                started.set()
                with condition:
                    condition.wait_for(lambda: state["cancelled"])
                return "queued", None, True

        class ReadWakeHandle:
            def cancel(self):
                return None

        class LifecycleEndpoint:
            def __init__(self):
                self.handle = EventWaitHandle()
                self.ticket = 42

            def read_cancel_handle(self):
                return ReadWakeHandle()

            def update_configuration_ticket(self, _configuration):
                return self.ticket

            def configuration_request_wait_handle(self, _ticket):
                return self.handle

        endpoint = LifecycleEndpoint()
        owner = CameraEventOwner(endpoint)
        controls = DeviceControls(83)
        request = controls.new_request(
            1,
            driver_default_configuration(),
            RecordingState(session_generation=83),
        )
        ticket = owner.update_configuration(object(), request)
        owner.start_configuration_waiter(ticket, request)
        self.assertTrue(started.wait(timeout=5))

        barrier = threading.Barrier(2)
        stop_results = []

        def stop_owner():
            barrier.wait(timeout=5)
            stop_results.append(owner.stop_waiters(timeout=5))

        stopper = threading.Thread(target=stop_owner)
        stopper.start()
        barrier.wait(timeout=5)
        stopper.join(timeout=5)
        self.assertFalse(stopper.is_alive())
        quiesced, results = stop_results[0]
        self.assertTrue(quiesced)
        self.assertEqual(len(results), 1)
        self.assertEqual(results[0].ticket, 42)
        self.assertIs(results[0].status, NativeConfigurationStatus.QUEUED)
        self.assertTrue(results[0].waiter_cancelled)
        self.assertEqual(owner.stop_waiters(timeout=0), (True, ()))
        with self.assertRaisesRegex(CameraCapabilityError, "stopping"):
            owner.update_configuration(object(), request)

    def test_waiter_capacity_is_bounded_at_owner_boundary(self):
        barrier = threading.Barrier(MAX_CONFIGURATION_WAITERS + 1)
        condition = threading.Condition()
        state = {"cancelled": False}

        class EventWaitHandle:
            def cancel(self):
                with condition:
                    state["cancelled"] = True
                    condition.notify_all()

            def wait(self):
                barrier.wait(timeout=5)
                with condition:
                    condition.wait_for(lambda: state["cancelled"])
                return "queued", None, True

        class ReadWakeHandle:
            def cancel(self):
                return None

        class LifecycleEndpoint:
            def __init__(self):
                self.next_ticket = 0

            def read_cancel_handle(self):
                return ReadWakeHandle()

            def update_configuration_ticket(self, _configuration):
                self.next_ticket += 1
                return self.next_ticket

            def configuration_request_wait_handle(self, _ticket):
                return EventWaitHandle()

        endpoint = LifecycleEndpoint()
        owner = CameraEventOwner(endpoint)
        controls = DeviceControls(84)
        request = controls.new_request(
            1,
            driver_default_configuration(),
            RecordingState(session_generation=84),
        )
        for _ in range(MAX_CONFIGURATION_WAITERS):
            ticket = owner.update_configuration(object(), request)
            owner.start_configuration_waiter(ticket, request)
        with self.assertRaisesRegex(CameraCapabilityError, "capacity is full"):
            owner.update_configuration(object(), request)
        barrier.wait(timeout=5)
        quiesced, results = owner.stop_waiters(timeout=5)
        self.assertTrue(quiesced)
        self.assertEqual(len(results), MAX_CONFIGURATION_WAITERS)
        self.assertTrue(all(result.waiter_cancelled for result in results))

    def test_ticket_result_preserves_request_identity_and_native_outcome(self):
        controls = DeviceControls(62)
        request_state = controls.new_request(
            7,
            driver_default_configuration(),
            RecordingState(session_generation=62),
        )
        result = ConfigurationCompletion(
            26, "applied", None, request_state
        ).ticket_result()

        self.assertEqual(result.session_generation, 62)
        self.assertEqual(result.request_id, 7)
        self.assertEqual(result.ticket, 26)
        self.assertIs(result.status, NativeConfigurationStatus.APPLIED)


if __name__ == "__main__":
    unittest.main()
