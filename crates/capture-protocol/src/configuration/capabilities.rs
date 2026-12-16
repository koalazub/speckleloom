use std::collections::BTreeMap;

use flatbuffers::FlatBufferBuilder;
use native_stream_types::{
    EVK4_HOT_PIXEL_DETECTION_PROFILE, EVK4_HOT_PIXEL_PROFILE, EVK4_PIXEL_MASK_PROFILE,
    PixelMaskEncoding, PixelMaskProfile,
};

use crate::configuration::model::{
    AttributeCapabilityDescriptor, Biases, CapabilityBounds, CapabilityValue, CapabilityValueKind,
    ConfigurationError, DeviceCapabilities, Evk4DeviceCapabilities, FieldError, FieldIdentity,
    FieldProblem,
};
use crate::configuration::validation::BiasField;
use crate::pixel_profile::{self, HotPixelProfileState};
use crate::wire;

pub const NATIVE_DRIVER_NAME: &str = "neuromorphic_drivers";
pub const NATIVE_DRIVER_VERSION: &str = "0.17.0";
pub const NATIVE_DECODER_IDENTITY: &str = "neuromorphic-drivers-0.17.0-evt3";
pub const PYTHON_DRIVER_VERSION: &str = "0.18.2";
pub const PATCHED_PYTHON_DRIVER_VERSION: &str = "0.18.2+pcap.n51.15.3";

fn unknown_bounds() -> CapabilityBounds {
    CapabilityBounds {
        knowledge: wire::ConstraintKnowledge::Unknown,
        provenance: wire::ConstraintProvenance::Unknown,
        minimum: None,
        maximum: None,
        tuple_length: 0,
        minimum_provenance: wire::ConstraintProvenance::Unknown,
        maximum_provenance: wire::ConstraintProvenance::Unknown,
    }
}

struct CapabilityMetadata<'a> {
    default_provenance: wire::DefaultProvenance,
    default_value: Option<CapabilityValue>,
    default_is_absent: bool,
    bounds: CapabilityBounds,
    change_mode: wire::ChangeMode,
    readback_mode: wire::ReadbackMode,
    dependency: Option<&'a str>,
}

fn make_capability(
    id: wire::AttributeId,
    field_path: &str,
    value_kind: CapabilityValueKind,
    unit: wire::AttributeUnit,
    readable: bool,
    writable: bool,
    metadata: CapabilityMetadata<'_>,
) -> Result<AttributeCapabilityDescriptor, ConfigurationError> {
    let CapabilityMetadata {
        default_provenance,
        default_value,
        default_is_absent,
        bounds,
        change_mode,
        readback_mode,
        dependency,
    } = metadata;
    AttributeCapabilityDescriptor::new(
        id,
        field_path,
        value_kind,
        unit,
        readable,
        writable,
        default_provenance,
        default_value,
        default_is_absent,
        bounds,
        change_mode,
        readback_mode,
        dependency.map(str::to_owned),
    )
}

fn known_tuple_bounds(length: u16) -> CapabilityBounds {
    CapabilityBounds {
        knowledge: wire::ConstraintKnowledge::Known,
        provenance: wire::ConstraintProvenance::WireType,
        minimum: None,
        maximum: None,
        tuple_length: length,
        minimum_provenance: wire::ConstraintProvenance::Unknown,
        maximum_provenance: wire::ConstraintProvenance::Unknown,
    }
}

fn raw_threshold_representation_bounds() -> CapabilityBounds {
    CapabilityBounds {
        knowledge: wire::ConstraintKnowledge::Known,
        provenance: wire::ConstraintProvenance::WireType,
        minimum: Some(CapabilityValue::Int16(0)),
        maximum: Some(CapabilityValue::Int16(i16::from(u8::MAX))),
        tuple_length: 0,
        minimum_provenance: wire::ConstraintProvenance::WireType,
        maximum_provenance: wire::ConstraintProvenance::WireType,
    }
}

fn bias_bounds_descriptor(
    bounds: Option<&BTreeMap<&'static str, (i16, i16)>>,
    name: &'static str,
) -> Result<CapabilityBounds, ConfigurationError> {
    let Some((minimum, maximum)) = bounds.and_then(|map| map.get(name)) else {
        return Ok(unknown_bounds());
    };
    if minimum > maximum {
        return Err(ConfigurationError::InvalidField("bias bounds"));
    }
    Ok(CapabilityBounds {
        knowledge: wire::ConstraintKnowledge::Known,
        provenance: wire::ConstraintProvenance::DeviceReadback,
        minimum: Some(CapabilityValue::Int16(*minimum)),
        maximum: Some(CapabilityValue::Int16(*maximum)),
        tuple_length: 0,
        minimum_provenance: wire::ConstraintProvenance::DeviceReadback,
        maximum_provenance: wire::ConstraintProvenance::DeviceReadback,
    })
}

pub(crate) fn capability_profile_supported(
    model: wire::DeviceModel,
    driver_name: &str,
    driver_version: &str,
) -> bool {
    driver_name == NATIVE_DRIVER_NAME
        && match model {
            wire::DeviceModel::PropheseeEvk4 => {
                matches!(
                    driver_version,
                    NATIVE_DRIVER_VERSION | PYTHON_DRIVER_VERSION | PATCHED_PYTHON_DRIVER_VERSION
                )
            }
            wire::DeviceModel::PropheseeEvk3Hd => driver_version == NATIVE_DRIVER_VERSION,
            _ => false,
        }
}

