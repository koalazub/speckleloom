use super::*;
use crate::configuration::capabilities::{
    build_attribute, decode_capability_value, decode_capability_value_expected,
    validate_absent_bounds_tags,
};
use crate::pixel_profile::{HotPixelProfileState, PixelProfileError};
use crate::wire;
use flatbuffers::FlatBufferBuilder;
use native_stream_types::{EVK4_HOT_PIXEL_PROFILE, EVK4_PIXEL_MASK_PROFILE, PixelMaskProfile};

fn encode_capabilities_with_profiles(
    descriptor: &DeviceCapabilities,
    mask: Option<(
        PixelMaskProfile,
        wire::PixelMaskSupport,
        wire::PixelMaskEncodingKind,
        u32,
    )>,
    detection: Option<native_stream_types::HotPixelDetectionProfile>,
) -> Result<Vec<u8>, ConfigurationError> {
    encode_capabilities_with_raw_profiles(
        descriptor,
        mask.map(|(profile, support, encoding, index_offset)| {
            (profile, support.into(), encoding.into(), index_offset)
        }),
        detection,
    )
}

fn encode_capabilities_with_raw_profiles(
    descriptor: &DeviceCapabilities,
    mask: Option<(
        PixelMaskProfile,
        wire::raw::PixelMaskSupport,
        wire::raw::PixelMaskEncodingKind,
        u32,
    )>,
    detection: Option<native_stream_types::HotPixelDetectionProfile>,
) -> Result<Vec<u8>, ConfigurationError> {
    let mut builder = FlatBufferBuilder::new();
    let driver_name = builder.create_string(&descriptor.driver_name);
    let driver_version = builder.create_string(&descriptor.driver_version);
    let mut attributes = Vec::with_capacity(descriptor.attributes.len());
    for attribute in &descriptor.attributes {
        attributes.push(build_attribute(&mut builder, attribute)?);
    }
    let attributes = builder.create_vector(&attributes);
    let features = descriptor
        .features
        .iter()
        .map(|(id, support)| {
            wire::FeatureCapability::create(
                &mut builder,
                &wire::FeatureCapabilityArgs {
                    id: (*id).into(),
                    support: (*support).into(),
                },
            )
        })
        .collect::<Vec<_>>();
    let features = builder.create_vector(&features);
    let mask_profile = mask.map(|(profile, support, encoding, index_offset)| {
        wire::PixelMaskProfile::create(
            &mut builder,
            &wire::PixelMaskProfileArgs {
                support,
                width: profile.sensor_width,
                height: profile.sensor_height,
                maximum_entries: profile.maximum_entries as u32,
                code_bits: profile.code_bits,
                word_count: profile.word_count as u32,
                word_bits: profile.word_bits,
                encoding,
                index_offset,
            },
        )
    });
    let detection_profile = detection.map(|profile| {
        wire::HotPixelDetectionProfile::create(
            &mut builder,
            &wire::HotPixelDetectionProfileArgs {
                median_multiplier: profile.median_multiplier,
                minimum_events: profile.minimum_events,
                candidate_limit: profile.candidate_limit as u32,
                baseline_window_us: profile.baseline_window.as_micros() as u64,
            },
        )
    });
    let payload = wire::DeviceCapabilities::create(
        &mut builder,
        &wire::DeviceCapabilitiesArgs {
            model: descriptor.model.into(),
            configuration_schema_version: descriptor.configuration_schema_version,
            driver_name: Some(driver_name),
            driver_version: Some(driver_version),
            width: descriptor.width,
            height: descriptor.height,
            readback_mode: descriptor.readback_mode.into(),
            attributes: Some(attributes),
            features: Some(features),
            mask_profile,
            detection_profile,
        },
    );
    let envelope = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: PROTOCOL_VERSION,
            payload_type: wire::Payload::DeviceCapabilities,
            payload: Some(payload.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    Ok(builder.finished_data().to_vec())
}

#[test]
fn evk4_capabilities_carry_the_named_hot_pixel_profile()
-> Result<(), Box<dyn std::error::Error>> {
    let descriptor = evk4_device_capabilities(NATIVE_DRIVER_VERSION, None)?;
    assert_eq!(
        descriptor.hot_pixel_profile,
        HotPixelProfileState::Active(EVK4_HOT_PIXEL_PROFILE)
    );
    let packet = encode_device_capabilities(&descriptor)?;
    assert_eq!(decode_device_capabilities(&packet)?, descriptor);
    Ok(())
}

#[test]
fn evk3_capabilities_carry_an_explicit_unsupported_mask_profile()
-> Result<(), Box<dyn std::error::Error>> {
    let descriptor = evk3_hd_device_capabilities(NATIVE_DRIVER_VERSION)?;
    assert!(matches!(
        descriptor.hot_pixel_profile,
        HotPixelProfileState::Unsupported { .. }
    ));
    let packet = encode_device_capabilities(&descriptor)?;
    assert_eq!(decode_device_capabilities(&packet)?, descriptor);
    Ok(())
}

#[test]
fn legacy_capabilities_without_profiles_decode_as_legacy()
-> Result<(), Box<dyn std::error::Error>> {
    let descriptor = evk4_device_capabilities(NATIVE_DRIVER_VERSION, None)?;
    let packet = encode_capabilities_with_profiles(&descriptor, None, None)?;
    let decoded = decode_device_capabilities(&packet)?;
    assert_eq!(decoded.hot_pixel_profile, HotPixelProfileState::Legacy);
    assert_eq!(decoded.attributes, descriptor.attributes);
    assert_eq!(decoded.features, descriptor.features);
    assert_eq!(decoded.width, descriptor.width);
    assert_eq!(decoded.height, descriptor.height);
    Ok(())
}

#[test]
fn capabilities_reject_unpaired_or_inconsistent_profiles()
-> Result<(), Box<dyn std::error::Error>> {
    let descriptor = evk4_device_capabilities(NATIVE_DRIVER_VERSION, None)?;
    let mask = EVK4_PIXEL_MASK_PROFILE;
    let detection = EVK4_HOT_PIXEL_PROFILE.detection;
    let missing_detection = encode_capabilities_with_profiles(
        &descriptor,
        Some((
            mask,
            wire::PixelMaskSupport::Supported,
            wire::PixelMaskEncodingKind::RowMajorCode,
            1,
        )),
        None,
    )?;
    assert_eq!(
        decode_device_capabilities(&missing_detection),
        Err(ConfigurationError::PixelProfile(
            PixelProfileError::UnpairedProfiles
        ))
    );
    let support_mismatch = encode_capabilities_with_profiles(
        &descriptor,
        Some((
            mask,
            wire::PixelMaskSupport::Unsupported,
            wire::PixelMaskEncodingKind::RowMajorCode,
            1,
        )),
        Some(detection),
    )?;
    assert_eq!(
        decode_device_capabilities(&support_mismatch),
        Err(ConfigurationError::PixelProfile(
            PixelProfileError::SupportEncodingMismatch
        ))
    );
    let geometry_mismatch = encode_capabilities_with_profiles(
        &descriptor,
        Some((
            PixelMaskProfile {
                sensor_width: 640,
                ..mask
            },
            wire::PixelMaskSupport::Supported,
            wire::PixelMaskEncodingKind::RowMajorCode,
            1,
        )),
        Some(detection),
    )?;
    assert_eq!(
        decode_device_capabilities(&geometry_mismatch),
        Err(ConfigurationError::InvalidField(
            "hot-pixel profile geometry"
        ))
    );
    Ok(())
}

#[test]
fn capabilities_decode_propagates_unknown_pixel_profile_discriminants()
-> Result<(), Box<dyn std::error::Error>> {
    let descriptor = evk4_device_capabilities(NATIVE_DRIVER_VERSION, None)?;
    let mask = EVK4_PIXEL_MASK_PROFILE;
    let detection = EVK4_HOT_PIXEL_PROFILE.detection;
    for (support, encoding, expected_enum) in [
        (
            wire::raw::PixelMaskSupport::Supported,
            wire::raw::PixelMaskEncodingKind(250),
            "PixelMaskEncodingKind",
        ),
        (
            wire::raw::PixelMaskSupport(250),
            wire::raw::PixelMaskEncodingKind::RowMajorCode,
            "PixelMaskSupport",
        ),
    ] {
        let packet = encode_capabilities_with_raw_profiles(
            &descriptor,
            Some((mask, support, encoding, 1)),
            Some(detection),
        )?;
        assert_eq!(
            decode_device_capabilities(&packet),
            Err(ConfigurationError::Field(FieldError::new(
                FieldIdentity::HotPixelProfile,
                FieldProblem::UnknownEnum(crate::UnknownWireEnum {
                    enum_name: expected_enum,
                    raw: 250,
                }),
            )))
        );
    }
    Ok(())
}

#[test]
fn capability_value_comparison_rejects_wrong_and_unknown_union_tags()
-> Result<(), Box<dyn std::error::Error>> {
    let mut builder = FlatBufferBuilder::new();
    let minimum = wire::UInt64Value::create(&mut builder, &wire::UInt64ValueArgs { value: 0 });
    let maximum = wire::UInt64Value::create(
        &mut builder,
        &wire::UInt64ValueArgs {
            value: u64::from(u8::MAX),
        },
    );
    let bounds = wire::AttributeBounds::create(
        &mut builder,
        &wire::AttributeBoundsArgs {
            knowledge: wire::ConstraintKnowledge::Known.into(),
            provenance: wire::ConstraintProvenance::DeviceReadback.into(),
            minimum_type: wire::AttributeValue::UInt64Value,
            minimum: Some(minimum.as_union_value()),
            maximum_type: wire::AttributeValue::UInt64Value,
            maximum: Some(maximum.as_union_value()),
            tuple_length: 0,
            minimum_provenance: wire::ConstraintProvenance::DeviceReadback.into(),
            maximum_provenance: wire::ConstraintProvenance::DeviceReadback.into(),
        },
    );
    builder.finish(bounds, None);
    let bounds = flatbuffers::root::<wire::AttributeBounds<'_>>(builder.finished_data())?;
    assert_eq!(
        decode_capability_value(
            FieldIdentity::BoundsMinimum,
            bounds.minimum_type(),
            bounds.minimum(),
        )?,
        CapabilityValue::UInt64(0)
    );
    assert_eq!(
        decode_capability_value(
            FieldIdentity::BoundsMaximum,
            bounds.maximum_type(),
            bounds.maximum(),
        )?,
        CapabilityValue::UInt64(u64::from(u8::MAX))
    );
    assert_eq!(
        decode_capability_value_expected(
            FieldIdentity::BoundsMinimum,
            CapabilityValueKind::Int16,
            bounds.minimum_type(),
            bounds.minimum(),
        ),
        Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::BoundsMinimum,
            FieldProblem::WrongUnionTag {
                expected: wire::AttributeValue::Int16Value,
                actual: wire::AttributeValue::UInt64Value,
            },
        )))
    );
    assert_eq!(
        decode_capability_value(
            FieldIdentity::BoundsMaximum,
            wire::AttributeValue(250),
            bounds.maximum(),
        ),
        Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::BoundsMaximum,
            FieldProblem::UnknownUnionTag(wire::AttributeValue(250)),
        )))
    );
    assert_eq!(
        decode_capability_value(
            FieldIdentity::BoundsMinimum,
            wire::AttributeValue::Int16Value,
            None,
        ),
        Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::BoundsMinimum,
            FieldProblem::MissingUnionPayload(wire::AttributeValue::Int16Value),
        )))
    );
    Ok(())
}

