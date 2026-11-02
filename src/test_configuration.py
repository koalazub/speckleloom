from __future__ import annotations

import importlib
import pathlib
import sys
import tempfile
import unittest
from dataclasses import replace

import flatbuffers

sys.path.insert(0, str(pathlib.Path(__file__).parent))

config = importlib.import_module("configuration")


FIXTURE_STATE = config.ConfigurationState(
    session_generation=41,
    request_id=9,
    requested=config.DeviceSensorConfiguration(
        biases=config.Biases(pr=7, diff_on=-13, unknown_1=2),
        x_mask=tuple([1] + [0] * 19),
        y_mask=tuple([2] + [0] * 11),
        pixel_mask=tuple([3] + [0] * 20),
        mask_intersection_only=True,
        enable_external_trigger=True,
        clock=config.Clock.EXTERNAL,
        rate_limiter=config.RateLimiter(200, 4_000_000_000),
        enable_output=True,
    ),
    current=config.DeviceSensorConfiguration(),
    current_origin=config.ValueOrigin.APPLICATION_SHADOW,
    applied=config.DeviceSensorConfiguration(
        biases=config.Biases(pr=7, diff_on=-13, unknown_1=2),
        x_mask=tuple([1] + [0] * 19),
        y_mask=tuple([2] + [0] * 11),
        pixel_mask=tuple([3] + [0] * 20),
        mask_intersection_only=True,
        enable_external_trigger=True,
        clock=config.Clock.EXTERNAL,
        rate_limiter=config.RateLimiter(200, 4_000_000_000),
        enable_output=True,
    ),
    applied_origin=config.ValueOrigin.APPLICATION_SHADOW,
    apply_status=config.ApplyStatus.APPLIED_UNVERIFIED,
    readback_mode=config.ReadbackMode.APPLICATION_SHADOW,
    acknowledged_request_id=9,
    transport=config.TransportOptions(
        iterator_timeout_seconds=0.25,
        raw=True,
        serial_selector="EVK4-fixture",
        address_selector=None,
        ring=config.RingConfiguration(131072, 4096, 32),
        iterator_maximum_raw_packets=64,
    ),
    visualization=config.VisualizationSettings(
        target_fps=30,
        accumulation_ms=50,
        sampling_policy=config.VisualizationSamplingPolicy.REPLACE_LATEST,
        display_mode=config.DisplayMode.AUTOMATIC,
        display_preset=config.DisplayPreset.DETAIL,
    ),
    recording=config.RecordingState(
        phase=config.RecordingPhase.IDLE,
        output_path=None,
        session_generation=41,
        sensor_configuration_policy=config.SensorConfigurationPolicy.FREEZE_DURING_RECORDING,
    ),
)


def _emit_python_fixture() -> None:
    sys.stdout.buffer.write(config.encode_configuration_state(FIXTURE_STATE))


def _verify_rust_fixture() -> None:
    decoded = config.decode_configuration_state(
        sys.stdin.buffer.read(), expected_generation=41, last_request_id=8
    )
    if decoded != FIXTURE_STATE:
        raise SystemExit(
            "Rust-produced configuration did not round-trip to the Python model"
        )


def _emit_python_capabilities(profile: str = "python-evk4") -> None:
    sys.stdout.buffer.write(
        config.encode_device_capabilities(_capabilities_for_profile(profile))
    )


def _capabilities_for_profile(profile: str) -> config.Evk4DeviceCapabilities:
    profiles = {
        "native-evk4": lambda: config.evk4_device_capabilities("0.17.0"),
        "python-evk4": lambda: config.evk4_device_capabilities(
            config.PYTHON_DRIVER_VERSION
        ),
        "python-patched-evk4": lambda: config.evk4_device_capabilities(
            config.PATCHED_PYTHON_DRIVER_VERSION
        ),
        "native-evk3": lambda: config.evk3_hd_device_capabilities("0.17.0"),
    }
    try:
        return profiles[profile]()
    except KeyError as error:
        raise SystemExit(f"unknown capability profile: {profile}") from error


def _verify_rust_capabilities(profile: str = "python-evk4") -> None:
    decoded = config.decode_device_capabilities(sys.stdin.buffer.read())
    if decoded != _capabilities_for_profile(profile):
        raise SystemExit(
            f"Rust-produced capabilities did not match the {profile} profile"
        )
    sys.stdout.buffer.write(config.encode_device_capabilities(decoded))


