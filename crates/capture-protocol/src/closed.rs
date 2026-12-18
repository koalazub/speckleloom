macro_rules! closed_wire_enum {
    ($name:ident, $repr:ty, [$first:ident = $first_value:expr $(, $variant:ident = $value:expr)* $(,)?]) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[repr($repr)]
        pub enum $name {
            $first,
            $($variant),*
        }

        impl Default for $name {
            fn default() -> Self {
                Self::$first
            }
        }

        impl $name {
            pub const ALL: &'static [Self] = &[Self::$first, $(Self::$variant),*];
            pub const ENUM_VALUES: &'static [Self] = Self::ALL;

            pub const fn variant_name(self) -> Option<&'static str> {
                Some(self.name())
            }

            pub const fn name(self) -> &'static str {
                match self {
                    Self::$first => stringify!($first),
                    $(Self::$variant => stringify!($variant)),*
                }
            }

            pub const fn raw_value(self) -> $repr {
                match self {
                    Self::$first => $first_value,
                    $(Self::$variant => $value),*
                }
            }

            pub const fn from_raw(value: $repr) -> Option<Self> {
                match value {
                    $first_value => Some(Self::$first),
                    $($value => Some(Self::$variant)),*,
                    _ => None,
                }
            }

            pub fn try_from_wire(value: crate::bindings::$name) -> Result<Self, UnknownWireEnum> {
                Self::from_raw(value.0).ok_or(UnknownWireEnum {
                    enum_name: stringify!($name),
                    raw: value.0 as u16,
                })
            }

            pub const fn wire(self) -> crate::bindings::$name {
                crate::bindings::$name(self.raw_value())
            }
        }

        impl TryFrom<crate::bindings::$name> for $name {
            type Error = UnknownWireEnum;

            fn try_from(value: crate::bindings::$name) -> Result<Self, Self::Error> {
                Self::try_from_wire(value)
            }
        }

        impl From<$name> for crate::bindings::$name {
            fn from(value: $name) -> Self {
                value.wire()
            }
        }

        impl PartialEq<crate::bindings::$name> for $name {
            fn eq(&self, other: &crate::bindings::$name) -> bool {
                self.raw_value() == other.0
            }
        }

        impl PartialEq<$name> for crate::bindings::$name {
            fn eq(&self, other: &$name) -> bool {
                self.0 == other.raw_value()
            }
        }
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnknownWireEnum {
    pub enum_name: &'static str,
    pub raw: u16,
}

impl std::fmt::Display for UnknownWireEnum {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "unknown {} discriminant {}",
            self.enum_name, self.raw
        )
    }
}

impl std::error::Error for UnknownWireEnum {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownMetadataName {
    pub enum_name: &'static str,
    pub value: String,
}

impl std::fmt::Display for UnknownMetadataName {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "unknown {} metadata name {:?}",
            self.enum_name, self.value
        )
    }
}

impl std::error::Error for UnknownMetadataName {}

macro_rules! closed_wire_metadata_names {
    ($name:ident { $($variant:ident => ($wire:literal, $legacy:literal)),+ $(,)? }) => {
        impl $name {
            pub const fn metadata_name(self) -> &'static str {
                match self {
                    $(Self::$variant => $wire),+
                }
            }

            pub fn parse_metadata_name(value: &str) -> Result<Self, UnknownMetadataName> {
                match value {
                    $($wire => Ok(Self::$variant),)+
                    _ => Err(UnknownMetadataName {
                        enum_name: stringify!($name),
                        value: value.to_owned(),
                    }),
                }
            }

            pub fn parse_recorded_metadata_name(value: &str) -> Result<Self, UnknownMetadataName> {
                match value {
                    $($wire => Ok(Self::$variant), $legacy => Ok(Self::$variant),)+
                    _ => Err(UnknownMetadataName {
                        enum_name: stringify!($name),
                        value: value.to_owned(),
                    }),
                }
            }
        }
    };
}

closed_wire_enum!(Source, u8, [Camera = 0, Synthetic = 1, Replay = 2,]);

closed_wire_enum!(
    CommandKind,
    u8,
    [
        StartRecording = 0,
        StopRecording = 1,
        PausePreview = 2,
        ResumePreview = 3,
        Shutdown = 4,
        EnableRerun = 5,
        DisableRerun = 6,
        StartHotPixelBaseline = 7,
        StopHotPixelBaseline = 8,
        ReconnectPiezo = 9,
    ]
);