fn build_evk4_device_capabilities(
    driver_version: &str,
    reported_bias_bounds: Option<&BTreeMap<&'static str, (i16, i16)>>,
) -> Result<Evk4DeviceCapabilities, ConfigurationError> {
    if driver_version.is_empty() || driver_version.len() > 128 {
        return Err(ConfigurationError::InvalidField("driver_version"));
    }
    let native_driver_0_17 = driver_version == NATIVE_DRIVER_VERSION;
    let python_driver_0_18 = matches!(
        driver_version,
        PYTHON_DRIVER_VERSION | PATCHED_PYTHON_DRIVER_VERSION
    );
    let native_bias_defaults = [124, 83, 0, 102, 77, 73, 91, 20, 140, 124, 148, 116, 81];
    let driver_default_provenance = if native_driver_0_17 {
        wire::DefaultProvenance::DriverCompiledConfiguration
    } else if python_driver_0_18 {
        wire::DefaultProvenance::DriverFactory
    } else {
        wire::DefaultProvenance::Unknown
    };
    let mut attributes = Vec::with_capacity(43);
    let bias_fields = [
        (wire::AttributeId::BiasPr, "biases.pr", "pr"),
        (wire::AttributeId::BiasFo, "biases.fo", "fo"),
        (wire::AttributeId::BiasHpf, "biases.hpf", "hpf"),
        (wire::AttributeId::BiasDiffOn, "biases.diff_on", "diff_on"),
        (wire::AttributeId::BiasDiff, "biases.diff", "diff"),
        (
            wire::AttributeId::BiasDiffOff,
            "biases.diff_off",
            "diff_off",
        ),
        (wire::AttributeId::BiasInv, "biases.inv", "inv"),
        (wire::AttributeId::BiasRefr, "biases.refr", "refr"),
        (wire::AttributeId::BiasReqpuy, "biases.reqpuy", "reqpuy"),
        (wire::AttributeId::BiasReqpux, "biases.reqpux", "reqpux"),
        (
            wire::AttributeId::BiasSendreqpdy,
            "biases.sendreqpdy",
            "sendreqpdy",
        ),
        (
            wire::AttributeId::BiasUnknown1,
            "biases.unknown_1",
            "unknown_1",
        ),
        (
            wire::AttributeId::BiasUnknown2,
            "biases.unknown_2",
            "unknown_2",
        ),
    ];
    let supported_biases = [
        wire::AttributeId::BiasFo,
        wire::AttributeId::BiasHpf,
        wire::AttributeId::BiasDiffOn,
        wire::AttributeId::BiasDiff,
        wire::AttributeId::BiasDiffOff,
        wire::AttributeId::BiasInv,
        wire::AttributeId::BiasRefr,
        wire::AttributeId::BiasReqpuy,
        wire::AttributeId::BiasReqpux,
        wire::AttributeId::BiasSendreqpdy,
        wire::AttributeId::BiasUnknown1,
        wire::AttributeId::BiasUnknown2,
    ];
    for (index, (id, path, name)) in bias_fields.into_iter().enumerate() {
        let default_value = if native_driver_0_17 {
            Some(CapabilityValue::Int16(native_bias_defaults[index]))
        } else if python_driver_0_18 {
            Some(CapabilityValue::Int16(0))
        } else {
            None
        };
        let writable = python_driver_0_18 || supported_biases.contains(&id);
        let dependency = if python_driver_0_18 {
            "int16 is the serialization type, not an operational range; apply only with device-reported bounds and freeze during recording"
        } else {
            match name {
                "pr" => {
                    "Raw BiasPr register exists in the driver, but IMX636 applicability is unqualified; no control is exposed"
                }
                "diff_on" | "diff_off" => {
                    "Unsigned 8-bit raw register representation only (0..=255); not a sensor-qualified safe range or calibrated contrast percentage"
                }
                "diff" => "Raw 8-bit register; SDK recommends not changing this value",
                "fo" => {
                    "Raw 8-bit bandwidth bias register; no calibrated unit or bound is available"
                }
                "hpf" => {
                    "Raw 8-bit high-pass bias register; no calibrated unit or bound is available"
                }
                "refr" => "Raw 8-bit refractory bias register; not a time value",
                _ => {
                    "Raw 8-bit register exposed by the pinned driver; user-facing sensor semantics are undocumented"
                }
            }
        };
        let bounds = if native_driver_0_17 && matches!(name, "diff_on" | "diff_off") {
            if reported_bias_bounds
                .and_then(|bounds| bounds.get(name))
                .is_some()
            {
                return Err(ConfigurationError::InvalidField(
                    "native threshold bounds cannot conflate safe range and wire representation",
                ));
            }
            raw_threshold_representation_bounds()
        } else {
            bias_bounds_descriptor(reported_bias_bounds, name)?
        };
        attributes.push(make_capability(
            id,
            path,
            CapabilityValueKind::Int16,
            wire::AttributeUnit::Unspecified,
            false,
            writable,
            CapabilityMetadata {
                default_provenance: driver_default_provenance,
                default_value,
                default_is_absent: !native_driver_0_17 && !python_driver_0_18,
                bounds,
                change_mode: if writable {
                    wire::ChangeMode::LiveUpdate
                } else {
                    wire::ChangeMode::Unknown
                },
                readback_mode: if writable {
                    wire::ReadbackMode::ApplicationShadow
                } else {
                    wire::ReadbackMode::Unavailable
                },
                dependency: Some(dependency),
            },
        )?);
    }
    for (id, path, length) in [
        (wire::AttributeId::XMask, "x_mask", 20usize),
        (wire::AttributeId::YMask, "y_mask", 12usize),
        (
            wire::AttributeId::PixelMask,
            "pixel_mask",
            EVK4_PIXEL_MASK_PROFILE.word_count,
        ),
    ] {
        attributes.push(make_capability(
            id,
            path,
            CapabilityValueKind::UInt64Vector,
            wire::AttributeUnit::BitWords,
            false,
            true,
            CapabilityMetadata {
                default_provenance: driver_default_provenance,
                default_value: Some(CapabilityValue::UInt64Vector(vec![0; length])),
                default_is_absent: false,
                bounds: known_tuple_bounds(length as u16),
                change_mode: wire::ChangeMode::LiveUpdate,
                readback_mode: wire::ReadbackMode::ApplicationShadow,
                dependency: Some(if python_driver_0_18 {
                    "mask encoding is opaque except for the documented tuple cardinality and sensor geometry"
                } else if id == wire::AttributeId::PixelMask {
                    "packed sensor-index codes sized by the device pixel-mask profile; zero disables a slot"
                } else {
                    "fixed-width row or column mask; sensor-specific bit geometry is validated"
                }),
            },
        )?);
    }
    let sensor_flags = [
        (
            wire::AttributeId::MaskIntersectionOnly,
            "mask_intersection_only",
            false,
        ),
        (
            wire::AttributeId::EnableExternalTrigger,
            "enable_external_trigger",
            true,
        ),
        (wire::AttributeId::EnableOutput, "enable_output", true),
    ];
    for (id, path, default) in sensor_flags {
        attributes.push(make_capability(
            id,
            path,
            CapabilityValueKind::Boolean,
            wire::AttributeUnit::Unspecified,
            false,
            true,
            CapabilityMetadata {
                default_provenance: driver_default_provenance,
                default_value: Some(CapabilityValue::Boolean(default)),
                default_is_absent: false,
                bounds: unknown_bounds(),
                change_mode: if id == wire::AttributeId::EnableExternalTrigger
                    && !python_driver_0_18
                {
                    wire::ChangeMode::ReopenRequired
                } else {
                    wire::ChangeMode::LiveUpdate
                },
                readback_mode: wire::ReadbackMode::ApplicationShadow,
                dependency: Some(if python_driver_0_18 {
                    "driver accepts full-configuration updates; per-field timing and atomicity are unverified"
                } else if id == wire::AttributeId::EnableExternalTrigger {
                    "EVK4 external-trigger input is applied only during device open"
                } else if id == wire::AttributeId::EnableOutput {
                    "EVK4 event output enable is live-updatable; it is not Trigger Out"
                } else {
                    "Live-updatable line-mask intersection mode; not a rectangle ROI"
                }),
            },
        )?);
    }
    attributes.push(make_capability(
        wire::AttributeId::Clock,
        "clock",
        CapabilityValueKind::Clock,
        wire::AttributeUnit::Unspecified,
        false,
        true,
        CapabilityMetadata {
            default_provenance: driver_default_provenance,
            default_value: Some(CapabilityValue::Clock(wire::ClockValue::Internal)),
            default_is_absent: false,
            bounds: unknown_bounds(),
            change_mode: if python_driver_0_18 {
                wire::ChangeMode::LiveUpdate
            } else {
                wire::ChangeMode::ReopenRequired
            },
            readback_mode: wire::ReadbackMode::ApplicationShadow,
            dependency: Some(if python_driver_0_18 {
                "valid values are Internal, InternalWithOutputEnabled, External"
            } else {
                "EVK4 timing mode is applied only during device open; InternalWithOutputEnabled enables 1 MHz sync output, not Trigger Out"
            }),
        },
    )?);
    attributes.push(make_capability(
        wire::AttributeId::RateLimiter,
        "rate_limiter",
        CapabilityValueKind::RateLimiter,
        wire::AttributeUnit::Unspecified,
        false,
        true,
        CapabilityMetadata {
            default_provenance: driver_default_provenance,
            default_value: None,
            default_is_absent: true,
            bounds: unknown_bounds(),
            change_mode: if python_driver_0_18 {
                wire::ChangeMode::LiveUpdate
            } else {
                wire::ChangeMode::ReopenRequired
            },
            readback_mode: wire::ReadbackMode::ApplicationShadow,
            dependency: Some(if python_driver_0_18 {
                "None is the driver default; when present reference_period_us is 1..=200 and maximum_events_per_period is uint32 with no documented hardware maximum"
            } else {
                "EVK4 ERC is applied only during device open; app period is 1..=200 microseconds and count must fit its 22-bit register"
            }),
        },
    )?);
    for (id, path, default, unit, value_kind, change_mode, provenance) in [
        (
            wire::AttributeId::RingBufferLength,
            "ring.buffer_length",
            if python_driver_0_18 {
                131072u64
            } else {
                32768u64
            },
            wire::AttributeUnit::Bytes,
            CapabilityValueKind::UInt64,
            wire::ChangeMode::ReopenRequired,
            wire::DefaultProvenance::HostTransport,
        ),
        (
            wire::AttributeId::RingLength,
            "ring.ring_length",
            4096,
            wire::AttributeUnit::Buffers,
            CapabilityValueKind::UInt64,
            wire::ChangeMode::ReopenRequired,
            wire::DefaultProvenance::HostTransport,
        ),
        (
            wire::AttributeId::ParallelSubmissions,
            "ring.parallel_submissions",
            32,
            wire::AttributeUnit::Transfers,
            CapabilityValueKind::UInt64,
            wire::ChangeMode::ReopenRequired,
            wire::DefaultProvenance::HostTransport,
        ),
        (
            wire::AttributeId::IteratorMaximumRawPackets,
            "iterator_maximum_raw_packets",
            if python_driver_0_18 { 64 } else { 0 },
            wire::AttributeUnit::Packets,
            CapabilityValueKind::UInt64,
            if python_driver_0_18 {
                wire::ChangeMode::ReopenRequired
            } else {
                wire::ChangeMode::Unknown
            },
            if python_driver_0_18 {
                wire::DefaultProvenance::HostTransport
            } else {
                wire::DefaultProvenance::NoDefault
            },
        ),
    ] {
        let default_is_absent =
            id == wire::AttributeId::IteratorMaximumRawPackets && !python_driver_0_18;
        let default_value = (!default_is_absent).then_some(CapabilityValue::UInt64(default));
        attributes.push(make_capability(
            id,
            path,
            value_kind,
            unit,
            false,
            python_driver_0_18,
            CapabilityMetadata {
                default_provenance: provenance,
                default_value,
                default_is_absent,
                bounds: unknown_bounds(),
                change_mode,
                readback_mode: wire::ReadbackMode::ApplicationShadow,
                dependency: Some(if python_driver_0_18 {
                    "open-time host transport option; changing requires close and reopen"
                } else if default_is_absent {
                    "raw-packet mode is unavailable in the decoded EVT3 adapter"
                } else {
                    "fixed in this native worker; changing transport requires a new open-time API"
                }),
            },
        )?);
    }
    attributes.push(make_capability(
        wire::AttributeId::IteratorTimeout,
        "iterator_timeout_seconds",
        CapabilityValueKind::Float64,
        wire::AttributeUnit::Seconds,
        false,
        python_driver_0_18,
        CapabilityMetadata {
            default_provenance: wire::DefaultProvenance::HostTransport,
            default_value: if python_driver_0_18 {
                None
            } else {
                Some(CapabilityValue::Float64(0.1))
            },
            default_is_absent: python_driver_0_18,
            bounds: unknown_bounds(),
            change_mode: wire::ChangeMode::ReopenRequired,
            readback_mode: wire::ReadbackMode::ApplicationShadow,
            dependency: Some(if python_driver_0_18 {
                "None selects driver behavior; open-time option requires reopen"
            } else {
                "fixed 100 ms native EVT3 read timeout; no live setter"
            }),
        },
    )?);
    attributes.push(make_capability(
        wire::AttributeId::RawPackets,
        "raw",
        CapabilityValueKind::Boolean,
        wire::AttributeUnit::Unspecified,
        false,
        python_driver_0_18,
        CapabilityMetadata {
            default_provenance: wire::DefaultProvenance::HostTransport,
            default_value: Some(CapabilityValue::Boolean(false)),
            default_is_absent: false,
            bounds: unknown_bounds(),
            change_mode: if python_driver_0_18 {
                wire::ChangeMode::ReopenRequired
            } else {
                wire::ChangeMode::ReadOnly
            },
            readback_mode: wire::ReadbackMode::ApplicationShadow,
            dependency: Some(if python_driver_0_18 {
                "open-time packet mode; changing requires reopen"
            } else {
                "native worker decodes EVT3; no raw-packet mode setter"
            }),
        },
    )?);
    for (id, path) in [
        (wire::AttributeId::SerialSelector, "serial_selector"),
        (wire::AttributeId::AddressSelector, "address_selector"),
    ] {
        attributes.push(make_capability(
            id,
            path,
            CapabilityValueKind::String,
            wire::AttributeUnit::Unspecified,
            false,
            python_driver_0_18,
            CapabilityMetadata {
                default_provenance: if python_driver_0_18 {
                    wire::DefaultProvenance::HostTransport
                } else {
                    wire::DefaultProvenance::NoDefault
                },
                default_value: None,
                default_is_absent: true,
                bounds: unknown_bounds(),
                change_mode: wire::ChangeMode::ReopenRequired,
                readback_mode: wire::ReadbackMode::ApplicationShadow,
                dependency: Some(if python_driver_0_18 {
                    "open-time selector; changing requires reopen; address selection is not an EVK4 Ethernet control"
                } else if id == wire::AttributeId::SerialSelector {
                    "native worker opens the first supported device; serial selection is not exposed in its launch API"
                } else {
                    "address selector is not mapped by the native adapter"
                }),
            },
        )?);
    }
    let read_only = wire::ReadbackMode::Unavailable;
    let device_caps = [
        (
            wire::AttributeId::DeviceSerial,
            "serial",
            CapabilityValueKind::String,
            wire::AttributeUnit::Unspecified,
        ),
        (
            wire::AttributeId::SensorWidth,
            "width",
            CapabilityValueKind::UInt16,
            wire::AttributeUnit::Pixels,
        ),
        (
            wire::AttributeId::SensorHeight,
            "height",
            CapabilityValueKind::UInt16,
            wire::AttributeUnit::Pixels,
        ),
        (
            wire::AttributeId::DeviceName,
            "name",
            CapabilityValueKind::String,
            wire::AttributeUnit::Unspecified,
        ),
        (
            wire::AttributeId::Connection,
            "connection",
            CapabilityValueKind::Connection,
            wire::AttributeUnit::Unspecified,
        ),
        (
            wire::AttributeId::TemperatureCelsius,
            "temperature_celsius",
            CapabilityValueKind::Float64,
            wire::AttributeUnit::Celsius,
        ),
        (
            wire::AttributeId::Illuminance,
            "illuminance",
            CapabilityValueKind::Int64,
            wire::AttributeUnit::Unspecified,
        ),
        (
            wire::AttributeId::Backlog,
            "backlog",
            CapabilityValueKind::UInt64,
            wire::AttributeUnit::Packets,
        ),
        (
            wire::AttributeId::Overflow,
            "overflow",
            CapabilityValueKind::Boolean,
            wire::AttributeUnit::Unspecified,
        ),
        (
            wire::AttributeId::SystemTime,
            "system_time",
            CapabilityValueKind::Float64,
            wire::AttributeUnit::Seconds,
        ),
        (
            wire::AttributeId::RawPacketsReceived,
            "raw_packets",
            CapabilityValueKind::UInt64,
            wire::AttributeUnit::Packets,
        ),
        (
            wire::AttributeId::DroppedPackets,
            "dropped_packets",
            CapabilityValueKind::UInt64,
            wire::AttributeUnit::Packets,
        ),
        (
            wire::AttributeId::CurrentSensorTime,
            "current_sensor_time",
            CapabilityValueKind::UInt64,
            wire::AttributeUnit::Microseconds,
        ),
    ];
    for (id, path, value_kind, unit) in device_caps {
        let mut bounds = unknown_bounds();
        if matches!(
            id,
            wire::AttributeId::SensorWidth | wire::AttributeId::SensorHeight
        ) {
            bounds.knowledge = wire::ConstraintKnowledge::Known;
            bounds.provenance = wire::ConstraintProvenance::Geometry;
        }
        let readable = python_driver_0_18
            || matches!(
                id,
                wire::AttributeId::DeviceSerial
                    | wire::AttributeId::SensorWidth
                    | wire::AttributeId::SensorHeight
                    | wire::AttributeId::DeviceName
                    | wire::AttributeId::Backlog
                    | wire::AttributeId::CurrentSensorTime
            )
            || (!native_driver_0_17 && id == wire::AttributeId::SystemTime);
        attributes.push(make_capability(
            id,
            path,
            value_kind,
            unit,
            readable,
            false,
            CapabilityMetadata {
                default_provenance: wire::DefaultProvenance::NoDefault,
                default_value: None,
                default_is_absent: true,
                bounds,
                change_mode: wire::ChangeMode::ReadOnly,
                readback_mode: if python_driver_0_18 {
                    wire::ReadbackMode::DeviceReadback
                } else if readable {
                    if matches!(
                        id,
                        wire::AttributeId::DeviceSerial
                            | wire::AttributeId::Backlog
                            | wire::AttributeId::CurrentSensorTime
                            | wire::AttributeId::SystemTime
                    ) {
                        wire::ReadbackMode::DeviceReadback
                    } else {
                        wire::ReadbackMode::ApplicationShadow
                    }
                } else {
                    read_only
                },
                dependency: (!readable).then_some("not surfaced by the pinned native worker"),
            },
        )?);
    }
    attributes.push(make_capability(
        wire::AttributeId::ClearBacklog,
        "clear_backlog.until",
        CapabilityValueKind::UInt64,
        wire::AttributeUnit::Unspecified,
        false,
        python_driver_0_18,
        CapabilityMetadata {
            default_provenance: wire::DefaultProvenance::NoDefault,
            default_value: None,
            default_is_absent: true,
            bounds: unknown_bounds(),
            change_mode: if python_driver_0_18 {
                wire::ChangeMode::LiveUpdate
            } else {
                wire::ChangeMode::Unknown
            },
            readback_mode: wire::ReadbackMode::Unavailable,
            dependency: Some(if python_driver_0_18 {
                "mutates the software ring backlog only; not sensor configuration"
            } else {
                "native camera does not expose a software backlog clear operation"
            }),
        },
    )?);
    let mut descriptor = Evk4DeviceCapabilities {
        model: wire::DeviceModel::PropheseeEvk4,
        configuration_schema_version: crate::configuration::CONFIGURATION_SCHEMA_VERSION,
        driver_name: NATIVE_DRIVER_NAME.into(),
        driver_version: driver_version.into(),
        width: u16::try_from(EVK4_PIXEL_MASK_PROFILE.sensor_width)
            .map_err(|_| ConfigurationError::InvalidField("sensor width"))?,
        height: u16::try_from(EVK4_PIXEL_MASK_PROFILE.sensor_height)
            .map_err(|_| ConfigurationError::InvalidField("sensor height"))?,
        readback_mode: wire::ReadbackMode::Unavailable,
        attributes,
        features: vec![
            (
                wire::FeatureId::NoiseFilter,
                wire::FeatureSupport::NotImplemented,
            ),
            (
                wire::FeatureId::AntiFlicker,
                wire::FeatureSupport::NotImplemented,
            ),
            (
                wire::FeatureId::AutoExposure,
                wire::FeatureSupport::NotDeviceFeature,
            ),
        ],
        hot_pixel_profile: HotPixelProfileState::Active(EVK4_HOT_PIXEL_PROFILE),
    };
    descriptor
        .attributes
        .sort_by_key(|attribute| attribute.id.raw_value());
    validate_device_capabilities_structure(&descriptor)?;
    Ok(descriptor)
}