def _encode_capabilities_without_validation(
    descriptor: config.Evk4DeviceCapabilities,
) -> bytes:
    builder = flatbuffers.Builder(2048)
    attribute_offsets = [
        config._build_capability_attribute(builder, item)
        for item in descriptor.attributes
    ]
    builder.StartVector(4, len(attribute_offsets), 4)
    for offset in reversed(attribute_offsets):
        builder.PrependUOffsetTRelative(offset)
    attributes = builder.EndVector()
    feature_offsets = []
    for feature_id, support in descriptor.features:
        config.FbFeatureCapability.FeatureCapabilityStart(builder)
        config.FbFeatureCapability.FeatureCapabilityAddId(builder, feature_id)
        config.FbFeatureCapability.FeatureCapabilityAddSupport(builder, support)
        feature_offsets.append(config.FbFeatureCapability.FeatureCapabilityEnd(builder))
    builder.StartVector(4, len(feature_offsets), 4)
    for offset in reversed(feature_offsets):
        builder.PrependUOffsetTRelative(offset)
    features = builder.EndVector()
    driver_name = builder.CreateString(descriptor.driver_name)
    driver_version = builder.CreateString(descriptor.driver_version)
    config.FbDeviceCapabilities.DeviceCapabilitiesStart(builder)
    config.FbDeviceCapabilities.DeviceCapabilitiesAddModel(builder, descriptor.model)
    config.FbDeviceCapabilities.DeviceCapabilitiesAddConfigurationSchemaVersion(
        builder, descriptor.configuration_schema_version
    )
    config.FbDeviceCapabilities.DeviceCapabilitiesAddDriverName(builder, driver_name)
    config.FbDeviceCapabilities.DeviceCapabilitiesAddDriverVersion(
        builder, driver_version
    )
    config.FbDeviceCapabilities.DeviceCapabilitiesAddWidth(builder, descriptor.width)
    config.FbDeviceCapabilities.DeviceCapabilitiesAddHeight(builder, descriptor.height)
    config.FbDeviceCapabilities.DeviceCapabilitiesAddReadbackMode(
        builder, descriptor.readback_mode
    )
    config.FbDeviceCapabilities.DeviceCapabilitiesAddAttributes(builder, attributes)
    config.FbDeviceCapabilities.DeviceCapabilitiesAddFeatures(builder, features)
    payload = config.FbDeviceCapabilities.DeviceCapabilitiesEnd(builder)
    config.FbEnvelope.EnvelopeStart(builder)
    config.FbEnvelope.EnvelopeAddVersion(builder, config.PROTOCOL_VERSION)
    config.FbEnvelope.EnvelopeAddPayloadType(
        builder, config.FbPayload.Payload.DeviceCapabilities
    )
    config.FbEnvelope.EnvelopeAddPayload(builder, payload)
    root = config.FbEnvelope.EnvelopeEnd(builder)
    builder.FinishSizePrefixed(root, file_identifier=b"PCAP")
    return bytes(builder.Output())


class ConfigurationContractTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        pathlib.Path(tempfile.gettempdir(), "pcap-n51.9-python-executable").write_text(
            sys.executable
        )

    def test_installed_driver_defaults_and_separate_host_groups(self) -> None:
        sensor = config.DeviceSensorConfiguration()
        self.assertEqual(sensor.biases, config.Biases())
        self.assertEqual(
            (len(sensor.x_mask), len(sensor.y_mask), len(sensor.pixel_mask)),
            (20, 12, 21),
        )
        self.assertIsNone(sensor.rate_limiter)
        self.assertEqual(
            config.TransportOptions().ring, config.RingConfiguration(131072, 4096, 32)
        )
        self.assertEqual(config.TransportOptions().iterator_maximum_raw_packets, 64)
        self.assertEqual(config.VisualizationSettings().target_fps, 30)
        self.assertEqual(
            config.VisualizationSettings().display_mode, config.DisplayMode.MANUAL
        )
        self.assertEqual(
            config.VisualizationSettings().display_preset,
            config.DisplayPreset.BALANCED,
        )
        self.assertEqual(
            config.RecordingState().sensor_configuration_policy,
            config.SensorConfigurationPolicy.FREEZE_DURING_RECORDING,
        )

    def test_production_flatbuffer_round_trip_preserves_shadow_provenance(self) -> None:
        packet = config.encode_configuration_state(FIXTURE_STATE)
        decoded = config.decode_configuration_state(
            packet, expected_generation=41, last_request_id=8
        )
        self.assertEqual(decoded, FIXTURE_STATE)
        self.assertEqual(decoded.readback_mode, config.ReadbackMode.APPLICATION_SHADOW)
        self.assertNotEqual(decoded.applied_origin, config.ValueOrigin.DEVICE_READBACK)

    def test_invalid_field_type_mask_length_and_actual_bounds_are_rejected(
        self,
    ) -> None:
        with self.assertRaises(config.ConfigurationError):
            config.validate_sensor_configuration(
                replace(
                    FIXTURE_STATE.requested,
                    biases=replace(FIXTURE_STATE.requested.biases, pr=True),
                )
            )
        with self.assertRaises(config.ConfigurationError):
            config.validate_sensor_configuration(
                replace(FIXTURE_STATE.requested, x_mask=(0,) * 19)
            )
        with self.assertRaises(config.ConfigurationError):
            config.validate_sensor_configuration(
                FIXTURE_STATE.requested, {"pr": (-2, 2)}
            )
        with self.assertRaises(config.ConfigurationError):
            config.validate_sensor_configuration(
                replace(
                    FIXTURE_STATE.requested, rate_limiter=config.RateLimiter(201, 1)
                )
            )

    def test_invalid_generation_request_order_and_shadow_ack_are_rejected(self) -> None:
        with self.assertRaises(config.ConfigurationError):
            config.validate_configuration_state(FIXTURE_STATE, expected_generation=42)
        with self.assertRaises(config.ConfigurationError):
            config.validate_configuration_state(FIXTURE_STATE, last_request_id=9)
        with self.assertRaises(config.ConfigurationError):
            config.validate_configuration_state(
                replace(FIXTURE_STATE, acknowledged_request_id=0)
            )
        with self.assertRaises(config.ConfigurationError):
            config.validate_configuration_state(
                replace(
                    FIXTURE_STATE, readback_mode=config.ReadbackMode.DEVICE_READBACK
                )
            )

    def test_protocol_and_configuration_schema_versions_are_checked(self) -> None:
        with self.assertRaises(config.ConfigurationError):
            config.decode_configuration_state(
                config._encode_configuration_for_test(FIXTURE_STATE, protocol_version=2)
            )
        with self.assertRaises(config.ConfigurationError):
            config.decode_configuration_state(
                config._encode_configuration_for_test(FIXTURE_STATE, schema_version=2)
            )

    def test_enforces_four_mib_envelope_limit(self) -> None:
        with self.assertRaises(config.ConfigurationError):
            config.encode_configuration_state(
                replace(FIXTURE_STATE, error="x" * config.MAX_ENVELOPE_BYTES)
            )

    def test_evk4_capabilities_production_flatbuffer_round_trip(self) -> None:
        descriptor = config.evk4_device_capabilities()
        packet = config.encode_device_capabilities(descriptor)
        decoded = config.decode_device_capabilities(packet)
        self.assertEqual(decoded, descriptor)
        self.assertEqual([item.id for item in decoded.attributes], list(range(1, 44)))
        self.assertEqual(
            decoded.readback_mode, config.FbReadbackMode.ReadbackMode.Unavailable
        )
        self.assertEqual(
            decoded.attributes[0].bounds.knowledge,
            config.FbConstraintKnowledge.ConstraintKnowledge.Unknown,
        )
        self.assertEqual(
            decoded.attributes[0].default_provenance,
            config.FbDefaultProvenance.DefaultProvenance.DriverFactory,
        )
        self.assertEqual(decoded.attributes[19].default_value, None)
        self.assertEqual(
            decoded.attributes[21].change_mode,
            config.FbChangeMode.ChangeMode.ReopenRequired,
        )
        self.assertEqual(
            decoded.features[0][1],
            config.FbFeatureSupport.FeatureSupport.NotImplemented,
        )

    def test_native_and_legacy_profiles_preserve_distinct_published_contracts(
        self,
    ) -> None:
        native = config.evk4_device_capabilities("0.17.0")
        legacy = config.evk4_device_capabilities(config.PYTHON_DRIVER_VERSION)

        native_packet = config.encode_device_capabilities(native)
        legacy_packet = config.encode_device_capabilities(legacy)
        self.assertEqual(native.model, config.MODEL_EVK4)
        self.assertEqual(legacy.model, config.MODEL_EVK4)
        self.assertEqual(native.attributes[0].default_value, 124)
        self.assertEqual(legacy.attributes[0].default_value, 0)
        self.assertEqual(
            native.attributes[0].default_provenance,
            config.FbDefaultProvenance.DefaultProvenance.DriverCompiledConfiguration,
        )
        self.assertEqual(
            legacy.attributes[0].default_provenance,
            config.FbDefaultProvenance.DefaultProvenance.DriverFactory,
        )
        self.assertEqual(
            native.attributes[17].change_mode,
            config.FbChangeMode.ChangeMode.ReopenRequired,
        )
        self.assertEqual(
            legacy.attributes[17].change_mode, config.FbChangeMode.ChangeMode.LiveUpdate
        )
        self.assertEqual(native.attributes[21].default_value, 32768)
        self.assertEqual(legacy.attributes[21].default_value, 131072)
        self.assertFalse(native.attributes[38].readable)
        self.assertTrue(legacy.attributes[38].readable)
        self.assertEqual(native.attributes[24].default_value, 0.1)
        self.assertIsNone(legacy.attributes[24].default_value)
        self.assertEqual(config.decode_device_capabilities(native_packet), native)
        self.assertEqual(config.decode_device_capabilities(legacy_packet), legacy)
        patched = config.evk4_device_capabilities(config.PATCHED_PYTHON_DRIVER_VERSION)
        self.assertEqual(
            patched,
            replace(legacy, driver_version=config.PATCHED_PYTHON_DRIVER_VERSION),
        )
        self.assertEqual(
            config.decode_device_capabilities(
                config.encode_device_capabilities(patched)
            ),
            patched,
        )
        with self.assertRaises(config.ConfigurationError):
            config.evk4_device_capabilities("0.17")
        with self.assertRaises(config.ConfigurationError):
            config.evk4_device_capabilities("0.18.2+local")

    def test_evk3_capability_codec_preserves_read_only_model_identity(self) -> None:
        descriptor = config.evk3_hd_device_capabilities()
        self.assertEqual(descriptor.model, config.MODEL_EVK3)
        self.assertNotEqual(descriptor.model, config.MODEL_EVK4)
        hardware_attributes = [item for item in descriptor.attributes if item.id <= 21]
        self.assertTrue(hardware_attributes)
        self.assertTrue(all(not item.writable for item in hardware_attributes))
        decoded = config.decode_device_capabilities(
            config.encode_device_capabilities(descriptor)
        )
        self.assertEqual(decoded, descriptor)
        with self.assertRaises(config.ConfigurationError):
            config.evk3_hd_device_capabilities("0.17.1")

    def test_profile_validation_rejects_native_and_evk3_permission_forgery(
        self,
    ) -> None:
        native = config.evk4_device_capabilities("0.17.0")
        bias_pr = native.attributes[0]
        invalid_native = replace(
            native,
            attributes=(
                replace(
                    bias_pr,
                    writable=True,
                    change_mode=config.FbChangeMode.ChangeMode.LiveUpdate,
                    readback_mode=config.FbReadbackMode.ReadbackMode.ApplicationShadow,
                ),
            )
            + native.attributes[1:],
        )
        with self.assertRaises(config.ConfigurationError):
            config.encode_device_capabilities(invalid_native)
        evk3 = config.evk3_hd_device_capabilities()
        invalid_evk3 = replace(
            evk3,
            attributes=(replace(evk3.attributes[0], writable=True),)
            + evk3.attributes[1:],
        )
        with self.assertRaises(config.ConfigurationError):
            config.encode_device_capabilities(invalid_evk3)
        with self.assertRaises(config.ConfigurationError):
            config.encode_device_capabilities(replace(evk3, model=config.MODEL_EVK4))

    def test_system_time_and_device_reported_bias_bounds_are_canonical(self) -> None:
        descriptor = config.evk4_device_capabilities(
            reported_bias_bounds={"pr": (-12, 21)}
        )
        decoded = config.decode_device_capabilities(
            config.encode_device_capabilities(descriptor)
        )
        self.assertEqual(decoded, descriptor)
        system_time = decoded.attributes[38]
        self.assertEqual(system_time.id, 39)
        self.assertEqual(system_time.field_path, "system_time")
        self.assertEqual(
            system_time.value_type,
            config.FbAttributeValueType.AttributeValueType.Float64,
        )
        self.assertEqual(system_time.unit, config.FbAttributeUnit.AttributeUnit.Seconds)
        self.assertTrue(system_time.readable)
        self.assertFalse(system_time.writable)
        self.assertEqual(
            system_time.readback_mode, config.FbReadbackMode.ReadbackMode.DeviceReadback
        )
        bounds = decoded.attributes[0].bounds
        self.assertEqual((bounds.minimum, bounds.maximum), (-12, 21))
        self.assertEqual(
            bounds.provenance,
            config.FbConstraintProvenance.ConstraintProvenance.DeviceReadback,
        )
        self.assertEqual(
            bounds.minimum_provenance,
            config.FbConstraintProvenance.ConstraintProvenance.DeviceReadback,
        )
        self.assertEqual(
            bounds.maximum_provenance,
            config.FbConstraintProvenance.ConstraintProvenance.DeviceReadback,
        )

    def test_capability_decoder_rejects_noncanonical_flatbuffers(self) -> None:
        descriptor = config.evk4_device_capabilities()

        def changed(
            identifier: int, **changes: object
        ) -> config.Evk4DeviceCapabilities:
            attributes = tuple(
                replace(item, **changes) if item.id == identifier else item
                for item in descriptor.attributes
            )
            return replace(descriptor, attributes=attributes)

        live = config.FbChangeMode.ChangeMode.LiveUpdate
        shadow = config.FbReadbackMode.ReadbackMode.ApplicationShadow
        invalid_metadata = (
            (
                "readonly serial marked writable",
                changed(30, writable=True, change_mode=live, readback_mode=shadow),
            ),
            (
                "wrong unit",
                changed(25, unit=config.FbAttributeUnit.AttributeUnit.Unspecified),
            ),
            ("wrong path", changed(30, field_path="serial_selector")),
            (
                "wrong default provenance",
                changed(
                    30,
                    default_provenance=config.FbDefaultProvenance.DefaultProvenance.HostTransport,
                ),
            ),
            ("wrong change mode", changed(30, change_mode=live)),
            (
                "wrong readback mode",
                changed(
                    30, readback_mode=config.FbReadbackMode.ReadbackMode.Unavailable
                ),
            ),
            (
                "wrong value type",
                changed(
                    30, value_type=config.FbAttributeValueType.AttributeValueType.UInt64
                ),
            ),
            ("wrong applicable default", changed(22, default_value=65536)),
            ("wrong dependency", changed(22, dependency="policy override")),
        )
        for label, malformed in invalid_metadata:
            with self.subTest(metadata=label):
                packet = _encode_capabilities_without_validation(malformed)
                with self.assertRaises(config.ConfigurationError):
                    config.decode_device_capabilities(packet)

        bounded = config.evk4_device_capabilities(
            reported_bias_bounds={"pr": (-12, 21)}
        )
        first = bounded.attributes[0]
        invalid_bounds = replace(
            first.bounds,
            provenance=config.FbConstraintProvenance.ConstraintProvenance.WireType,
        )
        malformed = replace(
            bounded,
            attributes=(replace(first, bounds=invalid_bounds),)
            + bounded.attributes[1:],
        )
        with self.assertRaises(config.ConfigurationError):
            config.decode_device_capabilities(
                _encode_capabilities_without_validation(malformed)
            )

    def test_capability_metadata_rejects_type_length_duplicates_and_versions(
        self,
    ) -> None:
        descriptor = config.evk4_device_capabilities()
        first = descriptor.attributes[0]
        with self.assertRaises(config.ConfigurationError):
            config.validate_device_capabilities(
                replace(
                    descriptor,
                    attributes=(replace(first, default_value=True),)
                    + descriptor.attributes[1:],
                )
            )
        with self.assertRaises(config.ConfigurationError):
            config.validate_device_capabilities(
                replace(
                    descriptor,
                    attributes=(replace(first, field_path="x" * 257),)
                    + descriptor.attributes[1:],
                )
            )
        with self.assertRaises(config.ConfigurationError):
            config.validate_device_capabilities(
                replace(
                    descriptor,
                    attributes=(first,)
                    + (replace(descriptor.attributes[1], id=first.id),)
                    + descriptor.attributes[2:],
                )
            )
        with self.assertRaises(config.ConfigurationError):
            config.validate_device_capabilities(
                replace(descriptor, configuration_schema_version=2)
            )
        with self.assertRaises(config.ConfigurationError):
            config.decode_device_capabilities(
                config.encode_device_capabilities(descriptor)[:-1]
            )

    def test_native_evk4_threshold_wire_bounds_are_canonical_and_not_safe_limits(
        self,
    ) -> None:
        descriptor = config.evk4_device_capabilities("0.17.0")
        wire_type = config.FbConstraintProvenance.ConstraintProvenance.WireType
        for identifier, field_path in (
            (4, "biases.diff_on"),
            (6, "biases.diff_off"),
        ):
            attribute = next(
                item for item in descriptor.attributes if item.id == identifier
            )
            self.assertEqual(attribute.field_path, field_path)
            self.assertEqual(
                attribute.value_type,
                config.FbAttributeValueType.AttributeValueType.Int16,
            )
            self.assertTrue(attribute.writable)
            self.assertEqual(
                attribute.change_mode,
                config.FbChangeMode.ChangeMode.LiveUpdate,
            )
            self.assertEqual(
                attribute.readback_mode,
                config.FbReadbackMode.ReadbackMode.ApplicationShadow,
            )
            self.assertEqual(
                (
                    attribute.bounds.knowledge,
                    attribute.bounds.provenance,
                    attribute.bounds.minimum,
                    attribute.bounds.maximum,
                    attribute.bounds.tuple_length,
                    attribute.bounds.minimum_provenance,
                    attribute.bounds.maximum_provenance,
                ),
                (
                    config.FbConstraintKnowledge.ConstraintKnowledge.Known,
                    wire_type,
                    0,
                    255,
                    0,
                    wire_type,
                    wire_type,
                ),
            )
            self.assertIn("not a sensor-qualified safe range", attribute.dependency)
        packet = config.encode_device_capabilities(descriptor)
        self.assertEqual(config.decode_device_capabilities(packet), descriptor)

        invalid = replace(
            descriptor,
            driver_version=config.PATCHED_PYTHON_DRIVER_VERSION,
        )
        with self.assertRaises(config.ConfigurationError):
            config.validate_device_capabilities(invalid)

        threshold = next(item for item in descriptor.attributes if item.id == 4)
        invalid_bounds = replace(
            threshold.bounds,
            minimum_provenance=config.FbConstraintProvenance.ConstraintProvenance.DeviceReadback,
        )
        attributes = tuple(
            replace(item, bounds=invalid_bounds) if item.id == threshold.id else item
            for item in descriptor.attributes
        )
        invalid = replace(descriptor, attributes=attributes)
        with self.assertRaises(config.ConfigurationError):
            config.validate_device_capabilities(invalid)

    def test_bias_bounds_are_unknown_until_supplied_from_device(self) -> None:
        descriptor = config.evk4_device_capabilities(
            reported_bias_bounds={"pr": (-12, 21)}
        )
        self.assertEqual(
            (
                descriptor.attributes[0].bounds.minimum,
                descriptor.attributes[0].bounds.maximum,
            ),
            (-12, 21),
        )
        self.assertEqual(
            descriptor.attributes[1].bounds.knowledge,
            config.FbConstraintKnowledge.ConstraintKnowledge.Unknown,
        )
        with self.assertRaises(config.ConfigurationError):
            config.evk4_device_capabilities(reported_bias_bounds={"pr": (4, -1)})


if __name__ == "__main__":
    if len(sys.argv) == 2 and sys.argv[1] == "--emit-python-fixture":
        _emit_python_fixture()
    elif len(sys.argv) == 2 and sys.argv[1] == "--verify-rust-fixture":
        _verify_rust_fixture()
    elif 2 <= len(sys.argv) <= 3 and sys.argv[1] == "--emit-python-capabilities":
        _emit_python_capabilities(sys.argv[2] if len(sys.argv) == 3 else "python-evk4")
    elif 2 <= len(sys.argv) <= 3 and sys.argv[1] == "--verify-rust-capabilities":
        _verify_rust_capabilities(sys.argv[2] if len(sys.argv) == 3 else "python-evk4")
    else:
        unittest.main()
