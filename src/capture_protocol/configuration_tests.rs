use crate::capture_protocol::configuration::*;
use crate::capture_protocol::wire;

fn attribute(
    descriptor: &Evk4DeviceCapabilities,
    id: wire::AttributeId,
) -> &AttributeCapabilityDescriptor {
    descriptor
        .attributes
        .iter()
        .find(|attribute| attribute.id == id)
        .expect("capture protocol configuration test operation")
}

fn attribute_mut(
    descriptor: &mut Evk4DeviceCapabilities,
    id: wire::AttributeId,
) -> &mut AttributeCapabilityDescriptor {
    descriptor
        .attributes
        .iter_mut()
        .find(|attribute| attribute.id == id)
        .expect("capture protocol configuration test operation")
}

fn fixture() -> ConfigurationState {
    let requested = DeviceSensorConfiguration {
        biases: Biases {
            pr: 7,
            diff_on: -13,
            unknown_1: 2,
            ..Biases::default()
        },
        x_mask: [1u64].into_iter().chain([0; 19]).collect(),
        y_mask: [2u64].into_iter().chain([0; 11]).collect(),
        pixel_mask: [3u64].into_iter().chain([0; 20]).collect(),
        mask_intersection_only: true,
        clock: wire::ClockValue::External,
        rate_limiter: Some(RateLimiter {
            reference_period_us: 200,
            maximum_events_per_period: 4_000_000,
        }),
        ..DeviceSensorConfiguration::default()
    };
    ConfigurationState {
        session_generation: 41,
        request_id: 9,
        requested: requested.clone(),
        current: Some(DeviceSensorConfiguration::default()),
        current_origin: wire::ValueOrigin::ApplicationShadow,
        applied: Some(requested),
        applied_origin: wire::ValueOrigin::ApplicationShadow,
        apply_status: wire::ApplyStatus::AppliedUnverified,
        readback_mode: wire::ReadbackMode::ApplicationShadow,
        acknowledged_request_id: 9,
        transport: TransportOptions {
            iterator_timeout_seconds: Some(0.25),
            raw: true,
            serial_selector: Some("EVK4-fixture".into()),
            ..TransportOptions::default()
        },
        visualization: VisualizationSettings {
            target_fps: 30,
            display_mode: wire::DisplayMode::Automatic,
            display_preset: wire::DisplayPreset::Detail,
            ..VisualizationSettings::default()
        },
        recording: RecordingState {
            session_generation: 41,
            ..RecordingState::default()
        },
        error: None,
    }
}

#[test]
fn reopen_validator_accepts_only_native_open_time_clock_trigger_and_erc_changes() {
    let before = DeviceSensorConfiguration::default();
    let mut after = before.clone();
    after.clock = wire::ClockValue::External;
    after.enable_external_trigger = false;
    after.rate_limiter = Some(RateLimiter {
        reference_period_us: 31,
        maximum_events_per_period: 4_000_000,
    });
    let capabilities = evk4_device_capabilities("0.17.0", None)
        .expect("capture protocol configuration test operation");

    assert_eq!(
        validate_reopen_sensor_configuration(&before, &after, &capabilities),
        Ok(true)
    );

    after.biases.fo = 1;
    assert!(matches!(
        validate_reopen_sensor_configuration(&before, &after, &capabilities),
        Err(ConfigurationError::InvalidField(_))
    ));
}