#[test]
fn capability_values_encode_decode_every_union_kind_and_reject_wrong_or_unknown_tags()
-> Result<(), Box<dyn std::error::Error>> {
    let samples = [
        CapabilityValue::Int16(-7),
        CapabilityValue::UInt16(7),
        CapabilityValue::UInt32(70_000),
        CapabilityValue::UInt64(70_000_000_000),
        CapabilityValue::Int64(-70_000_000_000),
        CapabilityValue::Float64(0.25),
        CapabilityValue::Boolean(true),
        CapabilityValue::Clock(wire::ClockValue::External),
        CapabilityValue::UInt64Vector(vec![1, 2, 3]),
        CapabilityValue::RateLimiter(RateLimiter {
            reference_period_us: 200,
            maximum_events_per_period: 4_000,
        }),
        CapabilityValue::String("fixture-value".into()),
        CapabilityValue::Connection(wire::ConnectionKind::UsbHigh),
    ];
    for (index, value) in samples.iter().enumerate() {
        let kind = value.kind();
        assert_eq!(
            CapabilityValueKind::from_wire_type(kind.wire_type()),
            Some(kind)
        );
        assert_eq!(
            CapabilityValueKind::from_union_tag(kind.union_tag()),
            Some(kind)
        );
        assert_eq!(
            index + 1,
            CapabilityValueKind::ALL
                .iter()
                .position(|item| *item == kind)
                .ok_or("capability value kind missing from ALL")?
                + 1
        );
        let bounds = CapabilityBounds {
            knowledge: wire::ConstraintKnowledge::Known,
            provenance: wire::ConstraintProvenance::DeviceReadback,
            minimum: Some((*value).clone()),
            maximum: Some((*value).clone()),
            tuple_length: 0,
            minimum_provenance: wire::ConstraintProvenance::DeviceReadback,
            maximum_provenance: wire::ConstraintProvenance::DeviceReadback,
        };
        let descriptor = AttributeCapabilityDescriptor::new(
            wire::AttributeId::DeviceSerial,
            "fixture",
            kind,
            wire::AttributeUnit::Unspecified,
            true,
            false,
            wire::DefaultProvenance::DriverFactory,
            Some((*value).clone()),
            false,
            bounds,
            wire::ChangeMode::ReadOnly,
            wire::ReadbackMode::Unavailable,
            None,
        )?;
        let mut builder = FlatBufferBuilder::new();
        let attribute = build_attribute(&mut builder, &descriptor)?;
        builder.finish(attribute, None);
        let table =
            flatbuffers::root::<wire::AttributeCapability<'_>>(builder.finished_data())?;
        assert_eq!(table.value_type(), kind.wire_type());
        assert_eq!(table.default_value_type(), kind.union_tag());
        assert_eq!(
            decode_capability_value_expected(
                FieldIdentity::DefaultValue,
                kind,
                table.default_value_type(),
                table.default_value(),
            )?,
            *value
        );
        let bounds = table.bounds().ok_or("bounds fixture")?;
        for (field, tag, payload, expected) in [
            (
                FieldIdentity::BoundsMinimum,
                bounds.minimum_type(),
                bounds.minimum(),
                value,
            ),
            (
                FieldIdentity::BoundsMaximum,
                bounds.maximum_type(),
                bounds.maximum(),
                value,
            ),
        ] {
            let decoded = decode_capability_value_expected(field, kind, tag, payload)?;
            assert_eq!(&decoded, expected);
        }
        let wrong = *CapabilityValueKind::ALL
            .get((index + 1) % CapabilityValueKind::ALL.len())
            .ok_or("capability value kind fixture")?;
        assert_eq!(
            decode_capability_value_expected(
                FieldIdentity::BoundsMinimum,
                kind,
                wrong.union_tag(),
                table.default_value(),
            ),
            Err(ConfigurationError::Field(FieldError::new(
                FieldIdentity::BoundsMinimum,
                FieldProblem::WrongUnionTag {
                    expected: kind.union_tag(),
                    actual: wrong.union_tag(),
                },
            )))
        );
        assert_eq!(
            decode_capability_value(
                FieldIdentity::BoundsMaximum,
                wire::AttributeValue(250),
                table.default_value(),
            ),
            Err(ConfigurationError::Field(FieldError::new(
                FieldIdentity::BoundsMaximum,
                FieldProblem::UnknownUnionTag(wire::AttributeValue(250)),
            )))
        );
    }
    assert_eq!(
        decode_capability_value_expected(
            FieldIdentity::BoundsMinimum,
            CapabilityValueKind::Int16,
            wire::AttributeValue::NONE,
            None,
        ),
        Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::BoundsMinimum,
            FieldProblem::WrongUnionTag {
                expected: wire::AttributeValue::Int16Value,
                actual: wire::AttributeValue::NONE,
            },
        )))
    );
    Ok(())
}