fn build_evk3_hd_device_capabilities(
    driver_version: &str,
) -> Result<DeviceCapabilities, ConfigurationError> {
    let mut descriptor = build_evk4_device_capabilities(driver_version, None)?;
    descriptor.model = wire::DeviceModel::PropheseeEvk3Hd;
    let bias_defaults = [
        (wire::AttributeId::BiasPr, Some(0x69)),
        (wire::AttributeId::BiasFo, None),
        (wire::AttributeId::BiasHpf, Some(0x00)),
        (wire::AttributeId::BiasDiffOn, Some(0x73)),
        (wire::AttributeId::BiasDiff, Some(0x50)),
        (wire::AttributeId::BiasDiffOff, Some(0x34)),
        (wire::AttributeId::BiasInv, None),
        (wire::AttributeId::BiasRefr, Some(0x44)),
        (wire::AttributeId::BiasReqpuy, Some(0x94)),
        (wire::AttributeId::BiasReqpux, None),
        (wire::AttributeId::BiasSendreqpdy, None),
        (wire::AttributeId::BiasUnknown1, None),
        (wire::AttributeId::BiasUnknown2, None),
    ];
    for (id, default) in bias_defaults {
        let attribute = descriptor
            .attributes
            .iter_mut()
            .find(|attribute| attribute.id == id)
            .ok_or(ConfigurationError::InvalidField(
                "missing EVK3 bias capability",
            ))?;
        attribute.writable = false;
        attribute.change_mode = wire::ChangeMode::Unknown;
        attribute.readback_mode = wire::ReadbackMode::Unavailable;
        attribute.default_value = default.map(CapabilityValue::Int16);
        attribute.default_is_absent = default.is_none();
        attribute.default_provenance = if default.is_some() {
            wire::DefaultProvenance::DriverCompiledConfiguration
        } else {
            wire::DefaultProvenance::NoDefault
        };
        attribute.bounds = unknown_bounds();
        attribute.dependency = Some(match id {
            wire::AttributeId::BiasFo => "EVK3 uses separate fo_p and fo_n registers; no canonical shared BiasFo mapping exists",
            wire::AttributeId::BiasPr => "EVK3 driver profile contains a raw PR register, but user-facing applicability is unqualified",
            wire::AttributeId::BiasDiffOn | wire::AttributeId::BiasDiffOff => "Raw ON/OFF threshold registers; not calibrated contrast percentages",
            wire::AttributeId::BiasDiff => "Raw register; SDK recommends not changing this value",
            wire::AttributeId::BiasInv | wire::AttributeId::BiasReqpuy => "EVK3 profile exists but the native adapter has no model-specific configuration route",
            _ if default.is_some() => "EVK3 driver compiled profile; this worker does not expose an EVK3 configuration route",
            _ => "Field has no corresponding EVK3 configuration value",
        }.into());
    }
    for id in [
        wire::AttributeId::XMask,
        wire::AttributeId::YMask,
        wire::AttributeId::MaskIntersectionOnly,
        wire::AttributeId::RateLimiter,
    ] {
        let attribute = descriptor
            .attributes
            .iter_mut()
            .find(|attribute| attribute.id == id)
            .ok_or(ConfigurationError::InvalidField(
                "missing EVK3 common capability",
            ))?;
        attribute.writable = false;
        attribute.readback_mode = wire::ReadbackMode::Unavailable;
        attribute.dependency = Some(
            "neuromorphic-drivers exposes this EVK3 field, but the native worker has no EVK3 configuration-state schema or apply route".into(),
        );
    }
    for id in [
        wire::AttributeId::PixelMask,
        wire::AttributeId::EnableExternalTrigger,
        wire::AttributeId::Clock,
        wire::AttributeId::EnableOutput,
    ] {
        let attribute = descriptor
            .attributes
            .iter_mut()
            .find(|attribute| attribute.id == id)
            .ok_or(ConfigurationError::InvalidField(
                "missing EVK4-only attribute",
            ))?;
        attribute.writable = false;
        attribute.default_value = None;
        attribute.default_is_absent = true;
        attribute.default_provenance = wire::DefaultProvenance::NoDefault;
        attribute.change_mode = wire::ChangeMode::Unknown;
        attribute.readback_mode = wire::ReadbackMode::Unavailable;
        attribute.dependency =
            Some("not present in the pinned EVK3 HD driver configuration".into());
    }
    descriptor.hot_pixel_profile = HotPixelProfileState::Unsupported {
        mask: PixelMaskProfile {
            sensor_width: u32::from(descriptor.width),
            sensor_height: u32::from(descriptor.height),
            maximum_entries: 0,
            code_bits: 0,
            word_count: 0,
            word_bits: 0,
            encoding: PixelMaskEncoding::Unsupported,
        },
        detection: EVK4_HOT_PIXEL_DETECTION_PROFILE,
    };
    validate_device_capabilities_structure(&descriptor)?;
    Ok(descriptor)
}