#[test]
fn reopen_validator_rejects_live_profile_and_oversized_erc_values() {
    let before = DeviceSensorConfiguration::default();
    let mut after = before.clone();
    after.clock = wire::ClockValue::External;
    let mut live_capabilities = evk4_device_capabilities("0.18.2", None)
        .expect("capture protocol configuration test operation");

    assert!(matches!(
        validate_reopen_sensor_configuration(&before, &after, &live_capabilities),
        Err(ConfigurationError::InvalidField(_))
    ));

    let capabilities = evk4_device_capabilities("0.17.0", None)
        .expect("capture protocol configuration test operation");
    after.clock = before.clock;
    after.rate_limiter = Some(RateLimiter {
        reference_period_us: 1,
        maximum_events_per_period: 1 << 22,
    });
    assert_eq!(
        validate_reopen_sensor_configuration(&before, &after, &capabilities),
        Err(ConfigurationError::BoundsViolation(
            "rate_limiter.maximum_events_per_period"
        ))
    );

    live_capabilities.model = wire::DeviceModel::Unknown;
    assert_eq!(
        validate_reopen_sensor_configuration(&before, &before, &live_capabilities),
        Err(ConfigurationError::UnsupportedModel)
    );
}

#[test]
fn production_flatbuffer_round_trip_preserves_groups_and_shadow_status() {
    let state = fixture();
    let bytes =
        encode_configuration_state(&state).expect("capture protocol configuration test operation");
    let decoded = decode_configuration_state(&bytes, Some(41), Some(8), None)
        .expect("capture protocol configuration test operation");
    assert_eq!(decoded, state);
    assert_eq!(decoded.readback_mode, wire::ReadbackMode::ApplicationShadow);
    assert_ne!(decoded.applied_origin, wire::ValueOrigin::DeviceReadback);
}

#[test]
fn reconnect_intent_is_distinct_from_a_configuration_acknowledgement() {
    let state = fixture();
    let reconnect = encode_camera_reconnect_request(&state)
        .expect("capture protocol configuration test operation");
    assert_eq!(
        decode_camera_reconnect_request(&reconnect)
            .expect("capture protocol configuration test operation"),
        state
    );
    assert_eq!(
        decode_configuration_state(&reconnect, None, None, None),
        Err(ConfigurationError::WrongPayloadType)
    );
    let ordinary =
        encode_configuration_state(&state).expect("capture protocol configuration test operation");
    assert_eq!(
        decode_camera_reconnect_request(&ordinary),
        Err(ConfigurationError::WrongPayloadType)
    );
    let mut truncated = reconnect.clone();
    truncated.pop();
    assert_eq!(
        decode_camera_reconnect_request(&truncated),
        Err(ConfigurationError::InvalidLength)
    );
    let mut corrupt = reconnect;
    corrupt[8..12].copy_from_slice(b"FAIL");
    assert!(matches!(
        decode_camera_reconnect_request(&corrupt),
        Err(ConfigurationError::InvalidFlatbuffer(_))
    ));
}

#[test]
fn rejects_mask_bounds_generation_ack_type_and_version_errors() {
    let mut invalid = fixture();
    invalid.requested.x_mask.pop();
    assert_eq!(
        validate_configuration_state(&invalid, None, None, None),
        Err(ConfigurationError::InvalidMaskLength("x_mask"))
    );
    let mut invalid = fixture();
    invalid
        .requested
        .rate_limiter
        .as_mut()
        .expect("capture protocol configuration test operation")
        .reference_period_us = 201;
    assert_eq!(
        validate_configuration_state(&invalid, None, None, None),
        Err(ConfigurationError::BoundsViolation(
            "rate_limiter.reference_period_us"
        ))
    );
    let mut bounds = BiasBoundsTable::new();
    bounds.insert(
        BiasField::Pr,
        BiasBounds::new(-2, 2).expect("capture protocol configuration test operation"),
    );
    assert_eq!(
        validate_sensor_configuration(&fixture().requested, Some(&bounds)),
        Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::Bias(BiasField::Pr),
            FieldProblem::OutOfBounds {
                minimum: -2,
                maximum: 2,
                actual: 7,
            },
        )))
    );
    let mut invalid = fixture();
    invalid.session_generation = 42;
    assert_eq!(
        validate_configuration_state(&invalid, Some(41), None, None),
        Err(ConfigurationError::InvalidGeneration)
    );
    let mut invalid = fixture();
    invalid.acknowledged_request_id = 0;
    assert_eq!(
        validate_configuration_state(&invalid, None, None, None),
        Err(ConfigurationError::InvalidAcknowledgement)
    );
    let bytes = encode_configuration_state_with_versions(&fixture(), 2, 1)
        .expect("capture protocol configuration test operation");
    assert_eq!(
        decode_configuration_state(&bytes, None, None, None),
        Err(ConfigurationError::UnsupportedProtocolVersion(2))
    );
    let bytes = encode_configuration_state_with_versions(&fixture(), 1, 2)
        .expect("capture protocol configuration test operation");
    assert_eq!(
        decode_configuration_state(&bytes, None, None, None),
        Err(ConfigurationError::UnsupportedSchemaVersion(2))
    );
    let capabilities = evk4_device_capabilities("0.17.0", None)
        .expect("capture protocol configuration test operation");
    let command = encode_device_capabilities(&capabilities)
        .expect("capture protocol configuration test operation");
    assert_eq!(
        decode_configuration_state(&command, None, None, None),
        Err(ConfigurationError::WrongPayloadType)
    );
}