closed_wire_enum!(
    ContextValueState,
    u8,
    [Unknown = 0, NotApplicable = 1, Known = 2,]
);

closed_wire_enum!(
    RecordingPhase,
    u8,
    [
        Idle = 0,
        Starting = 1,
        Recording = 2,
        Flushing = 3,
        Completed = 4,
        Failed = 5,
    ]
);

closed_wire_enum!(
    RecordingOutcome,
    u8,
    [
        Unknown = 0,
        Completed = 1,
        FailedIncomplete = 2,
        AbortedIncomplete = 3,
        Rejected = 4,
    ]
);

closed_wire_enum!(
    RawEvidencePhase,
    u8,
    [
        Idle = 0,
        Recording = 1,
        Finalizing = 2,
        Complete = 3,
        Failed = 4,
    ]
);

closed_wire_enum!(
    DerivedMcapPhase,
    u8,
    [
        Idle = 0,
        Live = 1,
        LiveUnavailable = 2,
        DerivingFromRaw = 3,
        Complete = 4,
        Unavailable = 5,
    ]
);

closed_wire_enum!(
    VisualizationPhase,
    u8,
    [Disabled = 0, Connecting = 1, Connected = 2, Failed = 3,]
);

closed_wire_enum!(
    PiezoPhase,
    u8,
    [Absent = 0, Connecting = 1, Streaming = 2, Failed = 3,]
);

closed_wire_enum!(
    DeviceModel,
    u8,
    [Unknown = 0, PropheseeEvk4 = 1, PropheseeEvk3Hd = 2,]
);

closed_wire_enum!(
    ClockValue,
    u8,
    [Internal = 0, InternalWithOutputEnabled = 1, External = 2,]
);

closed_wire_enum!(
    ConnectionKind,
    u8,
    [
        Unknown = 0,
        UsbUnknown = 1,
        UsbLow = 2,
        UsbFull = 3,
        UsbHigh = 4,
        UsbSuper = 5,
        UsbSuperPlus = 6,
        Ethernet = 7,
    ]
);

closed_wire_enum!(
    AttributeId,
    u16,
    [
        Unknown = 0,
        BiasPr = 1,
        BiasFo = 2,
        BiasHpf = 3,
        BiasDiffOn = 4,
        BiasDiff = 5,
        BiasDiffOff = 6,
        BiasInv = 7,
        BiasRefr = 8,
        BiasReqpuy = 9,
        BiasReqpux = 10,
        BiasSendreqpdy = 11,
        BiasUnknown1 = 12,
        BiasUnknown2 = 13,
        XMask = 14,
        YMask = 15,
        PixelMask = 16,
        MaskIntersectionOnly = 17,
        EnableExternalTrigger = 18,
        Clock = 19,
        RateLimiter = 20,
        EnableOutput = 21,
        RingBufferLength = 22,
        RingLength = 23,
        ParallelSubmissions = 24,
        IteratorTimeout = 25,
        RawPackets = 26,
        SerialSelector = 27,
        AddressSelector = 28,
        IteratorMaximumRawPackets = 29,
        DeviceSerial = 30,
        SensorWidth = 31,
        SensorHeight = 32,
        DeviceName = 33,
        Connection = 34,
        TemperatureCelsius = 35,
        Illuminance = 36,
        Backlog = 37,
        Overflow = 38,
        SystemTime = 39,
        RawPacketsReceived = 40,
        DroppedPackets = 41,
        CurrentSensorTime = 42,
        ClearBacklog = 43,
    ]
);

closed_wire_enum!(
    AttributeValueType,
    u8,
    [
        Unknown = 0,
        Int16 = 1,
        UInt16 = 2,
        UInt32 = 3,
        UInt64 = 4,
        Float64 = 5,
        Boolean = 6,
        Clock = 7,
        UInt64Vector = 8,
        RateLimiter = 9,
        String = 10,
        Connection = 11,
        Int64 = 12,
    ]
);

closed_wire_enum!(
    AttributeUnit,
    u8,
    [
        Unspecified = 0,
        Microseconds = 1,
        EventsPerPeriod = 2,
        Bytes = 3,
        Buffers = 4,
        Transfers = 5,
        Seconds = 6,
        Celsius = 7,
        Pixels = 8,
        Events = 9,
        Packets = 10,
        BitWords = 11,
    ]
);

