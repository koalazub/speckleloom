use std::fmt;

use super::capabilities::{NATIVE_DRIVER_NAME, NATIVE_DRIVER_VERSION};
use super::model::{
    Biases, CapabilityBounds, CapabilityValue, ConfigurationError, FieldError, FieldIdentity,
    FieldProblem,
};
use crate::wire;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum BiasField {
    Pr,
    Fo,
    Hpf,
    DiffOn,
    Diff,
    DiffOff,
    Inv,
    Refr,
    Reqpuy,
    Reqpux,
    Sendreqpdy,
    Unknown1,
    Unknown2,
}

impl BiasField {
    pub const ALL: [Self; 13] = [
        Self::Pr,
        Self::Fo,
        Self::Hpf,
        Self::DiffOn,
        Self::Diff,
        Self::DiffOff,
        Self::Inv,
        Self::Refr,
        Self::Reqpuy,
        Self::Reqpux,
        Self::Sendreqpdy,
        Self::Unknown1,
        Self::Unknown2,
    ];

    pub const COUNT: usize = Self::ALL.len();

    pub const fn index(self) -> usize {
        match self {
            Self::Pr => 0,
            Self::Fo => 1,
            Self::Hpf => 2,
            Self::DiffOn => 3,
            Self::Diff => 4,
            Self::DiffOff => 5,
            Self::Inv => 6,
            Self::Refr => 7,
            Self::Reqpuy => 8,
            Self::Reqpux => 9,
            Self::Sendreqpdy => 10,
            Self::Unknown1 => 11,
            Self::Unknown2 => 12,
        }
    }

    pub fn descriptor(self) -> &'static BiasFieldDescriptor {
        let [
            pr,
            fo,
            hpf,
            diff_on,
            diff,
            diff_off,
            inv,
            refr,
            reqpuy,
            reqpux,
            sendreqpdy,
            unknown_1,
            unknown_2,
        ] = &BIAS_FIELD_DESCRIPTORS;
        match self {
            Self::Pr => pr,
            Self::Fo => fo,
            Self::Hpf => hpf,
            Self::DiffOn => diff_on,
            Self::Diff => diff,
            Self::DiffOff => diff_off,
            Self::Inv => inv,
            Self::Refr => refr,
            Self::Reqpuy => reqpuy,
            Self::Reqpux => reqpux,
            Self::Sendreqpdy => sendreqpdy,
            Self::Unknown1 => unknown_1,
            Self::Unknown2 => unknown_2,
        }
    }

    pub fn id(self) -> wire::AttributeId {
        self.descriptor().id
    }

    pub fn attribute_number(self) -> u16 {
        self.id().raw_value()
    }

    pub fn path(self) -> &'static str {
        self.descriptor().path
    }

    pub fn key(self) -> &'static str {
        self.descriptor().key
    }

    pub fn name(self) -> &'static str {
        self.key()
    }

    pub fn label(self) -> &'static str {
        self.descriptor().label
    }

    pub fn context_label(self) -> &'static str {
        self.descriptor().context_label
    }

    pub fn semantics(self) -> &'static str {
        self.descriptor().semantics
    }

    pub fn writability(self) -> BiasWritability {
        self.descriptor().writability
    }

    pub fn bounds_policy(self) -> BiasBoundsPolicy {
        self.descriptor().bounds_policy
    }

    pub fn from_attribute_id(id: wire::AttributeId) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|field| field.id().raw_value() == id.raw_value())
    }

    pub fn from_attribute_number(number: u16) -> Option<Self> {
        wire::AttributeId::from_raw(number).and_then(Self::from_attribute_id)
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|field| field.name() == name)
    }

    pub fn value(self, biases: &Biases) -> i16 {
        (self.descriptor().read_config)(biases)
    }

    pub fn set(self, biases: &mut Biases, value: i16) {
        (self.descriptor().write_config)(biases, value)
    }

    pub fn wire_value(self, biases: &wire::Biases<'_>) -> i16 {
        (self.descriptor().read_wire)(biases)
    }

    pub(crate) fn set_wire_args(self, args: &mut wire::BiasesArgs, value: i16) {
        (self.descriptor().write_wire)(args, value)
    }

    pub(crate) fn native_evk4_default(self) -> i16 {
        self.descriptor().native_evk4_default
    }

    pub(crate) fn evk3_default(self) -> Option<i16> {
        self.descriptor().evk3_default
    }

    pub(crate) fn native_dependency(self) -> &'static str {
        self.descriptor().native_dependency
    }

    pub(crate) fn evk3_dependency(self) -> &'static str {
        self.descriptor().evk3_dependency
    }

    pub fn bounds_policy_for(
        self,
        model: wire::DeviceModel,
        driver_name: &str,
        driver_version: &str,
    ) -> BiasBoundsPolicy {
        match self.bounds_policy() {
            BiasBoundsPolicy::NativeThresholdRepresentation
                if model == wire::DeviceModel::PropheseeEvk4
                    && driver_name == NATIVE_DRIVER_NAME
                    && driver_version == NATIVE_DRIVER_VERSION =>
            {
                BiasBoundsPolicy::NativeThresholdRepresentation
            }
            BiasBoundsPolicy::NativeThresholdRepresentation
            | BiasBoundsPolicy::ReportedSafeBounds => BiasBoundsPolicy::ReportedSafeBounds,
        }
    }

    pub const fn field_error(self, problem: FieldProblem) -> ConfigurationError {
        ConfigurationError::Field(FieldError::new(FieldIdentity::Bias(self), problem))
    }

    pub fn register_code(self, value: i16) -> Result<u8, BiasRegisterError> {
        if !BiasBounds::unsigned_byte().contains(value) {
            return Err(BiasRegisterError { field: self, value });
        }
        match u8::try_from(value) {
            Ok(code) => Ok(code),
            Err(_) => Err(BiasRegisterError { field: self, value }),
        }
    }
}