#[test]
fn evk4_pixel_mask_validation_matches_driver_geometry_at_all_64_entries() {
    let mut valid = DeviceSensorConfiguration::default();
    valid.pixel_mask[0] = 1280 * 720;
    assert!(validate_sensor_configuration(&valid, None).is_ok());

    let mut invalid = DeviceSensorConfiguration::default();
    invalid.pixel_mask[0] = 1280 * 720 + 1;
    assert_eq!(
        validate_sensor_configuration(&invalid, None),
        Err(ConfigurationError::BoundsViolation("pixel_mask.entry"))
    );

    let mut invalid_last = DeviceSensorConfiguration::default();
    for word in &mut invalid_last.pixel_mask[..21] {
        *word |= 1u64 << 63;
    }
    assert_eq!(
        validate_sensor_configuration(&invalid_last, None),
        Err(ConfigurationError::BoundsViolation("pixel_mask.entry"))
    );
    assert!(matches!(
        validate_sensor_configuration_detailed(&invalid_last, None),
        Err(SensorConfigurationValidationError::PixelMaskEntryBeyondGeometry { .. })
    ));
    assert_eq!(
        SensorConfigurationValidationError::PixelMaskEntryUnreadable { offset: 3 }.to_string(),
        "pixel mask entry 3 is unreadable"
    );
    assert_eq!(
        ConfigurationError::from(
            SensorConfigurationValidationError::PixelMaskEntryUnreadable { offset: 3 }
        ),
        ConfigurationError::PixelMaskEntryUnreadable { offset: 3 }
    );
}

#[test]
fn evk4_capabilities_publish_actual_factory_bias_register_defaults() {
    let defaults = Biases {
        pr: 0x7c,
        fo: 0x53,
        hpf: 0,
        diff_on: 0x66,
        diff: 0x4d,
        diff_off: 0x49,
        inv: 0x5b,
        refr: 0x14,
        reqpuy: 0x8c,
        reqpux: 0x7c,
        sendreqpdy: 0x94,
        unknown_1: 0x74,
        unknown_2: 0x51,
    };
    let descriptor = evk4_device_capabilities_with_bias_defaults("0.17.0", None, &defaults)
        .expect("capture protocol configuration test operation");
    let expected = [
        (BiasField::Pr, 124),
        (BiasField::Fo, 83),
        (BiasField::Hpf, 0),
        (BiasField::DiffOn, 102),
        (BiasField::Diff, 77),
        (BiasField::DiffOff, 73),
        (BiasField::Inv, 91),
        (BiasField::Refr, 20),
        (BiasField::Reqpuy, 140),
        (BiasField::Reqpux, 124),
        (BiasField::Sendreqpdy, 148),
        (BiasField::Unknown1, 116),
        (BiasField::Unknown2, 81),
    ];
    for field in BiasField::ALL {
        let attribute = attribute(&descriptor, field.id());
        let expected_value = expected
            .iter()
            .find(|(expected_field, _)| *expected_field == field)
            .map(|(_, value)| *value)
            .expect("capture protocol configuration test operation");
        assert_eq!(
            attribute.default_value,
            Some(CapabilityValue::Int16(expected_value))
        );
        assert_eq!(
            attribute.default_value,
            Some(CapabilityValue::Int16(field.value(&defaults)))
        );
        if matches!(field, BiasField::DiffOn | BiasField::DiffOff) {
            assert_eq!(attribute.bounds.knowledge, wire::ConstraintKnowledge::Known);
            assert_eq!(
                attribute.bounds.provenance,
                wire::ConstraintProvenance::WireType
            );
            assert_eq!(attribute.bounds.minimum, Some(CapabilityValue::Int16(0)));
            assert_eq!(
                attribute.bounds.maximum,
                Some(CapabilityValue::Int16(i16::from(u8::MAX)))
            );
            assert_eq!(
                attribute.bounds.minimum_provenance,
                wire::ConstraintProvenance::WireType
            );
            assert_eq!(
                attribute.bounds.maximum_provenance,
                wire::ConstraintProvenance::WireType
            );
        } else {
            assert_eq!(
                attribute.bounds.knowledge,
                wire::ConstraintKnowledge::Unknown
            );
        }
    }
    let packet = encode_device_capabilities(&descriptor)
        .expect("capture protocol configuration test operation");
    assert_eq!(
        decode_device_capabilities(&packet).expect("capture protocol configuration test operation"),
        descriptor
    );
}