#[test]
fn capability_descriptors_reject_nonfinite_floats_oversized_strings_and_wrong_types()
-> Result<(), Box<dyn std::error::Error>> {
    let bounds = CapabilityBounds {
        knowledge: wire::ConstraintKnowledge::Unknown,
        provenance: wire::ConstraintProvenance::Unknown,
        minimum: None,
        maximum: None,
        tuple_length: 0,
        minimum_provenance: wire::ConstraintProvenance::Unknown,
        maximum_provenance: wire::ConstraintProvenance::Unknown,
    };
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            AttributeCapabilityDescriptor::new(
                wire::AttributeId::TemperatureCelsius,
                "temperature_celsius",
                CapabilityValueKind::Float64,
                wire::AttributeUnit::Celsius,
                true,
                false,
                wire::DefaultProvenance::NoDefault,
                Some(CapabilityValue::Float64(value)),
                false,
                bounds.clone(),
                wire::ChangeMode::ReadOnly,
                wire::ReadbackMode::Unavailable,
                None,
            ),
            Err(ConfigurationError::Field(FieldError::new(
                FieldIdentity::DefaultValue,
                FieldProblem::NonFiniteFloat64,
            )))
        );
    }
    let oversized = "x".repeat(MAX_CAPABILITY_STRING_BYTES + 1);
    assert_eq!(
        AttributeCapabilityDescriptor::new(
            wire::AttributeId::DeviceSerial,
            "serial",
            CapabilityValueKind::String,
            wire::AttributeUnit::Unspecified,
            true,
            false,
            wire::DefaultProvenance::NoDefault,
            Some(CapabilityValue::String(oversized.clone())),
            false,
            bounds.clone(),
            wire::ChangeMode::ReadOnly,
            wire::ReadbackMode::Unavailable,
            None,
        ),
        Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::DefaultValue,
            FieldProblem::StringTooLong {
                actual: oversized.len(),
                maximum: MAX_CAPABILITY_STRING_BYTES,
            },
        )))
    );
    assert_eq!(
        AttributeCapabilityDescriptor::new(
            wire::AttributeId::TemperatureCelsius,
            "temperature_celsius",
            CapabilityValueKind::Float64,
            wire::AttributeUnit::Celsius,
            true,
            false,
            wire::DefaultProvenance::NoDefault,
            Some(CapabilityValue::Boolean(true)),
            false,
            bounds,
            wire::ChangeMode::ReadOnly,
            wire::ReadbackMode::Unavailable,
            None,
        ),
        Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::DefaultValue,
            FieldProblem::ValueTypeMismatch {
                expected: wire::AttributeValueType::Float64,
                actual: wire::AttributeValueType::Boolean,
            },
        )))
    );
    let descriptor = evk4_device_capabilities(NATIVE_DRIVER_VERSION, None)?;
    for (value, id, field, problem) in [
        (
            CapabilityValue::Float64(f64::NAN),
            wire::AttributeId::IteratorTimeout,
            FieldIdentity::DefaultValue,
            FieldProblem::NonFiniteFloat64,
        ),
        (
            CapabilityValue::String("x".repeat(MAX_CAPABILITY_STRING_BYTES + 1)),
            wire::AttributeId::DeviceSerial,
            FieldIdentity::DefaultValue,
            FieldProblem::StringTooLong {
                actual: MAX_CAPABILITY_STRING_BYTES + 1,
                maximum: MAX_CAPABILITY_STRING_BYTES,
            },
        ),
    ] {
        let mut invalid = descriptor.clone();
        let attribute = invalid
            .attributes
            .iter_mut()
            .find(|attribute| attribute.id == id)
            .ok_or("attribute fixture")?;
        attribute.default_value = Some(value);
        let expected = ConfigurationError::Field(FieldError::new(field, problem));
        assert_eq!(
            validate_device_capabilities(&invalid),
            Err(expected.clone())
        );
        assert_eq!(encode_device_capabilities(&invalid), Err(expected));
    }
    let mut invalid = descriptor.clone();
    let attribute = invalid
        .attributes
        .iter_mut()
        .find(|attribute| attribute.id == wire::AttributeId::DeviceSerial)
        .ok_or("attribute fixture")?;
    attribute.default_value = Some(CapabilityValue::Boolean(true));
    assert_eq!(
        validate_device_capabilities(&invalid),
        Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::DefaultValue,
            FieldProblem::ValueTypeMismatch {
                expected: wire::AttributeValueType::String,
                actual: wire::AttributeValueType::Boolean,
            },
        )))
    );
    Ok(())
}