closed_wire_enum!(
    DefaultProvenance,
    u8,
    [
        Unknown = 0,
        DriverFactory = 1,
        HostTransport = 2,
        NoDefault = 3,
        DriverCompiledConfiguration = 4,
    ]
);

closed_wire_enum!(
    ConstraintKnowledge,
    u8,
    [Unknown = 0, Known = 1, NotApplicable = 2,]
);

closed_wire_enum!(
    ConstraintProvenance,
    u8,
    [
        Unknown = 0,
        DriverDocumentation = 1,
        DeviceReadback = 2,
        Geometry = 3,
        WireType = 4,
        ApplicationInvariant = 5,
    ]
);

closed_wire_enum!(
    ChangeMode,
    u8,
    [
        Unknown = 0,
        LiveUpdate = 1,
        ReopenRequired = 2,
        ReadOnly = 3,
    ]
);

closed_wire_enum!(
    ReadbackMode,
    u8,
    [
        Unknown = 0,
        DeviceReadback = 1,
        ApplicationShadow = 2,
        Unavailable = 3,
    ]
);

closed_wire_enum!(
    ValueOrigin,
    u8,
    [
        Unknown = 0,
        DriverDefault = 1,
        ApplicationRequest = 2,
        DeviceReadback = 3,
        ApplicationShadow = 4,
    ]
);

closed_wire_enum!(
    ApplyStatus,
    u8,
    [
        NotRequested = 0,
        Pending = 1,
        Rejected = 2,
        Submitted = 3,
        DriverCallReturned = 4,
        AppliedUnverified = 5,
        VerifiedReadback = 6,
        Failed = 7,
    ]
);

closed_wire_enum!(
    SensorConfigurationPolicy,
    u8,
    [FreezeDuringRecording = 0, ExplicitOverrideRequired = 1,]
);

closed_wire_enum!(
    VisualizationSamplingPolicy,
    u8,
    [ReplaceLatest = 0, FixedRate = 1,]
);

closed_wire_enum!(DisplayMode, u8, [Manual = 0, Automatic = 1,]);

closed_wire_enum!(DisplayPreset, u8, [Balanced = 0, Detail = 1, Context = 2,]);

closed_wire_enum!(
    DisplayAdjustmentReason,
    u8,
    [
        Unknown = 0,
        Manual = 1,
        AwaitingStatistics = 2,
        TargetEventCount = 3,
        MinimumWindow = 4,
        MaximumWindow = 5,
    ]
);

closed_wire_enum!(
    DisplayAdjustmentProvenance,
    u8,
    [
        Unknown = 0,
        ApplicationPolicy = 1,
        EventBatchSensorClock = 2,
        ManualRequest = 3,
    ]
);

closed_wire_enum!(
    FeatureId,
    u8,
    [NoiseFilter = 0, AntiFlicker = 1, AutoExposure = 2,]
);

closed_wire_enum!(
    FeatureSupport,
    u8,
    [NotImplemented = 0, NotDeviceFeature = 1,]
);

closed_wire_enum!(
    HotPixelBaselineStatus,
    u8,
    [
        Idle = 0,
        Running = 1,
        Completed = 2,
        Cancelled = 3,
        RejectedStaleGeneration = 4,
        RejectedAlreadyRunning = 5,
        RejectedUnknownGeneration = 6,
        RejectedNotIdle = 7,
        RejectedGeometry = 8,
    ]
);

closed_wire_enum!(PixelMaskSupport, u8, [Unsupported = 0, Supported = 1,]);

closed_wire_enum!(
    PixelMaskEncodingKind,
    u8,
    [
        Unsupported = 0,
        RowMajorCode = 1,
        PackedCoordinateList = 2,
        Bitmap = 3,
    ]
);

closed_wire_metadata_names!(
    RecordingPhase {
        Idle => ("IDLE", "Idle"),
        Starting => ("STARTING", "Starting"),
        Recording => ("RECORDING", "Recording"),
        Flushing => ("FLUSHING", "Flushing"),
        Completed => ("COMPLETED", "Completed"),
        Failed => ("FAILED", "Failed"),
    }
);

closed_wire_metadata_names!(
    ReadbackMode {
        Unknown => ("UNKNOWN", "Unknown"),
        DeviceReadback => ("DEVICE_READBACK", "DeviceReadback"),
        ApplicationShadow => ("APPLICATION_SHADOW", "ApplicationShadow"),
        Unavailable => ("UNAVAILABLE", "Unavailable"),
    }
);