pub fn evk3_hd_device_capabilities(
    driver_version: &str,
) -> Result<DeviceCapabilities, ConfigurationError> {
    let descriptor = build_evk3_hd_device_capabilities(driver_version)?;
    validate_device_capabilities(&descriptor)?;
    Ok(descriptor)
}

pub fn evk4_device_capabilities(
    driver_version: &str,
    reported_bias_bounds: Option<&BTreeMap<&'static str, (i16, i16)>>,
) -> Result<Evk4DeviceCapabilities, ConfigurationError> {
    let descriptor = build_evk4_device_capabilities(driver_version, reported_bias_bounds)?;
    if capability_profile_supported(
        descriptor.model,
        &descriptor.driver_name,
        &descriptor.driver_version,
    ) {
        validate_device_capabilities(&descriptor)?;
    } else {
        validate_device_capabilities_structure(&descriptor)?;
    }
    Ok(descriptor)
}

pub fn evk4_device_capabilities_with_bias_defaults(
    driver_version: &str,
    reported_bias_bounds: Option<&BTreeMap<&'static str, (i16, i16)>>,
    defaults: &Biases,
) -> Result<Evk4DeviceCapabilities, ConfigurationError> {
    let descriptor = build_evk4_device_capabilities(driver_version, reported_bias_bounds)?;
    for field in BiasField::ALL {
        let attribute = descriptor
            .attributes
            .iter()
            .find(|attribute| attribute.id.raw_value() == field.attribute_number())
            .ok_or(ConfigurationError::InvalidField("missing bias default"))?;
        if attribute.default_value != Some(CapabilityValue::Int16(field.value(defaults))) {
            return Err(ConfigurationError::InvalidField(
                "bias defaults differ from driver profile",
            ));
        }
    }
    validate_device_capabilities(&descriptor)?;
    Ok(descriptor)
}

