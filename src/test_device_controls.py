from __future__ import annotations

import json
import tempfile
import threading
import unittest
from dataclasses import replace
from pathlib import Path

from neuromorphic_drivers.generated.devices import prophesee_evk4 as evk4

import configuration as contract
from camera_event_owner import CameraEventOwner
from configuration import (
    BIAS_FIELDS,
    ApplyStatus,
    Clock,
    ConfigurationError,
    RateLimiter,
    ReadbackMode,
    RecordingPhase,
    RecordingState,
    RingConfiguration,
    TransportOptions,
    ValueOrigin,
    decode_configuration_state,
    decode_device_capabilities,
)
from device_controls import (
    AUTO_TUNING_ENABLED,
    ApplyOwnership,
    ConfigurationStateDeliveryFailure,
    ConfigurationTicketResult,
    DeviceControls,
    NativeConfigurationStatus,
    PresetStore,
    capability_packet,
    deliver_configuration_state,
    driver_default_configuration,
    driver_version,
    from_driver_configuration,
    inspect_builtin_presets,
    normalize_reported_bias_bounds,
    state_packet,
    to_driver_configuration,
    transport_reopen_changes,
)


class DeviceControlsTests(unittest.TestCase):
    def test_driver_defaults_and_conversion_use_installed_configuration(self) -> None:
        defaults = driver_default_configuration()
        actual_default = evk4.Configuration()
        self.assertEqual(from_driver_configuration(actual_default), defaults)
        self.assertEqual(
            to_driver_configuration(defaults).serialize(), actual_default.serialize()
        )
        self.assertEqual(evk4.Configuration.type(), "prophesee_evk4")
        self.assertEqual(driver_version(), "0.18.2+pcap.n51.15.3")
        self.assertTrue(actual_default.serialize())

    def test_typed_values_round_trip_through_real_driver_serializer(self) -> None:
        defaults = driver_default_configuration()
        desired = replace(
            defaults,
            biases=replace(defaults.biases, diff_on=-12, unknown_2=17),
            x_mask=(1,) + defaults.x_mask[1:],
            y_mask=(2,) + defaults.y_mask[1:],
            pixel_mask=(4,) + defaults.pixel_mask[1:],
            mask_intersection_only=True,
            enable_external_trigger=False,
            clock=Clock.EXTERNAL,
            rate_limiter=RateLimiter(200, (1 << 32) - 1),
            enable_output=False,
        )
        driver_configuration = to_driver_configuration(desired)
        expected_driver_configuration = evk4.Configuration(
            biases=evk4.Biases(
                **{name: getattr(desired.biases, name) for name in BIAS_FIELDS}
            ),
            x_mask=desired.x_mask,
            y_mask=desired.y_mask,
            pixel_mask=desired.pixel_mask,
            mask_intersection_only=desired.mask_intersection_only,
            enable_external_trigger=desired.enable_external_trigger,
            clock=evk4.Clock.EXTERNAL,
            rate_limiter=evk4.RateLimiter(200, (1 << 32) - 1),
            enable_output=desired.enable_output,
        )
        self.assertEqual(
            driver_configuration.serialize(), expected_driver_configuration.serialize()
        )
        self.assertEqual(from_driver_configuration(driver_configuration), desired)

    def test_driver_reported_bounds_are_normalized_without_probing(self) -> None:
        bounds = evk4.BiasesBounds(**{name: evk4.Bounds(-5, 5) for name in BIAS_FIELDS})
        normalized = normalize_reported_bias_bounds(bounds)
        self.assertEqual(normalized["pr"], (-5, 5))
        self.assertEqual(len(normalized), 13)

    def test_capabilities_preserve_unknown_bounds_and_change_modes(self) -> None:
        capabilities = decode_device_capabilities(capability_packet())
        self.assertEqual(
            capabilities.readback_mode,
            contract.FbReadbackMode.ReadbackMode.Unavailable,
        )
        self.assertEqual(
            tuple(item.id for item in capabilities.attributes), tuple(range(1, 44))
        )
        for item in capabilities.attributes[:13]:
            self.assertEqual(
                item.bounds.knowledge,
                contract.FbConstraintKnowledge.ConstraintKnowledge.Unknown,
            )
            self.assertIsNone(item.bounds.minimum)
            self.assertIsNone(item.bounds.maximum)
            self.assertTrue(item.writable)
        for item in capabilities.attributes[21:29]:
            self.assertEqual(
                item.change_mode, contract.FbChangeMode.ChangeMode.ReopenRequired
            )
        self.assertFalse(capabilities.attributes[29].writable)
        self.assertEqual(
            dict(capabilities.features)[contract.FbFeatureId.FeatureId.NoiseFilter],
            contract.FbFeatureSupport.FeatureSupport.NotImplemented,
        )
        self.assertEqual(
            dict(capabilities.features)[contract.FbFeatureId.FeatureId.AutoExposure],
            contract.FbFeatureSupport.FeatureSupport.NotDeviceFeature,
        )
        self.assertFalse(AUTO_TUNING_ENABLED)

    def test_reported_bounds_are_advertised_with_device_provenance(self) -> None:
        bounds = {
            name: (-10, 10)
            for name in (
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
        }
        capabilities = decode_device_capabilities(capability_packet(bounds))
        first = capabilities.attributes[0]
        self.assertEqual(
            first.bounds.knowledge,
            contract.FbConstraintKnowledge.ConstraintKnowledge.Known,
        )
        self.assertEqual((first.bounds.minimum, first.bounds.maximum), (-10, 10))

    def test_contract_validation_rejects_wrong_types_and_bounds(self) -> None:
        defaults = driver_default_configuration()
        with self.assertRaises(ConfigurationError):
            to_driver_configuration(
                replace(defaults, biases=replace(defaults.biases, pr=True))
            )
        with self.assertRaises(ConfigurationError):
            to_driver_configuration(replace(defaults, x_mask=(0,)))
        with self.assertRaises(ConfigurationError):
            to_driver_configuration(
                replace(defaults, biases=replace(defaults.biases, pr=11)),
                bias_bounds={"pr": (-10, 10)},
            )
        with self.assertRaises(ConfigurationError):
            to_driver_configuration(replace(defaults, rate_limiter=RateLimiter(201, 1)))

    def test_reopen_fields_are_reported_separately(self) -> None:
        current = TransportOptions()
        requested = replace(current, ring=RingConfiguration(buffer_length=262144))
        self.assertEqual(
            transport_reopen_changes(current, requested), ("ring.buffer_length",)
        )

    def test_pending_state_is_typed_and_not_acknowledged(self) -> None:
        initial = driver_default_configuration()
        desired = replace(initial, enable_output=False)
        controls = DeviceControls(7, initial_application_shadow=initial)
        request = controls.new_request(1, desired, RecordingState(session_generation=7))
        pending = controls.submit_request(request, RecordingState(session_generation=7))
        decoded = decode_configuration_state(
            state_packet(pending), expected_generation=7
        )
        self.assertEqual(decoded.apply_status, ApplyStatus.PENDING)
        self.assertEqual(decoded.acknowledged_request_id, 0)
        self.assertEqual(decoded.applied, None)
        self.assertEqual(decoded.current, initial)
        self.assertEqual(decoded.current_origin, ValueOrigin.APPLICATION_SHADOW)
        self.assertEqual(decoded.readback_mode, ReadbackMode.UNAVAILABLE)
        self.assertTrue(controls.pending)

    def test_unknown_bias_bounds_reject_change_and_preserve_shadow(self) -> None:
        initial = driver_default_configuration()
        desired = replace(initial, biases=replace(initial.biases, pr=1))
        controls = DeviceControls(3, initial_application_shadow=initial)
        rejected = controls.submit_request(
            controls.new_request(1, desired, RecordingState(session_generation=3)),
            RecordingState(session_generation=3),
        )
        self.assertEqual(rejected.apply_status, ApplyStatus.REJECTED)
        self.assertIn("bounds are unknown", rejected.error)
        self.assertEqual(rejected.current, initial)
        self.assertIsNone(rejected.applied)
        self.assertFalse(controls.pending)

    def test_trial_lock_rejects_sensor_change_without_losing_prior_values(self) -> None:
        initial = driver_default_configuration()
        controls = DeviceControls(5, initial_application_shadow=initial)
        desired = replace(initial, enable_output=False)
        recording = RecordingState(phase=RecordingPhase.RECORDING, session_generation=5)
        rejected = controls.submit_request(
            controls.new_request(1, desired, recording), recording
        )
        self.assertEqual(rejected.apply_status, ApplyStatus.REJECTED)
        self.assertIn("frozen", rejected.error)
        self.assertEqual(rejected.current, initial)
        self.assertIsNone(rejected.applied)
        self.assertFalse(controls.pending)

    def test_failed_recording_phase_rejects_typed_sensor_request_and_preserves_shadow(
        self,
    ) -> None:
        initial = driver_default_configuration()
        controls = DeviceControls(6, initial_application_shadow=initial)
        desired = replace(initial, enable_output=False)
        recording = RecordingState(phase=RecordingPhase.FAILED, session_generation=6)
        request = controls.new_request(1, desired, recording)

        rejected = controls.submit_request(request, recording)

        self.assertEqual(rejected.apply_status, ApplyStatus.REJECTED)
        self.assertIn("frozen", rejected.error)
        self.assertEqual(rejected.requested, desired)
        self.assertEqual(rejected.current, initial)
        self.assertIsNone(rejected.applied)
        self.assertEqual(rejected.acknowledged_request_id, 0)
        self.assertEqual(controls.state, rejected)
        self.assertFalse(controls.pending)

    def test_failed_recording_state_builder_preserves_prior_acknowledged_shadow(
        self,
    ) -> None:
        initial = driver_default_configuration()
        controls = DeviceControls(16, initial_application_shadow=initial)
        idle = RecordingState(session_generation=16)
        prior_ack = controls._make_state(
            controls.new_request(1, initial, idle),
            idle,
            ApplyStatus.APPLIED_UNVERIFIED,
            acknowledged_request_id=1,
            current=initial,
            applied=initial,
        )
        desired = replace(initial, enable_output=False)
        failed_recording = RecordingState(
            phase=RecordingPhase.FAILED, session_generation=16
        )

        rejected = controls._make_state(
            controls.new_request(2, desired, failed_recording),
            failed_recording,
            ApplyStatus.REJECTED,
            error="sensor configuration is frozen after recording failure",
            current=prior_ack.current,
            applied=prior_ack.applied,
        )

        self.assertEqual(rejected.apply_status, ApplyStatus.REJECTED)
        self.assertEqual(rejected.current, prior_ack.current)
        self.assertEqual(rejected.applied, prior_ack.applied)
        self.assertEqual(rejected.current_origin, ValueOrigin.APPLICATION_SHADOW)
        self.assertEqual(rejected.applied_origin, ValueOrigin.APPLICATION_SHADOW)
        self.assertEqual(rejected.acknowledged_request_id, 0)

    def test_apply_ownership_serializes_real_request_leases_across_threads(
        self,
    ) -> None:
        controls = DeviceControls(17)
        recording = RecordingState(session_generation=17)
        request = controls.new_request(1, driver_default_configuration(), recording)
        ownership = ApplyOwnership()
        start = threading.Barrier(3)
        owner_ready = threading.Event()
        contender_finished = threading.Event()
        release_owner = threading.Event()
        results: list[bool] = []
        results_lock = threading.Lock()

        def contend() -> None:
            start.wait(timeout=5)
            lease = ownership.try_acquire(request)
            with results_lock:
                results.append(lease is not None)
            if lease is None:
                contender_finished.set()
                return
            owner_ready.set()
            try:
                release_owner.wait(timeout=5)
            finally:
                lease.release()

        callers = (threading.Thread(target=contend), threading.Thread(target=contend))
        for caller in callers:
            caller.start()
        start.wait(timeout=5)
        try:
            self.assertTrue(owner_ready.wait(timeout=5))
            self.assertTrue(contender_finished.wait(timeout=5))
        finally:
            release_owner.set()
            for caller in callers:
                caller.join(timeout=5)

        self.assertTrue(all(not caller.is_alive() for caller in callers))
        self.assertCountEqual(results, (True, False))
        next_lease = ownership.try_acquire(request)
        self.assertIsNotNone(next_lease)
        self.assertTrue(next_lease.matches(17, 1))
        self.assertFalse(next_lease.matches(18, 1))
        next_lease.release()

    def test_ticket_enqueue_stays_pending_until_matching_applied_completion(
        self,
    ) -> None:
        initial = driver_default_configuration()
        desired = replace(initial, enable_output=False)
        controls = DeviceControls(32, initial_application_shadow=initial)
        recording = RecordingState(session_generation=32)
        controls.submit_request(controls.new_request(1, desired, recording), recording)
        submission = controls.submit_pending_ticket(
            lambda configuration, state: 731,
            recording,
            start_waiter=lambda ticket, state: None,
        )

        self.assertEqual(submission.ticket, 731)
        self.assertEqual(controls.state.apply_status, ApplyStatus.SUBMITTED)
        self.assertEqual(controls.state.acknowledged_request_id, 0)
        self.assertEqual(controls.state.current, initial)
        self.assertIsNone(controls.state.applied)
        self.assertTrue(controls.pending)

        queued = controls.reconcile_ticket_completion(
            ConfigurationTicketResult(32, 1, 731, NativeConfigurationStatus.QUEUED),
            recording,
        )
        self.assertEqual(queued.apply_status, ApplyStatus.SUBMITTED)
        self.assertEqual(controls._shadow, initial)
        self.assertTrue(controls.pending)
        with self.assertRaisesRegex(ConfigurationError, "already being applied"):
            controls._claim_pending_apply()

        applied = controls.reconcile_ticket_completion(
            ConfigurationTicketResult(32, 1, 731, NativeConfigurationStatus.APPLIED),
            recording,
        )
        self.assertEqual(applied.apply_status, ApplyStatus.APPLIED_UNVERIFIED)
        self.assertEqual(applied.acknowledged_request_id, 1)
        self.assertEqual(applied.current, desired)
        self.assertEqual(controls._shadow, desired)
        self.assertFalse(controls.pending)
        duplicate = controls.reconcile_ticket_completion(
            ConfigurationTicketResult(32, 1, 731, NativeConfigurationStatus.APPLIED),
            recording,
        )
        self.assertIsNone(duplicate)
        self.assertEqual(controls.state, applied)
        self.assertEqual(controls._shadow, desired)

    def test_ticket_failures_close_and_unknown_preserve_shadow_and_release_lease(
        self,
    ) -> None:
        statuses = (
            NativeConfigurationStatus.SUPERSEDED,
            NativeConfigurationStatus.ERROR,
            NativeConfigurationStatus.CLOSED,
            NativeConfigurationStatus.UNKNOWN,
        )
        for generation, status in enumerate(statuses, start=40):
            with self.subTest(status=status):
                initial = driver_default_configuration()
                desired = replace(initial, enable_output=False)
                controls = DeviceControls(
                    generation, initial_application_shadow=initial
                )
                recording = RecordingState(session_generation=generation)
                controls.submit_request(
                    controls.new_request(1, desired, recording), recording
                )
                submission = controls.submit_pending_ticket(
                    lambda configuration, state: generation + 1000,
                    recording,
                    start_waiter=lambda ticket, state: None,
                )
                failed = controls.reconcile_ticket_completion(
                    ConfigurationTicketResult(
                        generation,
                        1,
                        submission.ticket,
                        status,
                        "terminal failure",
                    ),
                    recording,
                )
                self.assertEqual(failed.apply_status, ApplyStatus.FAILED)
                self.assertEqual(failed.current, initial)
                self.assertIsNone(failed.applied)
                self.assertEqual(failed.acknowledged_request_id, 0)
                self.assertEqual(controls._shadow, initial)
                self.assertFalse(controls.pending)
                controls.submit_request(
                    controls.new_request(2, initial, recording), recording
                )
                self.assertTrue(controls.pending)
                next_pending, _, next_lease = controls._claim_pending_apply()
                self.assertEqual(next_pending.request_id, 2)
                next_lease.release()

    def test_close_pending_ticket_preserves_shadow_and_releases_lease(self) -> None:
        initial = driver_default_configuration()
        desired = replace(initial, enable_output=False)
        controls = DeviceControls(54, initial_application_shadow=initial)
        recording = RecordingState(session_generation=54)
        controls.submit_request(controls.new_request(1, desired, recording), recording)
        controls.submit_pending_ticket(
            lambda configuration, state: 9054,
            recording,
            start_waiter=lambda ticket, state: None,
        )

        closed = controls.close_pending_ticket(recording)

        self.assertEqual(closed.apply_status, ApplyStatus.FAILED)
        self.assertEqual(closed.current, initial)
        self.assertIsNone(closed.applied)
        self.assertEqual(closed.acknowledged_request_id, 0)
        self.assertEqual(controls._shadow, initial)
        self.assertFalse(controls.pending)
        self.assertIsNone(
            controls.reconcile_ticket_completion(
                ConfigurationTicketResult(
                    54, 1, 9054, NativeConfigurationStatus.APPLIED
                ),
                recording,
            )
        )
        controls.submit_request(controls.new_request(2, initial, recording), recording)
        next_pending, _, next_lease = controls._claim_pending_apply()
        self.assertEqual(next_pending.request_id, 2)
        next_lease.release()

    def test_stale_ticket_completions_do_not_mutate_inflight_request(self) -> None:
        initial = driver_default_configuration()
        desired = replace(initial, enable_output=False)
        controls = DeviceControls(52, initial_application_shadow=initial)
        recording = RecordingState(session_generation=52)
        controls.submit_request(controls.new_request(1, desired, recording), recording)
        controls.submit_pending_ticket(
            lambda configuration, state: 9001,
            recording,
            start_waiter=lambda ticket, state: None,
        )
        before = controls.state

        stale = controls.reconcile_ticket_completion(
            ConfigurationTicketResult(51, 1, 9001, NativeConfigurationStatus.APPLIED),
            recording,
        )
        wrong_ticket = controls.reconcile_ticket_completion(
            ConfigurationTicketResult(52, 1, 9002, NativeConfigurationStatus.APPLIED),
            recording,
        )

        self.assertIsNone(stale)
        self.assertIsNone(wrong_ticket)
        self.assertEqual(controls.state, before)
        self.assertEqual(controls._shadow, initial)
        self.assertTrue(controls.pending)
        with self.assertRaisesRegex(ConfigurationError, "already being applied"):
            controls._claim_pending_apply()

    def test_terminal_completion_is_reconciled_after_ticket_registration(self) -> None:
        initial = driver_default_configuration()
        desired = replace(initial, enable_output=False)
        recording = RecordingState(session_generation=53)
        controls = DeviceControls(53, initial_application_shadow=initial)
        controls.submit_request(controls.new_request(1, desired, recording), recording)
        read_woken = threading.Event()
        wait_started = threading.Event()
        allow_terminal = threading.Event()
        consumer_ready = threading.Barrier(2)
        reconciled = []
        consumer_errors = []

        class ReadCancelHandle:
            def cancel(self) -> None:
                read_woken.set()

        class TicketBindingModel:
            def read_cancel_handle(self) -> ReadCancelHandle:
                return ReadCancelHandle()

            def update_configuration_ticket(self, configuration) -> int:
                self.asserted_payload = (
                    configuration.type(),
                    configuration.serialize(),
                )
                return 9053

            def configuration_request_wait_handle(self, ticket: int):
                class WaitHandle:
                    def cancel(self) -> None:
                        allow_terminal.set()

                    def wait(self) -> tuple[str, None, bool]:
                        if controls._ticketed_submission is None:
                            raise AssertionError(
                                "service has not registered the ticket"
                            )
                        wait_started.set()
                        if not allow_terminal.wait(timeout=5):
                            raise TimeoutError("terminal release gate expired")
                        return "applied", None, False

                return WaitHandle()

        binding = TicketBindingModel()
        owner = CameraEventOwner(binding)

        def consume_terminal_result() -> None:
            try:
                consumer_ready.wait(timeout=5)
                if not read_woken.wait(timeout=5):
                    raise TimeoutError("ticket completion did not wake the read")
                for result in owner.take_ticket_results():
                    reconciled.append(
                        controls.reconcile_ticket_completion(result, recording)
                    )
            except BaseException as error:
                consumer_errors.append(error)

        consumer = threading.Thread(target=consume_terminal_result)
        consumer.start()

        def start_after_registration(ticket: int, state) -> None:
            owner.start_configuration_waiter(ticket, state)
            if not wait_started.wait(timeout=5):
                raise TimeoutError("native waiter did not start")
            consumer_ready.wait(timeout=5)
            allow_terminal.set()
            if not read_woken.wait(timeout=5):
                raise TimeoutError("terminal result was not published")

        submission = controls.submit_pending_ticket(
            owner.update_configuration,
            recording,
            start_waiter=start_after_registration,
        )
        consumer.join(timeout=5)

        self.assertFalse(consumer.is_alive())
        self.assertEqual(consumer_errors, [])
        self.assertEqual(submission.ticket, 9053)
        self.assertEqual(binding.asserted_payload[0], evk4.Configuration.type())
        self.assertTrue(binding.asserted_payload[1])
        self.assertEqual(len(reconciled), 1)
        self.assertEqual(reconciled[0].apply_status, ApplyStatus.APPLIED_UNVERIFIED)
        self.assertEqual(reconciled[0].acknowledged_request_id, 1)
        self.assertEqual(controls._shadow, desired)
        self.assertFalse(controls.pending)

    def test_device_controls_owns_instance_scoped_pending_apply_leases(self) -> None:
        initial = driver_default_configuration()
        first_recording = RecordingState(session_generation=20)
        second_recording = RecordingState(session_generation=21)
        first = DeviceControls(20, initial_application_shadow=initial)
        second = DeviceControls(21, initial_application_shadow=initial)
        first_requested = replace(initial, enable_output=False)
        second_requested = replace(initial, enable_output=False)
        first.submit_request(
            first.new_request(1, first_requested, first_recording), first_recording
        )
        second.submit_request(
            second.new_request(1, second_requested, second_recording), second_recording
        )

        first_pending, first_driver_configuration, first_lease = (
            first._claim_pending_apply()
        )
        second_pending, second_driver_configuration, second_lease = (
            second._claim_pending_apply()
        )
        self.assertEqual(first_pending.request_id, 1)
        self.assertEqual(second_pending.request_id, 1)
        self.assertEqual(
            first_driver_configuration, to_driver_configuration(first_requested)
        )
        self.assertEqual(
            second_driver_configuration, to_driver_configuration(second_requested)
        )
        self.assertTrue(first_lease.matches(20, 1))
        self.assertTrue(second_lease.matches(21, 1))

        duplicate_outcomes: list[BaseException | None] = []

        def contend_for_first_instance() -> None:
            try:
                duplicate = first._claim_pending_apply()
            except ConfigurationError as error:
                duplicate_outcomes.append(error)
            else:
                duplicate[2].release()
                duplicate_outcomes.append(None)

        contender = threading.Thread(target=contend_for_first_instance)
        try:
            contender.start()
            contender.join(timeout=5)
            self.assertFalse(contender.is_alive())
            self.assertEqual(len(duplicate_outcomes), 1)
            self.assertIsInstance(duplicate_outcomes[0], ConfigurationError)
            self.assertRegex(str(duplicate_outcomes[0]), "already being applied")

            with self.assertRaisesRegex(RuntimeError, "lease cleanup check"):
                with first_lease:
                    raise RuntimeError("lease cleanup check")
            replacement_pending, _, replacement_lease = first._claim_pending_apply()
            self.assertIs(replacement_pending, first_pending)
            self.assertTrue(replacement_lease.matches(20, 1))
            replacement_lease.release()
        finally:
            first_lease.release()
            second_lease.release()

    def test_apply_lease_releases_after_exception(self) -> None:
        controls = DeviceControls(18)
        recording = RecordingState(session_generation=18)
        request = controls.new_request(1, driver_default_configuration(), recording)
        ownership = ApplyOwnership()
        lease = ownership.try_acquire(request)
        self.assertIsNotNone(lease)

        with self.assertRaisesRegex(RuntimeError, "interrupted transition"), lease:
            raise RuntimeError("interrupted transition")

        replacement = ownership.try_acquire(request)
        self.assertIsNotNone(replacement)
        replacement.release()

    def test_state_emission_false_is_delivery_failure_not_hardware_ack(self) -> None:
        controls = DeviceControls(19)
        recording = RecordingState(session_generation=19)
        state = controls.new_request(1, driver_default_configuration(), recording)

        with self.assertRaises(ConfigurationStateDeliveryFailure) as raised:
            deliver_configuration_state(lambda _: False, state)

        self.assertEqual(raised.exception.state, state)
        self.assertEqual(raised.exception.state.acknowledged_request_id, 0)

    def test_transport_change_is_rejected_for_reopen_instead_of_live_apply(
        self,
    ) -> None:
        initial = driver_default_configuration()
        controls = DeviceControls(4, initial_application_shadow=initial)
        request = controls.new_request(1, initial, RecordingState(session_generation=4))
        request = replace(
            request,
            transport=replace(
                request.transport,
                ring=RingConfiguration(buffer_length=262144),
            ),
        )
        rejected = controls.submit_request(
            request, RecordingState(session_generation=4)
        )
        self.assertEqual(rejected.apply_status, ApplyStatus.REJECTED)
        self.assertIn("ring.buffer_length", rejected.error)
        self.assertFalse(controls.pending)

    def test_explicit_reset_and_builtin_preset_are_driver_defaults_only(self) -> None:
        controls = DeviceControls(8)
        recording = RecordingState(session_generation=8)
        reset = controls.reset_request(1, recording)
        preset = controls.request_for_preset("driver-defaults", 2, recording)
        self.assertEqual(reset.requested, driver_default_configuration())
        self.assertEqual(preset.requested, reset.requested)
        self.assertEqual(
            inspect_builtin_presets()[0].origin, ValueOrigin.DRIVER_DEFAULT
        )
        self.assertIn("not hardware readback", inspect_builtin_presets()[0].label)
        with self.assertRaises(ConfigurationError):
            controls.revert_request(3, recording)

    def test_presets_save_load_and_validate_versioned_schema(self) -> None:
        configuration = replace(driver_default_configuration(), enable_output=False)
        with tempfile.TemporaryDirectory() as directory:
            store = PresetStore(Path(directory))
            path = store.save("manual-trial", configuration)
            self.assertEqual(store.names(), ("manual-trial",))
            self.assertEqual(store.load("manual-trial"), configuration)
            document = json.loads(path.read_text(encoding="utf-8"))
            document["schema_version"] = 2
            path.write_text(json.dumps(document), encoding="utf-8")
            with self.assertRaises(ConfigurationError):
                store.load("manual-trial")

    def test_request_generation_and_single_pending_slot_are_enforced(self) -> None:
        initial = driver_default_configuration()
        controls = DeviceControls(9, initial_application_shadow=initial)
        recording = RecordingState(session_generation=9)
        request = controls.new_request(
            1, replace(initial, enable_output=False), recording
        )
        controls.submit_request(request, recording)
        duplicate = controls.new_request(1, initial, recording)
        with self.assertRaises(ConfigurationError):
            controls.submit_request(duplicate, recording)
        second = controls.new_request(2, initial, recording)
        with self.assertRaisesRegex(ConfigurationError, "already pending"):
            controls.submit_request(second, recording)
        self.assertTrue(controls.pending)


if __name__ == "__main__":
    unittest.main()