#[test]
fn enforces_the_four_mib_envelope_limit() {
    let mut state = fixture();
    state.error = Some("x".repeat(MAX_ENVELOPE_BYTES));
    assert_eq!(
        encode_configuration_state(&state),
        Err(ConfigurationError::TooLarge)
    );
}

#[test]
fn transport_permissions_remain_specific_to_the_qualified_driver_profile() {
    let native = evk4_device_capabilities(NATIVE_DRIVER_VERSION, None)
        .expect("capture protocol configuration test operation");
    let legacy = evk4_device_capabilities(PYTHON_DRIVER_VERSION, None)
        .expect("capture protocol configuration test operation");
    for id in [
        wire::AttributeId::RingBufferLength,
        wire::AttributeId::RingLength,
        wire::AttributeId::ParallelSubmissions,
        wire::AttributeId::IteratorMaximumRawPackets,
        wire::AttributeId::IteratorTimeout,
        wire::AttributeId::RawPackets,
        wire::AttributeId::SerialSelector,
        wire::AttributeId::AddressSelector,
    ] {
        let native_attribute = native
            .attributes
            .iter()
            .find(|item| item.id == id)
            .expect("capture protocol configuration test operation");
        let legacy_attribute = legacy
            .attributes
            .iter()
            .find(|item| item.id == id)
            .expect("capture protocol configuration test operation");
        assert!(!native_attribute.writable, "native {id:?}");
        assert!(legacy_attribute.writable, "legacy {id:?}");
        assert_eq!(
            legacy_attribute.change_mode,
            wire::ChangeMode::ReopenRequired
        );
    }
}

#[test]
fn native_and_legacy_capability_profiles_round_trip_in_rust() {
    let profiles = [
        (
            "native-evk4",
            evk4_device_capabilities(NATIVE_DRIVER_VERSION, None)
                .expect("capture protocol configuration test operation"),
        ),
        (
            "legacy-evk4",
            evk4_device_capabilities(PYTHON_DRIVER_VERSION, None)
                .expect("capture protocol configuration test operation"),
        ),
        (
            "patched-legacy-evk4",
            evk4_device_capabilities(PATCHED_PYTHON_DRIVER_VERSION, None)
                .expect("capture protocol configuration test operation"),
        ),
        (
            "native-evk3",
            evk3_hd_device_capabilities(NATIVE_DRIVER_VERSION)
                .expect("capture protocol configuration test operation"),
        ),
    ];
    for (profile, descriptor) in profiles {
        let rust_packet = encode_device_capabilities(&descriptor)
            .expect("capture protocol configuration test operation");
        assert_eq!(
            decode_device_capabilities(&rust_packet)
                .expect("capture protocol configuration test operation"),
            descriptor,
            "Rust round-trip changed the {profile} profile"
        );
    }
    let mut unqualified = evk4_device_capabilities(NATIVE_DRIVER_VERSION, None)
        .expect("capture protocol configuration test operation");
    unqualified.driver_version = "0.17".into();
    assert!(encode_device_capabilities(&unqualified).is_err());
}