fn validate_device_capabilities_structure(
    descriptor: &Evk4DeviceCapabilities,
) -> Result<(), ConfigurationError> {
    if descriptor.configuration_schema_version != crate::configuration::CONFIGURATION_SCHEMA_VERSION
    {
        return Err(ConfigurationError::UnsupportedSchemaVersion(
            descriptor.configuration_schema_version,
        ));
    }
    if descriptor.driver_name != NATIVE_DRIVER_NAME
        || descriptor.driver_version.is_empty()
        || descriptor.driver_version.len() > 128
        || !matches!(
            descriptor.model,
            wire::DeviceModel::PropheseeEvk4 | wire::DeviceModel::PropheseeEvk3Hd
        )
        || descriptor.width == 0
        || descriptor.height == 0
        || descriptor.readback_mode != wire::ReadbackMode::Unavailable
        || descriptor.attributes.len() != 43
        || descriptor.features.len() != 3
    {
        return Err(ConfigurationError::InvalidField(
            "device capabilities header",
        ));
    }
    pixel_profile::validate_profile_state(descriptor.hot_pixel_profile, true)
        .map_err(|_| ConfigurationError::InvalidField("hot-pixel profile"))?;
    if let HotPixelProfileState::Active(profile) = descriptor.hot_pixel_profile
        && (profile.mask.sensor_width != u32::from(descriptor.width)
            || profile.mask.sensor_height != u32::from(descriptor.height))
    {
        return Err(ConfigurationError::InvalidField("hot-pixel profile"));
    }
    let mut ids = std::collections::BTreeSet::new();
    for attribute in &descriptor.attributes {
        if attribute.id == wire::AttributeId::Unknown || !ids.insert(attribute.id.raw_value()) {
            return Err(ConfigurationError::InvalidField(
                "duplicate or unknown attribute id",
            ));
        }
        attribute.validate_values()?;
        if attribute.field_path.is_empty()
            || attribute.field_path.len() > 256
            || attribute
                .dependency
                .as_ref()
                .is_some_and(|value| value.len() > 1024)
        {
            return Err(ConfigurationError::InvalidField("attribute type or length"));
        }
        if attribute.default_is_absent == attribute.default_value.is_some()
            || (attribute.default_provenance == wire::DefaultProvenance::NoDefault
                && !attribute.default_is_absent)
        {
            return Err(ConfigurationError::InvalidField(
                "attribute default provenance",
            ));
        }
        if attribute.bounds.knowledge == wire::ConstraintKnowledge::Known {
            if attribute.bounds.minimum.is_some() != attribute.bounds.maximum.is_some() {
                return Err(ConfigurationError::InvalidField(
                    "incomplete attribute bounds",
                ));
            }
        } else if (attribute.bounds.minimum.is_some()
            || attribute.bounds.maximum.is_some()
            || attribute.bounds.tuple_length != 0)
            && attribute.bounds.knowledge != wire::ConstraintKnowledge::Known
        {
            return Err(ConfigurationError::InvalidField(
                "unknown bounds contain values",
            ));
        }
        if attribute.writable && attribute.change_mode == wire::ChangeMode::ReadOnly {
            return Err(ConfigurationError::InvalidField(
                "writable readonly attribute",
            ));
        }
    }
    if ids.len() != 43 || (1..=43).any(|id| !ids.contains(&id)) {
        return Err(ConfigurationError::InvalidField(
            "incomplete attribute inventory",
        ));
    }
    Ok(())
}