closed_wire_metadata_names!(
    ValueOrigin {
        Unknown => ("UNKNOWN", "Unknown"),
        DriverDefault => ("DRIVER_DEFAULT", "DriverDefault"),
        ApplicationRequest => ("APPLICATION_REQUEST", "ApplicationRequest"),
        DeviceReadback => ("DEVICE_READBACK", "DeviceReadback"),
        ApplicationShadow => ("APPLICATION_SHADOW", "ApplicationShadow"),
    }
);

closed_wire_metadata_names!(
    ApplyStatus {
        NotRequested => ("NOT_REQUESTED", "NotRequested"),
        Pending => ("PENDING", "Pending"),
        Rejected => ("REJECTED", "Rejected"),
        Submitted => ("SUBMITTED", "Submitted"),
        DriverCallReturned => ("DRIVER_CALL_RETURNED", "DriverCallReturned"),
        AppliedUnverified => ("APPLIED_UNVERIFIED", "AppliedUnverified"),
        VerifiedReadback => ("VERIFIED_READBACK", "VerifiedReadback"),
        Failed => ("FAILED", "Failed"),
    }
);

closed_wire_metadata_names!(
    SensorConfigurationPolicy {
        FreezeDuringRecording => ("FREEZE_DURING_RECORDING", "FreezeDuringRecording"),
        ExplicitOverrideRequired => ("EXPLICIT_OVERRIDE_REQUIRED", "ExplicitOverrideRequired"),
    }
);

closed_wire_metadata_names!(
    HotPixelBaselineStatus {
        Idle => ("IDLE", "Idle"),
        Running => ("RUNNING", "Running"),
        Completed => ("COMPLETED", "Completed"),
        Cancelled => ("CANCELLED", "Cancelled"),
        RejectedStaleGeneration => ("REJECTED_STALE_GENERATION", "RejectedStaleGeneration"),
        RejectedAlreadyRunning => ("REJECTED_ALREADY_RUNNING", "RejectedAlreadyRunning"),
        RejectedUnknownGeneration => ("REJECTED_UNKNOWN_GENERATION", "RejectedUnknownGeneration"),
        RejectedNotIdle => ("REJECTED_NOT_IDLE", "RejectedNotIdle"),
        RejectedGeometry => ("REJECTED_GEOMETRY", "RejectedGeometry"),
    }
);

#[cfg(test)]
mod tests {
    use super::*;

