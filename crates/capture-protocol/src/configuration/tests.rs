use super::*;
use crate::configuration::capabilities::{build_attribute, capability_value_matches};
use crate::configuration::validation::bias_attribute_name;
use crate::pixel_profile::HotPixelProfileState;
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
) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let driver_name = builder.create_string(&descriptor.driver_name);
    let driver_version = builder.create_string(&descriptor.driver_version);
    let attributes = descriptor
        .attributes
        .iter()
        .map(|attribute| build_attribute(&mut builder, attribute).unwrap())
        .collect::<Vec<_>>();
    let attributes = builder.create_vector(&attributes);
    let features = descriptor
        .features
        .iter()
        .map(|(id, support)| {
            wire::FeatureCapability::create(
                &mut builder,
                &wire::FeatureCapabilityArgs {
                    id: *id,
                    support: *support,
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
            model: descriptor.model,
            configuration_schema_version: descriptor.configuration_schema_version,
            driver_name: Some(driver_name),
            driver_version: Some(driver_version),
            width: descriptor.width,
            height: descriptor.height,
            readback_mode: descriptor.readback_mode,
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
    builder.finished_data().to_vec()
}

#[test]
fn evk4_capabilities_carry_the_named_hot_pixel_profile() {
    let descriptor = evk4_device_capabilities(NATIVE_DRIVER_VERSION, None).unwrap();
    assert_eq!(
        descriptor.hot_pixel_profile,
        HotPixelProfileState::Active(EVK4_HOT_PIXEL_PROFILE)
    );
    let packet = encode_device_capabilities(&descriptor).unwrap();
    assert_eq!(decode_device_capabilities(&packet).unwrap(), descriptor);
}

#[test]
fn evk3_capabilities_carry_an_explicit_unsupported_mask_profile() {
    let descriptor = evk3_hd_device_capabilities(NATIVE_DRIVER_VERSION).unwrap();
    assert!(matches!(
        descriptor.hot_pixel_profile,
        HotPixelProfileState::Unsupported { .. }
    ));
    let packet = encode_device_capabilities(&descriptor).unwrap();
    assert_eq!(decode_device_capabilities(&packet).unwrap(), descriptor);
}

#[test]
fn legacy_capabilities_without_profiles_decode_as_legacy() {
    let descriptor = evk4_device_capabilities(NATIVE_DRIVER_VERSION, None).unwrap();
    let packet = encode_capabilities_with_profiles(&descriptor, None, None);
    let decoded = decode_device_capabilities(&packet).unwrap();
    assert_eq!(decoded.hot_pixel_profile, HotPixelProfileState::Legacy);
    assert_eq!(decoded.attributes, descriptor.attributes);
    assert_eq!(decoded.features, descriptor.features);
    assert_eq!(decoded.width, descriptor.width);
    assert_eq!(decoded.height, descriptor.height);
}

#[test]
fn capabilities_reject_unpaired_or_inconsistent_profiles() {
    let descriptor = evk4_device_capabilities(NATIVE_DRIVER_VERSION, None).unwrap();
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
    );
    assert_eq!(
        decode_device_capabilities(&missing_detection),
        Err(ConfigurationError::InvalidField("hot-pixel profile"))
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
    );
    assert_eq!(
        decode_device_capabilities(&support_mismatch),
        Err(ConfigurationError::InvalidField("hot-pixel profile"))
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
    );
    assert_eq!(
        decode_device_capabilities(&geometry_mismatch),
        Err(ConfigurationError::InvalidField(
            "hot-pixel profile geometry"
        ))
    );
}

#[test]
fn capability_value_comparison_rejects_wrong_union_tag() {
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
            knowledge: wire::ConstraintKnowledge::Known,
            provenance: wire::ConstraintProvenance::DeviceReadback,
            minimum_type: wire::AttributeValue::UInt64Value,
            minimum: Some(minimum.as_union_value()),
            maximum_type: wire::AttributeValue::UInt64Value,
            maximum: Some(maximum.as_union_value()),
            tuple_length: 0,
            minimum_provenance: wire::ConstraintProvenance::DeviceReadback,
            maximum_provenance: wire::ConstraintProvenance::DeviceReadback,
        },
    );
    builder.finish(bounds, None);
    let bounds = flatbuffers::root::<wire::AttributeBounds<'_>>(builder.finished_data()).unwrap();
    assert_eq!(bounds.minimum_type(), wire::AttributeValue::UInt64Value);
    assert!(!capability_value_matches(
        bounds.minimum_type(),
        bounds.minimum(),
        &CapabilityValue::Int16(0),
    ));
    assert!(!capability_value_matches(
        bounds.maximum_type(),
        bounds.maximum(),
        &CapabilityValue::Int16(i16::from(u8::MAX)),
    ));
    assert!(capability_value_matches(
        bounds.minimum_type(),
        bounds.minimum(),
        &CapabilityValue::UInt64(0),
    ));
}

#[test]
fn unknown_bias_attribute_identifiers_are_rejected() {
    assert_eq!(bias_attribute_name(1), Ok("pr"));
    assert_eq!(bias_attribute_name(13), Ok("unknown_2"));
    assert!(matches!(
        bias_attribute_name(0),
        Err(ConfigurationError::InvalidField(
            "unknown bias attribute identifier"
        ))
    ));
    assert!(matches!(
        bias_attribute_name(14),
        Err(ConfigurationError::InvalidField(
            "unknown bias attribute identifier"
        ))
    ));
}