pub fn validate_device_capabilities(
    descriptor: &Evk4DeviceCapabilities,
) -> Result<(), ConfigurationError> {
    validate_device_capabilities_structure(descriptor)?;
    if !capability_profile_supported(
        descriptor.model,
        &descriptor.driver_name,
        &descriptor.driver_version,
    ) {
        return Err(ConfigurationError::InvalidField(
            "unsupported device capability profile",
        ));
    }
    let mut reported_bias_bounds = BTreeMap::new();
    for field in BiasField::ALL {
        let attribute = descriptor
            .attributes
            .iter()
            .find(|attribute| attribute.id.raw_value() == field.attribute_number())
            .ok_or(ConfigurationError::InvalidField("missing bias capability"))?;
        let bounds = &attribute.bounds;
        if descriptor.model == wire::DeviceModel::PropheseeEvk4
            && descriptor.driver_version == NATIVE_DRIVER_VERSION
            && matches!(field, BiasField::DiffOn | BiasField::DiffOff)
        {
            if bounds.knowledge != wire::ConstraintKnowledge::Known
                || bounds.provenance != wire::ConstraintProvenance::WireType
                || bounds.minimum != Some(CapabilityValue::Int16(0))
                || bounds.maximum != Some(CapabilityValue::Int16(i16::from(u8::MAX)))
                || bounds.tuple_length != 0
                || bounds.minimum_provenance != wire::ConstraintProvenance::WireType
                || bounds.maximum_provenance != wire::ConstraintProvenance::WireType
            {
                return Err(ConfigurationError::InvalidField(
                    "native threshold wire representation bounds",
                ));
            }
            continue;
        }
        if bounds.knowledge == wire::ConstraintKnowledge::Known {
            if bounds.provenance != wire::ConstraintProvenance::DeviceReadback
                || bounds.minimum_provenance != wire::ConstraintProvenance::DeviceReadback
                || bounds.maximum_provenance != wire::ConstraintProvenance::DeviceReadback
                || bounds.tuple_length != 0
            {
                return Err(ConfigurationError::InvalidField("bias bounds provenance"));
            }
            let (Some(CapabilityValue::Int16(minimum)), Some(CapabilityValue::Int16(maximum))) =
                (&bounds.minimum, &bounds.maximum)
            else {
                return Err(ConfigurationError::InvalidField("bias bounds endpoints"));
            };
            if minimum > maximum {
                return Err(ConfigurationError::InvalidField("bias bounds order"));
            }
            reported_bias_bounds.insert(field.name(), (*minimum, *maximum));
        }
    }
    let expected = match descriptor.model {
        wire::DeviceModel::PropheseeEvk4 => {
            build_evk4_device_capabilities(&descriptor.driver_version, Some(&reported_bias_bounds))?
        }
        wire::DeviceModel::PropheseeEvk3Hd => {
            build_evk3_hd_device_capabilities(&descriptor.driver_version)?
        }
        _ => return Err(ConfigurationError::UnsupportedModel),
    };
    if descriptor != &expected {
        return Err(ConfigurationError::InvalidField(
            "noncanonical capability metadata",
        ));
    }
    Ok(())
}