#[test]
fn evk4_capability_codec_round_trips_and_rejects_bad_metadata() {
    let descriptor = evk4_device_capabilities(PYTHON_DRIVER_VERSION, None)
        .expect("capture protocol configuration test operation");
    assert_eq!(
        descriptor
            .attributes
            .iter()
            .map(|item| item.id.raw_value())
            .collect::<Vec<_>>(),
        wire::AttributeId::ALL
            .iter()
            .filter(|id| **id != wire::AttributeId::Unknown)
            .map(|id| id.raw_value())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        attribute(&descriptor, wire::AttributeId::BiasPr)
            .bounds
            .knowledge,
        wire::ConstraintKnowledge::Unknown
    );
    let encoded = encode_device_capabilities(&descriptor)
        .expect("capture protocol configuration test operation");
    assert_eq!(
        decode_device_capabilities(&encoded)
            .expect("capture protocol configuration test operation"),
        descriptor
    );
    let system_time = descriptor
        .attributes
        .iter()
        .find(|attribute| attribute.id == wire::AttributeId::SystemTime)
        .expect("capture protocol configuration test operation");
    assert_eq!(system_time.field_path, "system_time");
    assert_eq!(system_time.value_type(), wire::AttributeValueType::Float64);
    assert_eq!(system_time.unit, wire::AttributeUnit::Seconds);
    assert!(system_time.readable);
    assert!(!system_time.writable);
    assert_eq!(
        system_time.readback_mode,
        wire::ReadbackMode::DeviceReadback
    );
    let mut reported_bias_bounds = BiasBoundsTable::new();
    reported_bias_bounds.insert(
        BiasField::Pr,
        BiasBounds::new(-12, 21).expect("capture protocol configuration test operation"),
    );
    let bounded = evk4_device_capabilities(PYTHON_DRIVER_VERSION, Some(&reported_bias_bounds))
        .expect("capture protocol configuration test operation");
    let bounded_packet = encode_device_capabilities(&bounded)
        .expect("capture protocol configuration test operation");
    assert_eq!(
        decode_device_capabilities(&bounded_packet)
            .expect("capture protocol configuration test operation"),
        bounded
    );

    fn assert_rejected(descriptor: Evk4DeviceCapabilities) {
        assert!(validate_device_capabilities(&descriptor).is_err());
        assert!(encode_device_capabilities(&descriptor).is_err());
    }

    let mut invalid = descriptor.clone();
    let serial = invalid
        .attributes
        .iter_mut()
        .find(|attribute| attribute.id == wire::AttributeId::DeviceSerial)
        .expect("capture protocol configuration test operation");
    serial.writable = true;
    serial.change_mode = wire::ChangeMode::LiveUpdate;
    serial.readback_mode = wire::ReadbackMode::ApplicationShadow;
    assert_rejected(invalid);

    let mut invalid = descriptor.clone();
    invalid
        .attributes
        .iter_mut()
        .find(|attribute| attribute.id == wire::AttributeId::DeviceSerial)
        .expect("capture protocol configuration test operation")
        .field_path = "serial_selector".into();
    assert_rejected(invalid);

    let mut invalid = descriptor.clone();
    invalid
        .attributes
        .iter_mut()
        .find(|attribute| attribute.id == wire::AttributeId::IteratorTimeout)
        .expect("capture protocol configuration test operation")
        .unit = wire::AttributeUnit::Unspecified;
    assert_rejected(invalid);

    let mut invalid = descriptor.clone();
    invalid
        .attributes
        .iter_mut()
        .find(|attribute| attribute.id == wire::AttributeId::RingBufferLength)
        .expect("capture protocol configuration test operation")
        .default_value = Some(CapabilityValue::UInt64(65536));
    assert_rejected(invalid);

    let mut invalid = descriptor.clone();
    invalid
        .attributes
        .iter_mut()
        .find(|attribute| attribute.id == wire::AttributeId::RingBufferLength)
        .expect("capture protocol configuration test operation")
        .dependency = Some("policy override".into());
    assert_rejected(invalid);

    let mut invalid = descriptor.clone();
    invalid
        .attributes
        .iter_mut()
        .find(|attribute| attribute.id == wire::AttributeId::DeviceSerial)
        .expect("capture protocol configuration test operation")
        .change_mode = wire::ChangeMode::LiveUpdate;
    assert_rejected(invalid);

    let mut invalid = descriptor.clone();
    invalid
        .attributes
        .iter_mut()
        .find(|attribute| attribute.id == wire::AttributeId::DeviceSerial)
        .expect("capture protocol configuration test operation")
        .readback_mode = wire::ReadbackMode::Unavailable;
    assert_rejected(invalid);

    let mut invalid = descriptor.clone();
    invalid
        .attributes
        .iter_mut()
        .find(|attribute| attribute.id == wire::AttributeId::DeviceSerial)
        .expect("capture protocol configuration test operation")
        .default_provenance = wire::DefaultProvenance::HostTransport;
    assert_rejected(invalid);

    let mut invalid = bounded.clone();
    attribute_mut(&mut invalid, wire::AttributeId::BiasPr)
        .bounds
        .minimum = Some(CapabilityValue::Int16(22));
    assert_rejected(invalid);

    let mut invalid = bounded.clone();
    attribute_mut(&mut invalid, wire::AttributeId::BiasPr)
        .bounds
        .maximum = None;
    assert_rejected(invalid);

    let mut invalid = bounded.clone();
    attribute_mut(&mut invalid, wire::AttributeId::BiasPr)
        .bounds
        .minimum_provenance = wire::ConstraintProvenance::WireType;
    assert_rejected(invalid);

    let mut invalid = descriptor.clone();
    attribute_mut(&mut invalid, wire::AttributeId::BiasPr).default_value =
        Some(CapabilityValue::Boolean(true));
    assert!(validate_device_capabilities(&invalid).is_err());
    let mut invalid = descriptor.clone();
    attribute_mut(&mut invalid, wire::AttributeId::BiasFo).id = wire::AttributeId::BiasPr;
    assert!(validate_device_capabilities(&invalid).is_err());
    let mut invalid = descriptor.clone();
    attribute_mut(&mut invalid, wire::AttributeId::BiasPr).field_path = "x".repeat(257);
    assert!(validate_device_capabilities(&invalid).is_err());
    assert!(matches!(
        decode_device_capabilities(&encoded[..encoded.len() - 1]),
        Err(ConfigurationError::InvalidLength)
    ));
    assert!(matches!(
        decode_device_capabilities(&vec![0; MAX_ENVELOPE_PACKET_BYTES + 1]),
        Err(ConfigurationError::TooLarge)
    ));
    assert!(matches!(
        decode_device_capabilities(&vec![0; MAX_ENVELOPE_BYTES + 1]),
        Err(ConfigurationError::InvalidLength)
    ));
    let protocol_two = encode_device_capabilities_with_versions(&descriptor, 2, 1)
        .expect("capture protocol configuration test operation");
    assert!(matches!(
        decode_device_capabilities(&protocol_two),
        Err(ConfigurationError::UnsupportedProtocolVersion(2))
    ));
    let schema_two = encode_device_capabilities_with_versions(&descriptor, 1, 2)
        .expect("capture protocol configuration test operation");
    assert!(matches!(
        decode_device_capabilities(&schema_two),
        Err(ConfigurationError::UnsupportedSchemaVersion(2))
    ));
}