#[test]
fn attribute_descriptor_constructor_and_setters_enforce_consistency_invariants()
-> Result<(), Box<dyn std::error::Error>> {
    let unknown_bounds = CapabilityBounds {
        knowledge: wire::ConstraintKnowledge::Unknown,
        provenance: wire::ConstraintProvenance::Unknown,
        minimum: None,
        maximum: None,
        tuple_length: 0,
        minimum_provenance: wire::ConstraintProvenance::Unknown,
        maximum_provenance: wire::ConstraintProvenance::Unknown,
    };
    let known_bounds =
        |minimum: Option<CapabilityValue>, maximum: Option<CapabilityValue>| CapabilityBounds {
            knowledge: wire::ConstraintKnowledge::Known,
            provenance: wire::ConstraintProvenance::DeviceReadback,
            minimum,
            maximum,
            tuple_length: 0,
            minimum_provenance: wire::ConstraintProvenance::DeviceReadback,
            maximum_provenance: wire::ConstraintProvenance::DeviceReadback,
        };
    for (default_value, default_is_absent) in
        [(Some(CapabilityValue::Int16(1)), true), (None, false)]
    {
        assert_eq!(
            AttributeCapabilityDescriptor::new(
                wire::AttributeId::BiasPr,
                "biases.pr",
                CapabilityValueKind::Int16,
                wire::AttributeUnit::Unspecified,
                false,
                true,
                wire::DefaultProvenance::DriverCompiledConfiguration,
                default_value,
                default_is_absent,
                unknown_bounds.clone(),
                wire::ChangeMode::LiveUpdate,
                wire::ReadbackMode::ApplicationShadow,
                None,
            ),
            Err(ConfigurationError::Field(FieldError::new(
                FieldIdentity::DefaultValue,
                FieldProblem::Invalid,
            )))
        );
    }
    assert_eq!(
        AttributeCapabilityDescriptor::new(
            wire::AttributeId::BiasPr,
            "biases.pr",
            CapabilityValueKind::Int16,
            wire::AttributeUnit::Unspecified,
            false,
            true,
            wire::DefaultProvenance::NoDefault,
            Some(CapabilityValue::Int16(1)),
            false,
            unknown_bounds.clone(),
            wire::ChangeMode::LiveUpdate,
            wire::ReadbackMode::ApplicationShadow,
            None,
        ),
        Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::DefaultProvenance,
            FieldProblem::Invalid,
        )))
    );
    for bounds in [
        known_bounds(Some(CapabilityValue::Int16(0)), None),
        CapabilityBounds {
            minimum: Some(CapabilityValue::Int16(0)),
            maximum: Some(CapabilityValue::Int16(1)),
            ..unknown_bounds.clone()
        },
        CapabilityBounds {
            tuple_length: 1,
            ..unknown_bounds.clone()
        },
    ] {
        assert_eq!(
            AttributeCapabilityDescriptor::new(
                wire::AttributeId::BiasPr,
                "biases.pr",
                CapabilityValueKind::Int16,
                wire::AttributeUnit::Unspecified,
                false,
                false,
                wire::DefaultProvenance::NoDefault,
                None,
                true,
                bounds,
                wire::ChangeMode::ReadOnly,
                wire::ReadbackMode::Unavailable,
                None,
            ),
            Err(ConfigurationError::Field(FieldError::new(
                FieldIdentity::Bounds,
                FieldProblem::Invalid,
            )))
        );
    }
    for (minimum, maximum, field) in [
        (
            CapabilityValue::Float64(f64::NAN),
            CapabilityValue::Float64(1.0),
            FieldIdentity::BoundsMinimum,
        ),
        (
            CapabilityValue::Float64(0.0),
            CapabilityValue::Float64(f64::INFINITY),
            FieldIdentity::BoundsMaximum,
        ),
    ] {
        let expected =
            ConfigurationError::Field(FieldError::new(field, FieldProblem::NonFiniteFloat64));
        assert_eq!(
            AttributeCapabilityDescriptor::new(
                wire::AttributeId::TemperatureCelsius,
                "temperature_celsius",
                CapabilityValueKind::Float64,
                wire::AttributeUnit::Celsius,
                true,
                false,
                wire::DefaultProvenance::NoDefault,
                None,
                true,
                known_bounds(Some(minimum), Some(maximum)),
                wire::ChangeMode::ReadOnly,
                wire::ReadbackMode::Unavailable,
                None,
            ),
            Err(expected)
        );
    }
    let oversized = "x".repeat(MAX_CAPABILITY_STRING_BYTES + 1);
    for (minimum, maximum, field) in [
        (
            CapabilityValue::String(oversized.clone()),
            CapabilityValue::String("ok".into()),
            FieldIdentity::BoundsMinimum,
        ),
        (
            CapabilityValue::String("ok".into()),
            CapabilityValue::String(oversized.clone()),
            FieldIdentity::BoundsMaximum,
        ),
    ] {
        let expected = ConfigurationError::Field(FieldError::new(
            field,
            FieldProblem::StringTooLong {
                actual: oversized.len(),
                maximum: MAX_CAPABILITY_STRING_BYTES,
            },
        ));
        assert_eq!(
            AttributeCapabilityDescriptor::new(
                wire::AttributeId::DeviceSerial,
                "serial",
                CapabilityValueKind::String,
                wire::AttributeUnit::Unspecified,
                true,
                false,
                wire::DefaultProvenance::NoDefault,
                None,
                true,
                known_bounds(Some(minimum), Some(maximum)),
                wire::ChangeMode::ReadOnly,
                wire::ReadbackMode::Unavailable,
                None,
            ),
            Err(expected)
        );
    }
    let mut descriptor = AttributeCapabilityDescriptor::new(
        wire::AttributeId::DeviceSerial,
        "serial",
        CapabilityValueKind::String,
        wire::AttributeUnit::Unspecified,
        true,
        false,
        wire::DefaultProvenance::NoDefault,
        None,
        true,
        unknown_bounds.clone(),
        wire::ChangeMode::ReadOnly,
        wire::ReadbackMode::Unavailable,
        None,
    )?;
    let original = descriptor.clone();
    assert_eq!(
        descriptor.set_default(
            wire::DefaultProvenance::NoDefault,
            Some(CapabilityValue::String("present".into())),
        ),
        Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::DefaultProvenance,
            FieldProblem::Invalid,
        )))
    );
    assert_eq!(descriptor, original);
    assert_eq!(
        descriptor.set_bounds(known_bounds(
            Some(CapabilityValue::String(oversized.clone())),
            Some(CapabilityValue::String("ok".into())),
        )),
        Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::BoundsMinimum,
            FieldProblem::StringTooLong {
                actual: oversized.len(),
                maximum: MAX_CAPABILITY_STRING_BYTES,
            },
        )))
    );
    assert_eq!(descriptor, original);
    descriptor.set_default(
        wire::DefaultProvenance::DriverFactory,
        Some(CapabilityValue::String("ok".into())),
    )?;
    assert!(!descriptor.default_is_absent);
    assert_eq!(
        descriptor.default_provenance,
        wire::DefaultProvenance::DriverFactory
    );
    descriptor.set_bounds(known_bounds(
        Some(CapabilityValue::String("a".into())),
        Some(CapabilityValue::String("z".into())),
    ))?;
    assert_eq!(
        descriptor.bounds.knowledge,
        wire::ConstraintKnowledge::Known
    );
    Ok(())
}

