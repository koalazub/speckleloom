macro_rules! closed_wire_enum {
    ($name:ident, $repr:ty, [$($variant:ident = $value:expr),+ $(,)?]) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[repr($repr)]
        pub enum $name {
            $($variant),+
        }

        impl Default for $name {
            fn default() -> Self {
                Self::ALL[0]
            }
        }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];
            pub const ENUM_VALUES: &'static [Self] = Self::ALL;

            pub const fn variant_name(self) -> Option<&'static str> {
                Some(self.name())
            }

            pub const fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => stringify!($variant)),+
                }
            }

            pub const fn raw_value(self) -> $repr {
                match self {
                    $(Self::$variant => $value),+
                }
            }

            pub const fn from_raw(value: $repr) -> Option<Self> {
                match value {
                    $($value => Some(Self::$variant)),+,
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