impl fmt::Display for BiasField {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.path())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BiasWritability {
    Writable,
    Unqualified,
    SharedReference,
}

impl BiasWritability {
    pub const fn is_writable(self) -> bool {
        matches!(self, Self::Writable)
    }

    pub const fn is_control_visible(self) -> bool {
        !matches!(self, Self::Unqualified)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BiasBoundsPolicy {
    ReportedSafeBounds,
    NativeThresholdRepresentation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BiasBounds {
    minimum: i16,
    maximum: i16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BiasBoundsError;

impl fmt::Display for BiasBoundsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("bias bounds minimum exceeds maximum")
    }
}

impl std::error::Error for BiasBoundsError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BiasRegisterError {
    pub field: BiasField,
    pub value: i16,
}

impl fmt::Display for BiasRegisterError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} raw register value {} must fit u8 (0..=255)",
            self.field.path(),
            self.value
        )
    }
}

impl std::error::Error for BiasRegisterError {}

impl BiasBounds {
    pub const fn new(minimum: i16, maximum: i16) -> Result<Self, BiasBoundsError> {
        if minimum > maximum {
            return Err(BiasBoundsError);
        }
        Ok(Self { minimum, maximum })
    }

    pub const fn unsigned_byte() -> Self {
        Self {
            minimum: 0,
            maximum: u8::MAX as i16,
        }
    }

    pub const fn minimum(self) -> i16 {
        self.minimum
    }

    pub const fn maximum(self) -> i16 {
        self.maximum
    }

    pub const fn contains(self, value: i16) -> bool {
        value >= self.minimum && value <= self.maximum
    }