#[test]
fn device_capabilities_reject_nonfinite_and_oversized_bounds()
-> Result<(), Box<dyn std::error::Error>> {
    let descriptor = evk4_device_capabilities(NATIVE_DRIVER_VERSION, None)?;
    let mut nonfinite = descriptor.clone();
    nonfinite
        .attributes
        .iter_mut()
        .find(|attribute| attribute.id == wire::AttributeId::IteratorTimeout)
        .ok_or("attribute fixture")?
        .bounds = CapabilityBounds {
        knowledge: wire::ConstraintKnowledge::Known,
        provenance: wire::ConstraintProvenance::DeviceReadback,
        minimum: Some(CapabilityValue::Float64(f64::NAN)),
        maximum: Some(CapabilityValue::Float64(0.5)),
        tuple_length: 0,
        minimum_provenance: wire::ConstraintProvenance::DeviceReadback,
        maximum_provenance: wire::ConstraintProvenance::DeviceReadback,
    };
    let expected = ConfigurationError::Field(FieldError::new(
        FieldIdentity::BoundsMinimum,
        FieldProblem::NonFiniteFloat64,
    ));
    assert_eq!(
        validate_device_capabilities(&nonfinite),
        Err(expected.clone())
    );
    assert_eq!(encode_device_capabilities(&nonfinite), Err(expected));
    let oversized = "x".repeat(MAX_CAPABILITY_STRING_BYTES + 1);
    let mut long = descriptor;
    long.attributes
        .iter_mut()
        .find(|attribute| attribute.id == wire::AttributeId::DeviceSerial)
        .ok_or("attribute fixture")?
        .bounds = CapabilityBounds {
        knowledge: wire::ConstraintKnowledge::Known,
        provenance: wire::ConstraintProvenance::DeviceReadback,
        minimum: Some(CapabilityValue::String("ok".into())),
        maximum: Some(CapabilityValue::String(oversized.clone())),
        tuple_length: 0,
        minimum_provenance: wire::ConstraintProvenance::DeviceReadback,
        maximum_provenance: wire::ConstraintProvenance::DeviceReadback,
    };
    let expected = ConfigurationError::Field(FieldError::new(
        FieldIdentity::BoundsMaximum,
        FieldProblem::StringTooLong {
            actual: oversized.len(),
            maximum: MAX_CAPABILITY_STRING_BYTES,
        },
    ));
    assert_eq!(validate_device_capabilities(&long), Err(expected.clone()));
    assert_eq!(encode_device_capabilities(&long), Err(expected));
    Ok(())
}

#[test]
fn capability_values_reject_unknown_clock_and_connection_inner_discriminants()
-> Result<(), Box<dyn std::error::Error>> {
    #[derive(Clone, Copy)]
    enum UnknownInnerTag {
        Clock,
        Connection,
    }
    for (inner, tag, kind, expected_enum_name) in [
        (
            UnknownInnerTag::Clock,
            wire::AttributeValue::ClockValueData,
            CapabilityValueKind::Clock,
            "ClockValue",
        ),
        (
            UnknownInnerTag::Connection,
            wire::AttributeValue::ConnectionValue,
            CapabilityValueKind::Connection,
            "ConnectionKind",
        ),
    ] {
        let mut builder = FlatBufferBuilder::new();
        let payload = match inner {
            UnknownInnerTag::Clock => wire::ClockValueData::create(
                &mut builder,
                &wire::ClockValueDataArgs {
                    value: wire::raw::ClockValue(250),
                },
            )
            .as_union_value(),
            UnknownInnerTag::Connection => wire::ConnectionValue::create(
                &mut builder,
                &wire::ConnectionValueArgs {
                    value: wire::raw::ConnectionKind(250),
                },
            )
            .as_union_value(),
        };
        let attribute = wire::AttributeCapability::create(
            &mut builder,
            &wire::AttributeCapabilityArgs {
                default_value_type: tag,
                default_value: Some(payload),
                ..Default::default()
            },
        );
        builder.finish(attribute, None);
        let table =
            flatbuffers::root::<wire::AttributeCapability<'_>>(builder.finished_data())?;
        assert_eq!(
            decode_capability_value_expected(
                FieldIdentity::DefaultValue,
                kind,
                table.default_value_type(),
                table.default_value(),
            ),
            Err(ConfigurationError::Field(FieldError::new(
                FieldIdentity::DefaultValue,
                FieldProblem::UnknownEnum(crate::UnknownWireEnum {
                    enum_name: expected_enum_name,
                    raw: 250,
                }),
            )))
        );
    }
    Ok(())
}

#[test]
fn device_capabilities_decode_rejects_wrong_and_absent_bounds_tags()
-> Result<(), Box<dyn std::error::Error>> {
    let descriptor = evk4_device_capabilities(NATIVE_DRIVER_VERSION, None)?;
    let wrong_tag = encode_capabilities_with_first_bounds(&descriptor, BoundsOverride::Wrong)?;
    assert_eq!(
        decode_device_capabilities(&wrong_tag),
        Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::BoundsMinimum,
            FieldProblem::WrongUnionTag {
                expected: wire::AttributeValue::Int16Value,
                actual: wire::AttributeValue::UInt64Value,
            },
        )))
    );
    let unknown_tag = encode_capabilities_with_first_bounds(&descriptor, BoundsOverride::Unknown)?;
    assert_eq!(
        decode_device_capabilities(&unknown_tag),
        Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::BoundsMinimum,
            FieldProblem::UnknownUnionTag(wire::AttributeValue(250)),
        )))
    );
    let absent_tag = encode_capabilities_with_first_bounds(&descriptor, BoundsOverride::Absent)?;
    assert_eq!(
        decode_device_capabilities(&absent_tag),
        Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::BoundsMinimum,
            FieldProblem::WrongUnionTag {
                expected: wire::AttributeValue::NONE,
                actual: wire::AttributeValue::Int16Value,
            },
        )))
    );
    let wrong_default =
        encode_capabilities_with_first_default_tag(&descriptor, wire::AttributeValue::UInt64Value)?;
    assert_eq!(
        decode_device_capabilities(&wrong_default),
        Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::DefaultValue,
            FieldProblem::WrongUnionTag {
                expected: wire::AttributeValue::Int16Value,
                actual: wire::AttributeValue::UInt64Value,
            },
        )))
    );
    assert_eq!(
        validate_absent_bounds_tags(
            wire::AttributeValue::Int16Value,
            false,
            wire::AttributeValue::NONE,
            false,
        ),
        Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::BoundsMinimum,
            FieldProblem::WrongUnionTag {
                expected: wire::AttributeValue::NONE,
                actual: wire::AttributeValue::Int16Value,
            },
        )))
    );
    assert_eq!(
        validate_absent_bounds_tags(
            wire::AttributeValue::NONE,
            false,
            wire::AttributeValue::UInt64Value,
            false,
        ),
        Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::BoundsMaximum,
            FieldProblem::WrongUnionTag {
                expected: wire::AttributeValue::NONE,
                actual: wire::AttributeValue::UInt64Value,
            },
        )))
    );
    assert_eq!(
        validate_absent_bounds_tags(
            wire::AttributeValue::NONE,
            true,
            wire::AttributeValue::NONE,
            false,
        ),
        Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::Bounds,
            FieldProblem::Invalid,
        )))
    );
    Ok(())
}

#[derive(Clone, Copy)]
enum BoundsOverride {
    Wrong,
    Unknown,
    Absent,
}

#[derive(Clone, Copy)]
enum FirstAttributeOverride {
    Bounds(BoundsOverride),
    WrongDefaultTag(wire::AttributeValue),
}

fn encode_capabilities_with_first_bounds(
    descriptor: &DeviceCapabilities,
    bounds_override: BoundsOverride,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    encode_capabilities_with_first_override(
        descriptor,
        FirstAttributeOverride::Bounds(bounds_override),
    )
}