fn encode_capability_value<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    value: &CapabilityValue,
) -> (
    wire::AttributeValue,
    flatbuffers::WIPOffset<flatbuffers::UnionWIPOffset>,
) {
    let tag = value.kind().union_tag();
    let payload = match value {
        CapabilityValue::Int16(value) => {
            wire::Int16Value::create(builder, &wire::Int16ValueArgs { value: *value })
                .as_union_value()
        }
        CapabilityValue::UInt16(value) => {
            wire::UInt16Value::create(builder, &wire::UInt16ValueArgs { value: *value })
                .as_union_value()
        }
        CapabilityValue::UInt32(value) => {
            wire::UInt32Value::create(builder, &wire::UInt32ValueArgs { value: *value })
                .as_union_value()
        }
        CapabilityValue::UInt64(value) => {
            wire::UInt64Value::create(builder, &wire::UInt64ValueArgs { value: *value })
                .as_union_value()
        }
        CapabilityValue::Int64(value) => {
            wire::Int64Value::create(builder, &wire::Int64ValueArgs { value: *value })
                .as_union_value()
        }
        CapabilityValue::Float64(value) => {
            wire::Float64Value::create(builder, &wire::Float64ValueArgs { value: *value })
                .as_union_value()
        }
        CapabilityValue::Boolean(value) => {
            wire::BooleanValue::create(builder, &wire::BooleanValueArgs { value: *value })
                .as_union_value()
        }
        CapabilityValue::Clock(value) => wire::ClockValueData::create(
            builder,
            &wire::ClockValueDataArgs {
                value: (*value).into(),
            },
        )
        .as_union_value(),
        CapabilityValue::UInt64Vector(values) => {
            let vector = builder.create_vector(values);
            wire::UInt64VectorValue::create(
                builder,
                &wire::UInt64VectorValueArgs {
                    values: Some(vector),
                },
            )
            .as_union_value()
        }
        CapabilityValue::RateLimiter(value) => wire::RateLimiterValue::create(
            builder,
            &wire::RateLimiterValueArgs {
                reference_period_us: value.reference_period_us,
                maximum_events_per_period: value.maximum_events_per_period,
            },
        )
        .as_union_value(),
        CapabilityValue::String(value) => {
            let string = builder.create_string(value);
            wire::StringValue::create(
                builder,
                &wire::StringValueArgs {
                    value: Some(string),
                },
            )
            .as_union_value()
        }
        CapabilityValue::Connection(value) => wire::ConnectionValue::create(
            builder,
            &wire::ConnectionValueArgs {
                value: (*value).into(),
            },
        )
        .as_union_value(),
    };
    (tag, payload)
}

pub(crate) fn build_attribute<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    attribute: &AttributeCapabilityDescriptor,
) -> Result<flatbuffers::WIPOffset<wire::AttributeCapability<'a>>, ConfigurationError> {
    let path = builder.create_string(&attribute.field_path);
    let dependency = attribute
        .dependency
        .as_deref()
        .map(|value| builder.create_string(value));
    let default = attribute
        .default_value
        .as_ref()
        .map(|value| encode_capability_value(builder, value));
    let minimum = attribute
        .bounds
        .minimum
        .as_ref()
        .map(|value| encode_capability_value(builder, value));
    let maximum = attribute
        .bounds
        .maximum
        .as_ref()
        .map(|value| encode_capability_value(builder, value));
    let bounds = wire::AttributeBounds::create(
        builder,
        &wire::AttributeBoundsArgs {
            knowledge: attribute.bounds.knowledge.into(),
            provenance: attribute.bounds.provenance.into(),
            minimum_type: minimum.map_or(wire::AttributeValue::NONE, |item| item.0),
            minimum: minimum.map(|item| item.1),
            maximum_type: maximum.map_or(wire::AttributeValue::NONE, |item| item.0),
            maximum: maximum.map(|item| item.1),
            tuple_length: attribute.bounds.tuple_length,
            minimum_provenance: attribute.bounds.minimum_provenance.into(),
            maximum_provenance: attribute.bounds.maximum_provenance.into(),
        },
    );
    Ok(wire::AttributeCapability::create(
        builder,
        &wire::AttributeCapabilityArgs {
            id: attribute.id.into(),
            field_path: Some(path),
            value_type: attribute.value_type().into(),
            unit: attribute.unit.into(),
            readable: attribute.readable,
            writable: attribute.writable,
            default_provenance: attribute.default_provenance.into(),
            default_value_type: default.map_or(wire::AttributeValue::NONE, |item| item.0),
            default_value: default.map(|item| item.1),
            default_is_absent: attribute.default_is_absent,
            bounds: Some(bounds),
            change_mode: attribute.change_mode.into(),
            readback_mode: attribute.readback_mode.into(),
            dependency,
        },
    ))
}

fn capability_value_field_error(field: FieldIdentity, problem: FieldProblem) -> ConfigurationError {
    ConfigurationError::Field(FieldError::new(field, problem))
}