    pub const fn is_within_unsigned_byte(self) -> bool {
        let register = Self::unsigned_byte();
        register.contains(self.minimum) && register.contains(self.maximum)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BiasBoundsTable {
    entries: [Option<BiasBounds>; BiasField::COUNT],
}

impl Default for BiasBoundsTable {
    fn default() -> Self {
        Self::new()
    }
}

impl BiasBoundsTable {
    pub const fn new() -> Self {
        Self {
            entries: [None; BiasField::COUNT],
        }
    }

    pub fn get(&self, field: BiasField) -> Option<BiasBounds> {
        match self.entries.get(field.index()) {
            Some(entry) => *entry,
            None => None,
        }
    }

    pub fn insert(&mut self, field: BiasField, bounds: BiasBounds) -> Option<BiasBounds> {
        match self.entries.get_mut(field.index()) {
            Some(entry) => entry.replace(bounds),
            None => None,
        }
    }

    pub fn remove(&mut self, field: BiasField) -> Option<BiasBounds> {
        match self.entries.get_mut(field.index()) {
            Some(entry) => entry.take(),
            None => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BiasDescriptorBounds {
    Unknown,
    Reported(BiasBounds),
    NativeThresholdWireRepresentation(BiasBounds),
}

impl BiasBoundsPolicy {
    pub fn capability_bounds(
        self,
        field: BiasField,
        reported: Option<&BiasBoundsTable>,
    ) -> Result<CapabilityBounds, ConfigurationError> {
        match self {
            Self::NativeThresholdRepresentation => {
                if reported.and_then(|table| table.get(field)).is_some() {
                    return Err(field.field_error(FieldProblem::InvalidBounds));
                }
                let bounds = BiasBounds::unsigned_byte();
                Ok(CapabilityBounds {
                    knowledge: wire::ConstraintKnowledge::Known,
                    provenance: wire::ConstraintProvenance::WireType,
                    minimum: Some(CapabilityValue::Int16(bounds.minimum())),
                    maximum: Some(CapabilityValue::Int16(bounds.maximum())),
                    tuple_length: 0,
                    minimum_provenance: wire::ConstraintProvenance::WireType,
                    maximum_provenance: wire::ConstraintProvenance::WireType,
                })
            }
            Self::ReportedSafeBounds => match reported.and_then(|table| table.get(field)) {
                Some(bounds) => Ok(CapabilityBounds {
                    knowledge: wire::ConstraintKnowledge::Known,
                    provenance: wire::ConstraintProvenance::DeviceReadback,
                    minimum: Some(CapabilityValue::Int16(bounds.minimum())),
                    maximum: Some(CapabilityValue::Int16(bounds.maximum())),
                    tuple_length: 0,
                    minimum_provenance: wire::ConstraintProvenance::DeviceReadback,
                    maximum_provenance: wire::ConstraintProvenance::DeviceReadback,
                }),
                None => Ok(CapabilityBounds {
                    knowledge: wire::ConstraintKnowledge::Unknown,
                    provenance: wire::ConstraintProvenance::Unknown,
                    minimum: None,
                    maximum: None,
                    tuple_length: 0,
                    minimum_provenance: wire::ConstraintProvenance::Unknown,
                    maximum_provenance: wire::ConstraintProvenance::Unknown,
                }),
            },
        }
    }

    pub fn validate_capability_bounds(
        self,
        field: BiasField,
        bounds: &CapabilityBounds,
    ) -> Result<BiasDescriptorBounds, ConfigurationError> {
        match self {
            Self::NativeThresholdRepresentation => {
                let expected = self.capability_bounds(field, None)?;
                if bounds != &expected {
                    return Err(field.field_error(FieldProblem::InvalidBounds));
                }
                Ok(BiasDescriptorBounds::NativeThresholdWireRepresentation(
                    BiasBounds::unsigned_byte(),
                ))
            }
            Self::ReportedSafeBounds => {
                if bounds.knowledge != wire::ConstraintKnowledge::Known {
                    return Ok(BiasDescriptorBounds::Unknown);
                }
                if bounds.provenance != wire::ConstraintProvenance::DeviceReadback
                    || bounds.minimum_provenance != wire::ConstraintProvenance::DeviceReadback
                    || bounds.maximum_provenance != wire::ConstraintProvenance::DeviceReadback
                    || bounds.tuple_length != 0
                {
                    return Err(field.field_error(FieldProblem::InvalidBounds));
                }
                let (Some(CapabilityValue::Int16(minimum)), Some(CapabilityValue::Int16(maximum))) =
                    (&bounds.minimum, &bounds.maximum)
                else {
                    return Err(field.field_error(FieldProblem::InvalidBounds));
                };
                let bounds = match BiasBounds::new(*minimum, *maximum) {
                    Ok(bounds) => bounds,
                    Err(BiasBoundsError) => {
                        return Err(field.field_error(FieldProblem::InvalidBounds));
                    }
                };
                Ok(BiasDescriptorBounds::Reported(bounds))
            }
        }
    }
}

pub struct BiasFieldDescriptor {
    pub field: BiasField,
    pub id: wire::AttributeId,
    pub path: &'static str,
    pub key: &'static str,
    pub label: &'static str,
    pub context_label: &'static str,
    pub semantics: &'static str,
    pub writability: BiasWritability,
    pub bounds_policy: BiasBoundsPolicy,
    native_evk4_default: i16,
    evk3_default: Option<i16>,
    native_dependency: &'static str,
    evk3_dependency: &'static str,
    read_config: fn(&Biases) -> i16,
    write_config: fn(&mut Biases, i16),
    read_wire: for<'a> fn(&wire::Biases<'a>) -> i16,
    write_wire: fn(&mut wire::BiasesArgs, i16),
}

const UNDOCUMENTED_SEMANTICS: &str =
    "Raw driver register name. A user-facing meaning is not verified.";
const NATIVE_UNDOCUMENTED_DEPENDENCY: &str = "Raw 8-bit register exposed by the pinned driver; user-facing sensor semantics are undocumented";
const NATIVE_THRESHOLD_DEPENDENCY: &str = "Unsigned 8-bit raw register representation only (0..=255); not a sensor-qualified safe range or calibrated contrast percentage";
const EVK3_COMPILED_DEPENDENCY: &str =
    "EVK3 driver compiled profile; this worker does not expose an EVK3 configuration route";
const EVK3_ABSENT_DEPENDENCY: &str = "Field has no corresponding EVK3 configuration value";

macro_rules! bias_accessors {
    ($read_config:ident, $write_config:ident, $read_wire:ident, $write_wire:ident, $config_field:ident, $wire_field:ident) => {
        fn $read_config(biases: &Biases) -> i16 {
            biases.$config_field
        }

        fn $write_config(biases: &mut Biases, value: i16) {
            biases.$config_field = value;
        }

        fn $read_wire(biases: &wire::Biases<'_>) -> i16 {
            biases.$wire_field()
        }

        fn $write_wire(args: &mut wire::BiasesArgs, value: i16) {
            args.$wire_field = value;
        }
    };
}

bias_accessors!(
    read_config_pr,
    write_config_pr,
    read_wire_pr,
    write_wire_pr,
    pr,
    pr
);
bias_accessors!(
    read_config_fo,
    write_config_fo,
    read_wire_fo,
    write_wire_fo,
    fo,
    fo
);
bias_accessors!(
    read_config_hpf,
    write_config_hpf,
    read_wire_hpf,
    write_wire_hpf,
    hpf,
    hpf
);
bias_accessors!(
    read_config_diff_on,
    write_config_diff_on,
    read_wire_diff_on,
    write_wire_diff_on,
    diff_on,
    diff_on
);
bias_accessors!(
    read_config_diff,
    write_config_diff,
    read_wire_diff,
    write_wire_diff,
    diff,
    diff
);
bias_accessors!(
    read_config_diff_off,
    write_config_diff_off,
    read_wire_diff_off,
    write_wire_diff_off,
    diff_off,
    diff_off
);
bias_accessors!(
    read_config_inv,
    write_config_inv,
    read_wire_inv,
    write_wire_inv,
    inv,
    inv
);
bias_accessors!(
    read_config_refr,
    write_config_refr,
    read_wire_refr,
    write_wire_refr,
    refr,
    refr
);
bias_accessors!(
    read_config_reqpuy,
    write_config_reqpuy,
    read_wire_reqpuy,
    write_wire_reqpuy,
    reqpuy,
    reqpuy
);
bias_accessors!(
    read_config_reqpux,
    write_config_reqpux,
    read_wire_reqpux,
    write_wire_reqpux,
    reqpux,
    reqpux
);
bias_accessors!(
    read_config_sendreqpdy,
    write_config_sendreqpdy,
    read_wire_sendreqpdy,
    write_wire_sendreqpdy,
    sendreqpdy,
    sendreqpdy
);
bias_accessors!(
    read_config_unknown_1,
    write_config_unknown_1,
    read_wire_unknown_1,
    write_wire_unknown_1,
    unknown_1,
    unknown_1
);
bias_accessors!(
    read_config_unknown_2,
    write_config_unknown_2,
    read_wire_unknown_2,
    write_wire_unknown_2,
    unknown_2,
    unknown_2
);

static BIAS_FIELD_DESCRIPTORS: [BiasFieldDescriptor; BiasField::COUNT] = [
    BiasFieldDescriptor {
        field: BiasField::Pr,
        id: wire::AttributeId::BiasPr,
        path: "biases.pr",
        key: "pr",
        label: "pr",
        context_label: "Photoreceptor",
        semantics: UNDOCUMENTED_SEMANTICS,
        writability: BiasWritability::Unqualified,
        bounds_policy: BiasBoundsPolicy::ReportedSafeBounds,
        native_evk4_default: 0x7c,
        evk3_default: Some(0x69),
        native_dependency: "Raw BiasPr register exists in the driver, but IMX636 applicability is unqualified; no control is exposed",
        evk3_dependency: "EVK3 driver profile contains a raw PR register, but user-facing applicability is unqualified",
        read_config: read_config_pr,
        write_config: write_config_pr,
        read_wire: read_wire_pr,
        write_wire: write_wire_pr,
    },
    BiasFieldDescriptor {
        field: BiasField::Fo,
        id: wire::AttributeId::BiasFo,
        path: "biases.fo",
        key: "fo",
        label: "fo",
        context_label: "Feedback",
        semantics: "Low-pass bandwidth bias. Direction depends on sensor model.",
        writability: BiasWritability::Writable,
        bounds_policy: BiasBoundsPolicy::ReportedSafeBounds,
        native_evk4_default: 0x53,
        evk3_default: None,
        native_dependency: "Raw 8-bit bandwidth bias register; no calibrated unit or bound is available",
        evk3_dependency: "EVK3 uses separate fo_p and fo_n registers; no canonical shared BiasFo mapping exists",
        read_config: read_config_fo,
        write_config: write_config_fo,
        read_wire: read_wire_fo,
        write_wire: write_wire_fo,
    },
    BiasFieldDescriptor {
        field: BiasField::Hpf,
        id: wire::AttributeId::BiasHpf,
        path: "biases.hpf",
        key: "hpf",
        label: "hpf",
        context_label: "High-pass filter",
        semantics: "High-pass response bias. Units and tuning direction are model-specific.",
        writability: BiasWritability::Writable,
        bounds_policy: BiasBoundsPolicy::ReportedSafeBounds,
        native_evk4_default: 0x00,
        evk3_default: Some(0x00),
        native_dependency: "Raw 8-bit high-pass bias register; no calibrated unit or bound is available",
        evk3_dependency: EVK3_COMPILED_DEPENDENCY,
        read_config: read_config_hpf,
        write_config: write_config_hpf,
        read_wire: read_wire_hpf,
        write_wire: write_wire_hpf,
    },
    BiasFieldDescriptor {
        field: BiasField::DiffOn,
        id: wire::AttributeId::BiasDiffOn,
        path: "biases.diff_on",
        key: "diff_on",
        label: "ON threshold bias (diff_on)",
        context_label: "ON threshold",
        semantics: "ON contrast-threshold bias. Raw code is not a contrast percentage.",
        writability: BiasWritability::Writable,
        bounds_policy: BiasBoundsPolicy::NativeThresholdRepresentation,
        native_evk4_default: 0x66,
        evk3_default: Some(0x73),
        native_dependency: NATIVE_THRESHOLD_DEPENDENCY,
        evk3_dependency: "Raw ON/OFF threshold registers; not calibrated contrast percentages",
        read_config: read_config_diff_on,
        write_config: write_config_diff_on,
        read_wire: read_wire_diff_on,
        write_wire: write_wire_diff_on,
    },
    BiasFieldDescriptor {
        field: BiasField::Diff,
        id: wire::AttributeId::BiasDiff,
        path: "biases.diff",
        key: "diff",
        label: "diff",
        context_label: "Difference amplifier",
        semantics: "Shared threshold reference. SDK guidance recommends leaving it unchanged.",
        writability: BiasWritability::SharedReference,
        bounds_policy: BiasBoundsPolicy::ReportedSafeBounds,
        native_evk4_default: 0x4d,
        evk3_default: Some(0x50),
        native_dependency: "Raw 8-bit register; SDK recommends not changing this value",
        evk3_dependency: "Raw register; SDK recommends not changing this value",
        read_config: read_config_diff,
        write_config: write_config_diff,
        read_wire: read_wire_diff,
        write_wire: write_wire_diff,
    },
    BiasFieldDescriptor {
        field: BiasField::DiffOff,
        id: wire::AttributeId::BiasDiffOff,
        path: "biases.diff_off",
        key: "diff_off",
        label: "OFF threshold bias (diff_off)",
        context_label: "OFF threshold",
        semantics: "OFF contrast-threshold bias. Raw code is not a contrast percentage.",
        writability: BiasWritability::Writable,
        bounds_policy: BiasBoundsPolicy::NativeThresholdRepresentation,
        native_evk4_default: 0x49,
        evk3_default: Some(0x34),
        native_dependency: NATIVE_THRESHOLD_DEPENDENCY,
        evk3_dependency: "Raw ON/OFF threshold registers; not calibrated contrast percentages",
        read_config: read_config_diff_off,
        write_config: write_config_diff_off,
        read_wire: read_wire_diff_off,
        write_wire: write_wire_diff_off,
    },
    BiasFieldDescriptor {
        field: BiasField::Inv,
        id: wire::AttributeId::BiasInv,
        path: "biases.inv",
        key: "inv",
        label: "inv",
        context_label: "Inverter",
        semantics: UNDOCUMENTED_SEMANTICS,
        writability: BiasWritability::Writable,
        bounds_policy: BiasBoundsPolicy::ReportedSafeBounds,
        native_evk4_default: 0x5b,
        evk3_default: None,
        native_dependency: NATIVE_UNDOCUMENTED_DEPENDENCY,
        evk3_dependency: "EVK3 profile exists but the native adapter has no model-specific configuration route",
        read_config: read_config_inv,
        write_config: write_config_inv,
        read_wire: read_wire_inv,
        write_wire: write_wire_inv,
    },
    BiasFieldDescriptor {
        field: BiasField::Refr,
        id: wire::AttributeId::BiasRefr,
        path: "biases.refr",
        key: "refr",
        label: "refr",
        context_label: "Refractory period",
        semantics: "Refractory/dead-time register. The raw code is not microseconds.",
        writability: BiasWritability::Writable,
        bounds_policy: BiasBoundsPolicy::ReportedSafeBounds,
        native_evk4_default: 0x14,
        evk3_default: Some(0x44),
        native_dependency: "Raw 8-bit refractory bias register; not a time value",
        evk3_dependency: EVK3_COMPILED_DEPENDENCY,
        read_config: read_config_refr,
        write_config: write_config_refr,
        read_wire: read_wire_refr,
        write_wire: write_wire_refr,
    },
    BiasFieldDescriptor {
        field: BiasField::Reqpuy,
        id: wire::AttributeId::BiasReqpuy,
        path: "biases.reqpuy",
        key: "reqpuy",
        label: "reqpuy",
        context_label: "Request pull-up Y",
        semantics: UNDOCUMENTED_SEMANTICS,
        writability: BiasWritability::Writable,
        bounds_policy: BiasBoundsPolicy::ReportedSafeBounds,
        native_evk4_default: 0x8c,
        evk3_default: Some(0x94),
        native_dependency: NATIVE_UNDOCUMENTED_DEPENDENCY,
        evk3_dependency: "EVK3 profile exists but the native adapter has no model-specific configuration route",
        read_config: read_config_reqpuy,
        write_config: write_config_reqpuy,
        read_wire: read_wire_reqpuy,
        write_wire: write_wire_reqpuy,
    },
    BiasFieldDescriptor {
        field: BiasField::Reqpux,
        id: wire::AttributeId::BiasReqpux,
        path: "biases.reqpux",
        key: "reqpux",
        label: "reqpux",
        context_label: "Request pull-up X",
        semantics: UNDOCUMENTED_SEMANTICS,
        writability: BiasWritability::Writable,
        bounds_policy: BiasBoundsPolicy::ReportedSafeBounds,
        native_evk4_default: 0x7c,
        evk3_default: None,
        native_dependency: NATIVE_UNDOCUMENTED_DEPENDENCY,
        evk3_dependency: EVK3_ABSENT_DEPENDENCY,
        read_config: read_config_reqpux,
        write_config: write_config_reqpux,
        read_wire: read_wire_reqpux,
        write_wire: write_wire_reqpux,
    },
    BiasFieldDescriptor {
        field: BiasField::Sendreqpdy,
        id: wire::AttributeId::BiasSendreqpdy,
        path: "biases.sendreqpdy",
        key: "sendreqpdy",
        label: "sendreqpdy",
        context_label: "Send request pull-down Y",
        semantics: UNDOCUMENTED_SEMANTICS,
        writability: BiasWritability::Writable,
        bounds_policy: BiasBoundsPolicy::ReportedSafeBounds,
        native_evk4_default: 0x94,
        evk3_default: None,
        native_dependency: NATIVE_UNDOCUMENTED_DEPENDENCY,
        evk3_dependency: EVK3_ABSENT_DEPENDENCY,
        read_config: read_config_sendreqpdy,
        write_config: write_config_sendreqpdy,
        read_wire: read_wire_sendreqpdy,
        write_wire: write_wire_sendreqpdy,
    },
    BiasFieldDescriptor {
        field: BiasField::Unknown1,
        id: wire::AttributeId::BiasUnknown1,
        path: "biases.unknown_1",
        key: "unknown_1",
        label: "unknown_1",
        context_label: "Undocumented register 1",
        semantics: UNDOCUMENTED_SEMANTICS,
        writability: BiasWritability::Writable,
        bounds_policy: BiasBoundsPolicy::ReportedSafeBounds,
        native_evk4_default: 0x74,
        evk3_default: None,
        native_dependency: NATIVE_UNDOCUMENTED_DEPENDENCY,
        evk3_dependency: EVK3_ABSENT_DEPENDENCY,
        read_config: read_config_unknown_1,
        write_config: write_config_unknown_1,
        read_wire: read_wire_unknown_1,
        write_wire: write_wire_unknown_1,
    },
    BiasFieldDescriptor {
        field: BiasField::Unknown2,
        id: wire::AttributeId::BiasUnknown2,
        path: "biases.unknown_2",
        key: "unknown_2",
        label: "unknown_2",
        context_label: "Undocumented register 2",
        semantics: UNDOCUMENTED_SEMANTICS,
        writability: BiasWritability::Writable,
        bounds_policy: BiasBoundsPolicy::ReportedSafeBounds,
        native_evk4_default: 0x51,
        evk3_default: None,
        native_dependency: NATIVE_UNDOCUMENTED_DEPENDENCY,
        evk3_dependency: EVK3_ABSENT_DEPENDENCY,
        read_config: read_config_unknown_2,
        write_config: write_config_unknown_2,
        read_wire: read_wire_unknown_2,
        write_wire: write_wire_unknown_2,
    },
];

pub fn encode_biases<'a>(
    builder: &mut flatbuffers::FlatBufferBuilder<'a>,
    biases: &Biases,
) -> flatbuffers::WIPOffset<wire::Biases<'a>> {
    let mut args = wire::BiasesArgs::default();
    for field in BiasField::ALL {
        field.set_wire_args(&mut args, field.value(biases));
    }
    wire::Biases::create(builder, &args)
}

pub fn decode_biases(table: wire::Biases<'_>) -> Biases {
    let mut biases = Biases::default();
    for field in BiasField::ALL {
        field.set(&mut biases, field.wire_value(&table));
    }
    biases
}

impl Biases {
    pub fn native_evk4_default() -> Self {
        let mut biases = Self::default();
        for field in BiasField::ALL {
            field.set(&mut biases, field.native_evk4_default());
        }
        biases
    }
}