fn encode_capabilities_with_first_default_tag(
    descriptor: &DeviceCapabilities,
    tag: wire::AttributeValue,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    encode_capabilities_with_first_override(
        descriptor,
        FirstAttributeOverride::WrongDefaultTag(tag),
    )
}

fn encode_capabilities_with_first_override(
    descriptor: &DeviceCapabilities,
    override_values: FirstAttributeOverride,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let first = descriptor
        .attributes
        .first()
        .ok_or("fixture first attribute missing")?;
    let mut builder = FlatBufferBuilder::new();
    let driver_name = builder.create_string(&descriptor.driver_name);
    let driver_version = builder.create_string(&descriptor.driver_version);
    let custom_bounds = match override_values {
        FirstAttributeOverride::Bounds(BoundsOverride::Wrong) => {
            let minimum =
                wire::UInt64Value::create(&mut builder, &wire::UInt64ValueArgs { value: 0 });
            let maximum = wire::Int16Value::create(
                &mut builder,
                &wire::Int16ValueArgs {
                    value: i16::from(u8::MAX),
                },
            );
            wire::AttributeBounds::create(
                &mut builder,
                &wire::AttributeBoundsArgs {
                    knowledge: wire::ConstraintKnowledge::Known.into(),
                    provenance: wire::ConstraintProvenance::DeviceReadback.into(),
                    minimum_type: wire::AttributeValue::UInt64Value,
                    minimum: Some(minimum.as_union_value()),
                    maximum_type: wire::AttributeValue::Int16Value,
                    maximum: Some(maximum.as_union_value()),
                    tuple_length: 0,
                    minimum_provenance: wire::ConstraintProvenance::DeviceReadback.into(),
                    maximum_provenance: wire::ConstraintProvenance::DeviceReadback.into(),
                },
            )
        }
        FirstAttributeOverride::Bounds(BoundsOverride::Unknown) => {
            let unknown_payload =
                wire::Int16Value::create(&mut builder, &wire::Int16ValueArgs { value: 0 });
            wire::AttributeBounds::create(
                &mut builder,
                &wire::AttributeBoundsArgs {
                    knowledge: wire::ConstraintKnowledge::Known.into(),
                    provenance: wire::ConstraintProvenance::DeviceReadback.into(),
                    minimum_type: wire::AttributeValue(250),
                    minimum: Some(unknown_payload.as_union_value()),
                    maximum_type: wire::AttributeValue::NONE,
                    maximum: None,
                    tuple_length: 0,
                    minimum_provenance: wire::ConstraintProvenance::DeviceReadback.into(),
                    maximum_provenance: wire::ConstraintProvenance::DeviceReadback.into(),
                },
            )
        }
        FirstAttributeOverride::Bounds(BoundsOverride::Absent) => {
            let absent_payload =
                wire::Int16Value::create(&mut builder, &wire::Int16ValueArgs { value: 0 });
            wire::AttributeBounds::create(
                &mut builder,
                &wire::AttributeBoundsArgs {
                    knowledge: wire::ConstraintKnowledge::Unknown.into(),
                    provenance: wire::ConstraintProvenance::Unknown.into(),
                    minimum_type: wire::AttributeValue::Int16Value,
                    minimum: Some(absent_payload.as_union_value()),
                    maximum_type: wire::AttributeValue::NONE,
                    maximum: None,
                    tuple_length: 0,
                    minimum_provenance: wire::ConstraintProvenance::Unknown.into(),
                    maximum_provenance: wire::ConstraintProvenance::Unknown.into(),
                },
            )
        }
        FirstAttributeOverride::WrongDefaultTag(_) => {
            let minimum = match first.bounds.minimum.as_ref() {
                Some(CapabilityValue::Int16(value)) => Some(
                    wire::Int16Value::create(
                        &mut builder,
                        &wire::Int16ValueArgs { value: *value },
                    )
                    .as_union_value(),
                ),
                Some(_) => {
                    return Err("fixture first attribute bounds must be Int16".into());
                }
                None => None,
            };
            let maximum = match first.bounds.maximum.as_ref() {
                Some(CapabilityValue::Int16(value)) => Some(
                    wire::Int16Value::create(
                        &mut builder,
                        &wire::Int16ValueArgs { value: *value },
                    )
                    .as_union_value(),
                ),
                Some(_) => {
                    return Err("fixture first attribute bounds must be Int16".into());
                }
                None => None,
            };
            wire::AttributeBounds::create(
                &mut builder,
                &wire::AttributeBoundsArgs {
                    knowledge: first.bounds.knowledge.into(),
                    provenance: first.bounds.provenance.into(),
                    minimum_type: minimum.as_ref().map_or(wire::AttributeValue::NONE, |_| {
                        wire::AttributeValue::Int16Value
                    }),
                    minimum,
                    maximum_type: maximum.as_ref().map_or(wire::AttributeValue::NONE, |_| {
                        wire::AttributeValue::Int16Value
                    }),
                    maximum,
                    tuple_length: first.bounds.tuple_length,
                    minimum_provenance: first.bounds.minimum_provenance.into(),
                    maximum_provenance: first.bounds.maximum_provenance.into(),
                },
            )
        }
    };
    let path = builder.create_string(&first.field_path);
    let dependency = first
        .dependency
        .as_deref()
        .map(|value| builder.create_string(value));
    let default = match override_values {
        FirstAttributeOverride::WrongDefaultTag(tag) => Some((
            tag,
            wire::UInt64Value::create(&mut builder, &wire::UInt64ValueArgs { value: 0 })
                .as_union_value(),
        )),
        FirstAttributeOverride::Bounds(_) => match first.default_value.as_ref() {
            Some(CapabilityValue::Int16(value)) => Some((
                wire::AttributeValue::Int16Value,
                wire::Int16Value::create(
                    &mut builder,
                    &wire::Int16ValueArgs { value: *value },
                )
                .as_union_value(),
            )),
            _ => {
                return Err("fixture first attribute must carry an Int16 default".into());
            }
        },
    };
    let first_attribute = wire::AttributeCapability::create(
        &mut builder,
        &wire::AttributeCapabilityArgs {
            id: first.id.into(),
            field_path: Some(path),
            value_type: first.value_type().into(),
            unit: first.unit.into(),
            readable: first.readable,
            writable: first.writable,
            default_provenance: first.default_provenance.into(),
            default_value_type: default
                .as_ref()
                .map_or(wire::AttributeValue::NONE, |item| item.0),
            default_value: default.map(|item| item.1),
            default_is_absent: first.default_is_absent,
            bounds: Some(custom_bounds),
            change_mode: first.change_mode.into(),
            readback_mode: first.readback_mode.into(),
            dependency,
        },
    );
    let mut attributes = vec![first_attribute];
    for attribute in descriptor.attributes.iter().skip(1) {
        attributes.push(build_attribute(&mut builder, attribute)?);
    }
    let attributes = builder.create_vector(&attributes);
    let features = descriptor
        .features
        .iter()
        .map(|(id, support)| {
            wire::FeatureCapability::create(
                &mut builder,
                &wire::FeatureCapabilityArgs {
                    id: (*id).into(),
                    support: (*support).into(),
                },
            )
        })
        .collect::<Vec<_>>();
    let features = builder.create_vector(&features);
    let payload = wire::DeviceCapabilities::create(
        &mut builder,
        &wire::DeviceCapabilitiesArgs {
            model: descriptor.model.into(),
            configuration_schema_version: descriptor.configuration_schema_version,
            driver_name: Some(driver_name),
            driver_version: Some(driver_version),
            width: descriptor.width,
            height: descriptor.height,
            readback_mode: descriptor.readback_mode.into(),
            attributes: Some(attributes),
            features: Some(features),
            mask_profile: None,
            detection_profile: None,
        },
    );
    let envelope = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: PROTOCOL_VERSION,
            payload_type: wire::Payload::DeviceCapabilities,
            payload: Some(payload.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    Ok(builder.finished_data().to_vec())
}

fn configuration_fixture() -> ConfigurationState {
    let requested = DeviceSensorConfiguration::default();
    ConfigurationState {
        session_generation: 41,
        request_id: 9,
        requested: requested.clone(),
        current: Some(requested.clone()),
        current_origin: wire::ValueOrigin::ApplicationShadow,
        applied: Some(requested),
        applied_origin: wire::ValueOrigin::ApplicationShadow,
        apply_status: wire::ApplyStatus::AppliedUnverified,
        readback_mode: wire::ReadbackMode::ApplicationShadow,
        acknowledged_request_id: 9,
        transport: TransportOptions::default(),
        visualization: VisualizationSettings::default(),
        recording: RecordingState {
            session_generation: 41,
            ..RecordingState::default()
        },
        error: None,
    }
}

#[test]
fn configuration_request_and_response_paths_validate_separately()
-> Result<(), Box<dyn std::error::Error>> {
    let mut invalid_sensor = configuration_fixture();
    invalid_sensor.requested.x_mask.pop();
    let packet = encode_configuration_state_with_versions(
        &invalid_sensor,
        PROTOCOL_VERSION,
        CONFIGURATION_SCHEMA_VERSION,
    )?;
    assert_eq!(
        decode_configuration_state_request(&packet)?,
        invalid_sensor
    );
    assert_eq!(
        decode_configuration_state(&packet, Some(41), Some(8), None),
        Err(ConfigurationError::InvalidMaskLength("x_mask"))
    );

    let mut invalid_transport = configuration_fixture();
    invalid_transport.transport.ring.ring_length = 0;
    let packet = encode_configuration_state_with_versions(
        &invalid_transport,
        PROTOCOL_VERSION,
        CONFIGURATION_SCHEMA_VERSION,
    )?;
    assert_eq!(
        decode_configuration_state_request(&packet),
        Err(ConfigurationError::InvalidField("ring configuration"))
    );
    assert_eq!(
        decode_configuration_state(&packet, Some(41), Some(8), None),
        Err(ConfigurationError::InvalidField("ring configuration"))
    );

    let mut invalid_generation = configuration_fixture();
    invalid_generation.recording.session_generation = 42;
    let packet = encode_configuration_state_with_versions(
        &invalid_generation,
        PROTOCOL_VERSION,
        CONFIGURATION_SCHEMA_VERSION,
    )?;
    assert_eq!(
        decode_configuration_state_request(&packet),
        Err(ConfigurationError::InvalidGeneration)
    );
    assert_eq!(
        decode_configuration_state(&packet, Some(41), Some(8), None),
        Err(ConfigurationError::InvalidGeneration)
    );
    Ok(())
}

#[test]
fn configuration_decode_requires_mandatory_submessages() {
    let mut builder = FlatBufferBuilder::new();
    let biases = wire::Biases::create(&mut builder, &wire::BiasesArgs::default());
    let sensor = wire::DeviceSensorConfiguration::create(
        &mut builder,
        &wire::DeviceSensorConfigurationArgs {
            biases: Some(biases),
            x_mask: None,
            y_mask: None,
            pixel_mask: None,
            ..Default::default()
        },
    );
    let state = wire::ConfigurationState::create(
        &mut builder,
        &wire::ConfigurationStateArgs {
            model: wire::DeviceModel::PropheseeEvk4.into(),
            configuration_schema_version: CONFIGURATION_SCHEMA_VERSION,
            session_generation: 1,
            request_id: 1,
            requested: Some(sensor),
            ..Default::default()
        },
    );
    let envelope = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: PROTOCOL_VERSION,
            payload_type: wire::Payload::ConfigurationState,
            payload: Some(state.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    let packet = builder.finished_data();
    assert_eq!(
        decode_configuration_state_request(packet),
        Err(ConfigurationError::InvalidField("missing x_mask"))
    );
    assert_eq!(
        decode_configuration_state(packet, None, None, None),
        Err(ConfigurationError::InvalidField("missing x_mask"))
    );
}

#[test]
fn bias_field_mappings_are_table_driven_for_every_variant() {
    let table = [
        (BiasField::Pr, 1, "pr"),
        (BiasField::Fo, 2, "fo"),
        (BiasField::Hpf, 3, "hpf"),
        (BiasField::DiffOn, 4, "diff_on"),
        (BiasField::Diff, 5, "diff"),
        (BiasField::DiffOff, 6, "diff_off"),
        (BiasField::Inv, 7, "inv"),
        (BiasField::Refr, 8, "refr"),
        (BiasField::Reqpuy, 9, "reqpuy"),
        (BiasField::Reqpux, 10, "reqpux"),
        (BiasField::Sendreqpdy, 11, "sendreqpdy"),
        (BiasField::Unknown1, 12, "unknown_1"),
        (BiasField::Unknown2, 13, "unknown_2"),
    ];
    for (field, number, name) in table {
        assert_eq!(field.attribute_number(), number);
        assert_eq!(field.name(), name);
        assert_eq!(BiasField::from_attribute_number(number), Some(field));
    }
    assert_eq!(BiasField::ALL.len(), table.len());
    for number in 0..=u16::MAX {
        assert_eq!(
            BiasField::from_attribute_number(number).is_some(),
            (1..=13).contains(&number)
        );
    }
}

#[test]
fn sensor_validation_rejects_y_mask_trailing_bits_and_rate_bounds()
-> Result<(), Box<dyn std::error::Error>> {
    let mut invalid = DeviceSensorConfiguration::default();
    *invalid
        .y_mask
        .get_mut(11)
        .ok_or("y_mask word 11 fixture")? |= 1 << 16;
    assert_eq!(
        validate_sensor_configuration(&invalid, None),
        Err(ConfigurationError::BoundsViolation(
            "y_mask.sensor_geometry"
        ))
    );
    let mut valid = DeviceSensorConfiguration::default();
    *valid.y_mask.get_mut(11).ok_or("y_mask word 11 fixture")? = 0xFFFF;
    assert_eq!(validate_sensor_configuration(&valid, None), Ok(()));
    let invalid_rate = DeviceSensorConfiguration {
        rate_limiter: Some(RateLimiter {
            reference_period_us: 0,
            maximum_events_per_period: 1,
        }),
        ..Default::default()
    };
    assert_eq!(
        validate_sensor_configuration(&invalid_rate, None),
        Err(ConfigurationError::BoundsViolation(
            "rate_limiter.reference_period_us"
        ))
    );
    let oversized_rate = DeviceSensorConfiguration {
        rate_limiter: Some(RateLimiter {
            reference_period_us: 200,
            maximum_events_per_period: MAX_RATE_LIMITER_EVENTS + 1,
        }),
        ..Default::default()
    };
    assert_eq!(
        validate_sensor_configuration(&oversized_rate, None),
        Err(ConfigurationError::BoundsViolation(
            "rate_limiter.maximum_events_per_period"
        ))
    );
    let maximum_rate = DeviceSensorConfiguration {
        rate_limiter: Some(RateLimiter {
            reference_period_us: MAX_RATE_LIMITER_PERIOD_US,
            maximum_events_per_period: MAX_RATE_LIMITER_EVENTS,
        }),
        ..DeviceSensorConfiguration::default()
    };
    assert_eq!(validate_sensor_configuration(&maximum_rate, None), Ok(()));
    let detailed = match validate_sensor_configuration_detailed(&oversized_rate, None) {
        Err(error) => error,
        Ok(()) => return Err("oversized rate fixture must fail validation".into()),
    };
    assert_eq!(
        detailed,
        SensorConfigurationValidationError::RateLimiterEventCountOutOfBounds {
            maximum_events_per_period: MAX_RATE_LIMITER_EVENTS + 1,
            maximum: MAX_RATE_LIMITER_EVENTS,
        }
    );
    Ok(())
}

#[test]
fn bias_field_descriptors_and_unknown_identifiers_are_typed() {
    for field in BiasField::ALL {
        let descriptor = field.descriptor();
        assert_eq!(descriptor.field, field);
        assert_eq!(descriptor.id, field.id());
        assert_eq!(BiasField::from_attribute_id(field.id()), Some(field));
        assert_eq!(
            BiasField::from_attribute_number(field.attribute_number()),
            Some(field)
        );
        assert_eq!(BiasField::from_name(field.key()), Some(field));
        assert_eq!(field.key(), field.name());
        assert_eq!(descriptor.path, field.path());
        assert_eq!(descriptor.key, field.key());
        assert_eq!(descriptor.label, field.label());
        assert!(!field.label().is_empty());
        assert!(!field.context_label().is_empty());
        assert!(!field.semantics().is_empty());
    }
    assert_eq!(BiasField::from_attribute_number(0), None);
    assert_eq!(BiasField::from_attribute_number(14), None);
    assert_eq!(BiasField::from_attribute_id(wire::AttributeId::XMask), None);
    assert_eq!(BiasField::from_name("not_a_bias"), None);
}

#[test]
fn bias_bounds_validate_with_field_identity_and_skip_missing_fields()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(BiasBounds::new(2, 1), Err(BiasBoundsError));
    let bounds = BiasBounds::new(-2, 2)?;
    assert!(bounds.contains(-2));
    assert!(bounds.contains(2));
    assert!(!bounds.contains(3));
    assert_eq!(bounds.minimum(), -2);
    assert_eq!(bounds.maximum(), 2);

    let mut config = DeviceSensorConfiguration::default();
    config.biases.pr = 7;
    let empty = BiasBoundsTable::new();
    assert_eq!(validate_sensor_configuration(&config, Some(&empty)), Ok(()));

    let mut tight = BiasBoundsTable::new();
    tight.insert(BiasField::Pr, bounds);
    assert_eq!(
        validate_sensor_configuration(&config, Some(&tight)),
        Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::Bias(BiasField::Pr),
            FieldProblem::OutOfBounds {
                minimum: -2,
                maximum: 2,
                actual: 7,
            },
        )))
    );
    Ok(())
}