pub(crate) fn decode_capability_value(
    field: FieldIdentity,
    tag: wire::AttributeValue,
    table: Option<flatbuffers::Table<'_>>,
) -> Result<CapabilityValue, ConfigurationError> {
    let kind = CapabilityValueKind::from_union_tag(tag)
        .ok_or_else(|| capability_value_field_error(field, FieldProblem::UnknownUnionTag(tag)))?;
    let Some(table) = table else {
        return Err(capability_value_field_error(
            field,
            FieldProblem::MissingUnionPayload(tag),
        ));
    };
    let value = match kind {
        CapabilityValueKind::Int16 => {
            CapabilityValue::Int16(unsafe { wire::Int16Value::init_from_table(table) }.value())
        }
        CapabilityValueKind::UInt16 => {
            CapabilityValue::UInt16(unsafe { wire::UInt16Value::init_from_table(table) }.value())
        }
        CapabilityValueKind::UInt32 => {
            CapabilityValue::UInt32(unsafe { wire::UInt32Value::init_from_table(table) }.value())
        }
        CapabilityValueKind::UInt64 => {
            CapabilityValue::UInt64(unsafe { wire::UInt64Value::init_from_table(table) }.value())
        }
        CapabilityValueKind::Int64 => {
            CapabilityValue::Int64(unsafe { wire::Int64Value::init_from_table(table) }.value())
        }
        CapabilityValueKind::Float64 => {
            CapabilityValue::Float64(unsafe { wire::Float64Value::init_from_table(table) }.value())
        }
        CapabilityValueKind::Boolean => {
            CapabilityValue::Boolean(unsafe { wire::BooleanValue::init_from_table(table) }.value())
        }
        CapabilityValueKind::Clock => {
            let raw = unsafe { wire::ClockValueData::init_from_table(table) }.value();
            let value = wire::ClockValue::try_from(raw).map_err(|error| {
                capability_value_field_error(field, FieldProblem::UnknownEnum(error))
            })?;
            CapabilityValue::Clock(value)
        }
        CapabilityValueKind::UInt64Vector => {
            let values = unsafe { wire::UInt64VectorValue::init_from_table(table) }
                .values()
                .ok_or_else(|| {
                    capability_value_field_error(field, FieldProblem::MissingUnionPayload(tag))
                })?;
            CapabilityValue::UInt64Vector(values.iter().collect())
        }
        CapabilityValueKind::RateLimiter => {
            let item = unsafe { wire::RateLimiterValue::init_from_table(table) };
            CapabilityValue::RateLimiter(crate::configuration::RateLimiter {
                reference_period_us: item.reference_period_us(),
                maximum_events_per_period: item.maximum_events_per_period(),
            })
        }
        CapabilityValueKind::String => {
            let value = unsafe { wire::StringValue::init_from_table(table) }
                .value()
                .ok_or_else(|| {
                    capability_value_field_error(field, FieldProblem::MissingUnionPayload(tag))
                })?;
            CapabilityValue::String(value.to_owned())
        }
        CapabilityValueKind::Connection => {
            let raw = unsafe { wire::ConnectionValue::init_from_table(table) }.value();
            let value = wire::ConnectionKind::try_from(raw).map_err(|error| {
                capability_value_field_error(field, FieldProblem::UnknownEnum(error))
            })?;
            CapabilityValue::Connection(value)
        }
    };
    value.validate(field)?;
    Ok(value)
}

pub(crate) fn validate_absent_bounds_tags(
    minimum_type: wire::AttributeValue,
    minimum_present: bool,
    maximum_type: wire::AttributeValue,
    maximum_present: bool,
) -> Result<(), ConfigurationError> {
    if minimum_type != wire::AttributeValue::NONE {
        return Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::BoundsMinimum,
            FieldProblem::WrongUnionTag {
                expected: wire::AttributeValue::NONE,
                actual: minimum_type,
            },
        )));
    }
    if maximum_type != wire::AttributeValue::NONE {
        return Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::BoundsMaximum,
            FieldProblem::WrongUnionTag {
                expected: wire::AttributeValue::NONE,
                actual: maximum_type,
            },
        )));
    }
    if minimum_present || maximum_present {
        return Err(ConfigurationError::Field(FieldError::new(
            FieldIdentity::Bounds,
            FieldProblem::Invalid,
        )));
    }
    Ok(())
}

pub(crate) fn decode_capability_value_expected(
    field: FieldIdentity,
    expected: CapabilityValueKind,
    tag: wire::AttributeValue,
    table: Option<flatbuffers::Table<'_>>,
) -> Result<CapabilityValue, ConfigurationError> {
    if tag == wire::AttributeValue::NONE {
        return Err(capability_value_field_error(
            field,
            FieldProblem::WrongUnionTag {
                expected: expected.union_tag(),
                actual: tag,
            },
        ));
    }
    let actual = CapabilityValueKind::from_union_tag(tag)
        .ok_or_else(|| capability_value_field_error(field, FieldProblem::UnknownUnionTag(tag)))?;
    if actual != expected {
        return Err(capability_value_field_error(
            field,
            FieldProblem::WrongUnionTag {
                expected: expected.union_tag(),
                actual: tag,
            },
        ));
    }
    decode_capability_value(field, tag, table)
}

pub(crate) fn capability_default_matches(
    actual: wire::AttributeCapability<'_>,
    expected: Option<&CapabilityValue>,
) -> Result<bool, ConfigurationError> {
    match expected {
        None => {
            let tag = actual.default_value_type();
            if tag == wire::AttributeValue::NONE
                && actual.default_value().is_none()
                && actual.default_is_absent()
            {
                return Ok(true);
            }
            if tag != wire::AttributeValue::NONE
                && CapabilityValueKind::from_union_tag(tag).is_none()
            {
                return Err(capability_value_field_error(
                    FieldIdentity::DefaultValue,
                    FieldProblem::UnknownUnionTag(tag),
                ));
            }
            Err(capability_value_field_error(
                FieldIdentity::DefaultValue,
                FieldProblem::WrongUnionTag {
                    expected: wire::AttributeValue::NONE,
                    actual: tag,
                },
            ))
        }
        Some(value) => {
            let decoded = decode_capability_value_expected(
                FieldIdentity::DefaultValue,
                value.kind(),
                actual.default_value_type(),
                actual.default_value(),
            )?;
            Ok(!actual.default_is_absent() && decoded == *value)
        }
    }
}