    fn names(values: &[&'static str]) -> Vec<&'static str> {
        values.to_vec()
    }

    #[test]
    fn persisted_wire_enums_pin_exact_screaming_snake_metadata_names() {
        assert_eq!(
            RecordingPhase::ALL
                .iter()
                .map(|value| value.metadata_name())
                .collect::<Vec<_>>(),
            names(&[
                "IDLE",
                "STARTING",
                "RECORDING",
                "FLUSHING",
                "COMPLETED",
                "FAILED"
            ])
        );
        assert_eq!(
            ReadbackMode::ALL
                .iter()
                .map(|value| value.metadata_name())
                .collect::<Vec<_>>(),
            names(&[
                "UNKNOWN",
                "DEVICE_READBACK",
                "APPLICATION_SHADOW",
                "UNAVAILABLE"
            ])
        );
        assert_eq!(
            ValueOrigin::ALL
                .iter()
                .map(|value| value.metadata_name())
                .collect::<Vec<_>>(),
            names(&[
                "UNKNOWN",
                "DRIVER_DEFAULT",
                "APPLICATION_REQUEST",
                "DEVICE_READBACK",
                "APPLICATION_SHADOW",
            ])
        );
        assert_eq!(
            ApplyStatus::ALL
                .iter()
                .map(|value| value.metadata_name())
                .collect::<Vec<_>>(),
            names(&[
                "NOT_REQUESTED",
                "PENDING",
                "REJECTED",
                "SUBMITTED",
                "DRIVER_CALL_RETURNED",
                "APPLIED_UNVERIFIED",
                "VERIFIED_READBACK",
                "FAILED",
            ])
        );
        assert_eq!(
            SensorConfigurationPolicy::ALL
                .iter()
                .map(|value| value.metadata_name())
                .collect::<Vec<_>>(),
            names(&["FREEZE_DURING_RECORDING", "EXPLICIT_OVERRIDE_REQUIRED"])
        );
        assert_eq!(
            HotPixelBaselineStatus::ALL
                .iter()
                .map(|value| value.metadata_name())
                .collect::<Vec<_>>(),
            names(&[
                "IDLE",
                "RUNNING",
                "COMPLETED",
                "CANCELLED",
                "REJECTED_STALE_GENERATION",
                "REJECTED_ALREADY_RUNNING",
                "REJECTED_UNKNOWN_GENERATION",
                "REJECTED_NOT_IDLE",
                "REJECTED_GEOMETRY",
            ])
        );
    }

    fn assert_round_trip<T: Copy + std::fmt::Debug + PartialEq>(
        values: &[(T, &str, &str)],
        parse_metadata_name: fn(&str) -> Result<T, UnknownMetadataName>,
        parse_recorded_metadata_name: fn(&str) -> Result<T, UnknownMetadataName>,
        metadata_name: fn(T) -> &'static str,
        enum_name: &'static str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        for (value, wire, legacy) in values {
            assert_eq!(metadata_name(*value), *wire);
            assert_eq!(parse_metadata_name(wire)?, *value);
            assert_eq!(parse_recorded_metadata_name(wire)?, *value);
            assert_eq!(parse_recorded_metadata_name(legacy)?, *value);
            assert_eq!(
                parse_metadata_name(legacy),
                Err(UnknownMetadataName {
                    enum_name,
                    value: (*legacy).to_owned(),
                })
            );
        }
        Ok(())
    }

    #[test]
    fn recorded_metadata_names_parse_canonical_and_legacy_names_exhaustively()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_round_trip(
            &[
                (RecordingPhase::Idle, "IDLE", "Idle"),
                (RecordingPhase::Starting, "STARTING", "Starting"),
                (RecordingPhase::Recording, "RECORDING", "Recording"),
                (RecordingPhase::Flushing, "FLUSHING", "Flushing"),
                (RecordingPhase::Completed, "COMPLETED", "Completed"),
                (RecordingPhase::Failed, "FAILED", "Failed"),
            ],
            RecordingPhase::parse_metadata_name,
            RecordingPhase::parse_recorded_metadata_name,
            RecordingPhase::metadata_name,
            "RecordingPhase",
        )?;
        assert_round_trip(
            &[
                (ReadbackMode::Unknown, "UNKNOWN", "Unknown"),
                (
                    ReadbackMode::DeviceReadback,
                    "DEVICE_READBACK",
                    "DeviceReadback",
                ),
                (
                    ReadbackMode::ApplicationShadow,
                    "APPLICATION_SHADOW",
                    "ApplicationShadow",
                ),
                (ReadbackMode::Unavailable, "UNAVAILABLE", "Unavailable"),
            ],
            ReadbackMode::parse_metadata_name,
            ReadbackMode::parse_recorded_metadata_name,
            ReadbackMode::metadata_name,
            "ReadbackMode",
        )?;
        assert_round_trip(
            &[
                (ValueOrigin::Unknown, "UNKNOWN", "Unknown"),
                (
                    ValueOrigin::DriverDefault,
                    "DRIVER_DEFAULT",
                    "DriverDefault",
                ),
                (
                    ValueOrigin::ApplicationRequest,
                    "APPLICATION_REQUEST",
                    "ApplicationRequest",
                ),
                (
                    ValueOrigin::DeviceReadback,
                    "DEVICE_READBACK",
                    "DeviceReadback",
                ),
                (
                    ValueOrigin::ApplicationShadow,
                    "APPLICATION_SHADOW",
                    "ApplicationShadow",
                ),
            ],
            ValueOrigin::parse_metadata_name,
            ValueOrigin::parse_recorded_metadata_name,
            ValueOrigin::metadata_name,
            "ValueOrigin",
        )?;
        assert_round_trip(
            &[
                (ApplyStatus::NotRequested, "NOT_REQUESTED", "NotRequested"),
                (ApplyStatus::Pending, "PENDING", "Pending"),
                (ApplyStatus::Rejected, "REJECTED", "Rejected"),
                (ApplyStatus::Submitted, "SUBMITTED", "Submitted"),
                (
                    ApplyStatus::DriverCallReturned,
                    "DRIVER_CALL_RETURNED",
                    "DriverCallReturned",
                ),
                (
                    ApplyStatus::AppliedUnverified,
                    "APPLIED_UNVERIFIED",
                    "AppliedUnverified",
                ),
                (
                    ApplyStatus::VerifiedReadback,
                    "VERIFIED_READBACK",
                    "VerifiedReadback",
                ),
                (ApplyStatus::Failed, "FAILED", "Failed"),
            ],
            ApplyStatus::parse_metadata_name,
            ApplyStatus::parse_recorded_metadata_name,
            ApplyStatus::metadata_name,
            "ApplyStatus",
        )?;
        assert_round_trip(
            &[
                (
                    SensorConfigurationPolicy::FreezeDuringRecording,
                    "FREEZE_DURING_RECORDING",
                    "FreezeDuringRecording",
                ),
                (
                    SensorConfigurationPolicy::ExplicitOverrideRequired,
                    "EXPLICIT_OVERRIDE_REQUIRED",
                    "ExplicitOverrideRequired",
                ),
            ],
            SensorConfigurationPolicy::parse_metadata_name,
            SensorConfigurationPolicy::parse_recorded_metadata_name,
            SensorConfigurationPolicy::metadata_name,
            "SensorConfigurationPolicy",
        )?;
        assert_round_trip(
            &[
                (HotPixelBaselineStatus::Idle, "IDLE", "Idle"),
                (HotPixelBaselineStatus::Running, "RUNNING", "Running"),
                (HotPixelBaselineStatus::Completed, "COMPLETED", "Completed"),
                (HotPixelBaselineStatus::Cancelled, "CANCELLED", "Cancelled"),
                (
                    HotPixelBaselineStatus::RejectedStaleGeneration,
                    "REJECTED_STALE_GENERATION",
                    "RejectedStaleGeneration",
                ),
                (
                    HotPixelBaselineStatus::RejectedAlreadyRunning,
                    "REJECTED_ALREADY_RUNNING",
                    "RejectedAlreadyRunning",
                ),
                (
                    HotPixelBaselineStatus::RejectedUnknownGeneration,
                    "REJECTED_UNKNOWN_GENERATION",
                    "RejectedUnknownGeneration",
                ),
                (
                    HotPixelBaselineStatus::RejectedNotIdle,
                    "REJECTED_NOT_IDLE",
                    "RejectedNotIdle",
                ),
                (
                    HotPixelBaselineStatus::RejectedGeometry,
                    "REJECTED_GEOMETRY",
                    "RejectedGeometry",
                ),
            ],
            HotPixelBaselineStatus::parse_metadata_name,
            HotPixelBaselineStatus::parse_recorded_metadata_name,
            HotPixelBaselineStatus::metadata_name,
            "HotPixelBaselineStatus",
        )?;
        for invalid in ["", "applied_unverified", "APPLIED-UNVERIFIED", "unknown"] {
            assert_eq!(
                ApplyStatus::parse_metadata_name(invalid),
                Err(UnknownMetadataName {
                    enum_name: "ApplyStatus",
                    value: invalid.into(),
                })
            );
        }
        Ok(())
    }