#[test]
fn bias_descriptor_validation_reports_typed_field_errors()
-> Result<(), Box<dyn std::error::Error>> {
    let descriptor = evk4_device_capabilities(NATIVE_DRIVER_VERSION, None)?;
    let mut invalid = descriptor.clone();
    invalid
        .attributes
        .iter_mut()
        .find(|attribute| attribute.id == wire::AttributeId::BiasDiffOn)
        .ok_or("attribute fixture")?
        .bounds
        .maximum = Some(CapabilityValue::Int16(254));
    assert_eq!(
        validate_device_capabilities(&invalid),
        Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::Bias(BiasField::DiffOn),
            FieldProblem::InvalidBounds,
        )))
    );
    let mut invalid = descriptor;
    invalid
        .attributes
        .iter_mut()
        .find(|attribute| attribute.id == wire::AttributeId::BiasFo)
        .ok_or("attribute fixture")?
        .bounds = CapabilityBounds {
        knowledge: wire::ConstraintKnowledge::Known,
        provenance: wire::ConstraintProvenance::DeviceReadback,
        minimum: Some(CapabilityValue::Int16(5)),
        maximum: Some(CapabilityValue::Int16(1)),
        tuple_length: 0,
        minimum_provenance: wire::ConstraintProvenance::DeviceReadback,
        maximum_provenance: wire::ConstraintProvenance::DeviceReadback,
    };
    assert_eq!(
        validate_device_capabilities(&invalid),
        Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::Bias(BiasField::Fo),
            FieldProblem::InvalidBounds,
        )))
    );
    let mut conflicting = BiasBoundsTable::new();
    conflicting.insert(BiasField::DiffOn, BiasBounds::new(0, 1)?);
    assert_eq!(
        evk4_device_capabilities(NATIVE_DRIVER_VERSION, Some(&conflicting)),
        Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::Bias(BiasField::DiffOn),
            FieldProblem::InvalidBounds,
        )))
    );
    Ok(())
}

#[test]
fn native_driver_profile_constants_preserve_provenance_strings()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(NATIVE_DRIVER_NAME, "neuromorphic_drivers");
    assert_eq!(NATIVE_DRIVER_VERSION, "0.17.0");
    assert_eq!(NATIVE_DECODER_IDENTITY, "neuromorphic-drivers-0.17.0-evt3");
    assert_eq!(NATIVE_DRIVER_PROFILE.name, NATIVE_DRIVER_NAME);
    assert_eq!(NATIVE_DRIVER_PROFILE.version, NATIVE_DRIVER_VERSION);
    assert_eq!(
        NATIVE_DRIVER_PROFILE.decoder_identity,
        NATIVE_DECODER_IDENTITY
    );
    assert!(NATIVE_DRIVER_PROFILE.matches(NATIVE_DRIVER_NAME, NATIVE_DRIVER_VERSION));
    assert!(!NATIVE_DRIVER_PROFILE.matches(NATIVE_DRIVER_NAME, PYTHON_DRIVER_VERSION));
    assert_eq!(
        DEVICE_CAPABILITY_ATTRIBUTE_COUNT,
        wire::AttributeId::ALL
            .iter()
            .filter(|id| **id != wire::AttributeId::Unknown)
            .count()
    );
    assert_eq!(DEVICE_CAPABILITY_FEATURE_COUNT, wire::FeatureId::ALL.len());
    let descriptor = evk4_device_capabilities(NATIVE_DRIVER_VERSION, None)?;
    assert_eq!(descriptor.driver_name, NATIVE_DRIVER_NAME);
    assert_eq!(descriptor.driver_version, NATIVE_DRIVER_VERSION);
    assert_eq!(
        descriptor.attributes.len(),
        DEVICE_CAPABILITY_ATTRIBUTE_COUNT
    );
    assert_eq!(descriptor.features.len(), DEVICE_CAPABILITY_FEATURE_COUNT);
    Ok(())
}