    #[test]
    fn source_command_kind_and_context_state_convert_wire_discriminants_exhaustively() {
        for value in Source::ALL {
            assert_eq!(Source::try_from(value.wire()), Ok(*value));
            assert_eq!(crate::bindings::Source::from(*value), value.wire());
            assert_eq!(Source::from_raw(value.raw_value()), Some(*value));
        }
        assert_eq!(Source::from_raw(3), None);
        assert_eq!(
            Source::try_from(crate::bindings::Source(3)),
            Err(UnknownWireEnum {
                enum_name: "Source",
                raw: 3,
            })
        );
        for value in CommandKind::ALL {
            assert_eq!(CommandKind::try_from(value.wire()), Ok(*value));
            assert_eq!(crate::bindings::CommandKind::from(*value), value.wire());
            assert_eq!(CommandKind::from_raw(value.raw_value()), Some(*value));
        }
        assert_eq!(CommandKind::from_raw(10), None);
        assert_eq!(
            CommandKind::try_from(crate::bindings::CommandKind(250)),
            Err(UnknownWireEnum {
                enum_name: "CommandKind",
                raw: 250,
            })
        );
        for value in ContextValueState::ALL {
            assert_eq!(ContextValueState::try_from(value.wire()), Ok(*value));
            assert_eq!(
                crate::bindings::ContextValueState::from(*value),
                value.wire()
            );
            assert_eq!(ContextValueState::from_raw(value.raw_value()), Some(*value));
        }
        assert_eq!(ContextValueState::from_raw(3), None);
        assert_eq!(
            ContextValueState::try_from(crate::bindings::ContextValueState(3)),
            Err(UnknownWireEnum {
                enum_name: "ContextValueState",
                raw: 3,
            })
        );
    }
}
