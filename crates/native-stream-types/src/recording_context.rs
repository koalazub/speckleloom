use std::{
    collections::BTreeMap,
    error::Error,
    fmt::{Display, Formatter},
};

pub const CONTEXT_SCHEMA_VERSION: u16 = 1;
pub const MAX_CONTEXT_TEXT_BYTES: usize = 512;
pub const CONTEXT_METADATA_NAME: &str = "recording_context";
pub const CONTEXT_METADATA_PREFIX: &str = "recording_context.";
pub const CONTEXT_QUALIFICATION: &str = "operator_declaration_not_validation";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordingContextError {
    InvalidEnumValue {
        enum_name: &'static str,
        value: String,
    },
    InvalidEnumDiscriminant {
        enum_name: &'static str,
        value: u8,
    },
    InvalidTextField {
        field: TextField,
    },
    InvalidSha256,
    InvalidQuantityMagnitude {
        field: QuantityField,
    },
    IncompatibleUnit {
        field: QuantityField,
        unit: &'static str,
    },
    NegativeContactTiming,
    MissingCalibrationReference,
    InvalidFieldCount {
        expected: usize,
    },
    MissingField {
        field: String,
    },
    UnsupportedSchema,
    InvalidTextFieldState {
        field: TextField,
    },
    InvalidQuantityState {
        field: QuantityField,
    },
    InvalidNumber {
        field: QuantityField,
    },
    MetadataExceedsBounds,
    DuplicateField {
        field: String,
    },
}

impl RecordingContextError {
    pub fn context_field(&self) -> Option<ContextField> {
        match self {
            Self::InvalidTextField { field } | Self::InvalidTextFieldState { field } => {
                Some(ContextField::Text(*field))
            }
            Self::InvalidQuantityMagnitude { field }
            | Self::InvalidQuantityState { field }
            | Self::InvalidNumber { field }
            | Self::IncompatibleUnit { field, .. } => Some(ContextField::Quantity(*field)),
            Self::InvalidSha256 => Some(ContextField::Text(TextField::ProfileSha256)),
            Self::NegativeContactTiming => {
                Some(ContextField::Quantity(QuantityField::ContactTiming))
            }
            Self::MissingCalibrationReference => {
                Some(ContextField::Text(TextField::CalibrationReference))
            }
            _ => None,
        }
    }
}

impl Display for RecordingContextError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidEnumValue { enum_name, value } => {
                write!(formatter, "invalid {enum_name} value {value:?}")
            }
            Self::InvalidEnumDiscriminant { enum_name, value } => {
                write!(formatter, "invalid {enum_name} enum {value}")
            }
            Self::InvalidTextField { field } => write!(
                formatter,
                "recording context {} requires nonempty text without control characters, at most {MAX_CONTEXT_TEXT_BYTES} UTF-8 bytes",
                field.key()
            ),
            Self::InvalidSha256 => formatter.write_str(
                "recording context profile_sha256 requires 64 lowercase hexadecimal characters",
            ),
            Self::InvalidQuantityMagnitude { field } => write!(
                formatter,
                "recording context {} must be finite with magnitude at most 1e12",
                field.key()
            ),
            Self::IncompatibleUnit { field, unit } => write!(
                formatter,
                "recording context {} has incompatible unit {unit}",
                field.key()
            ),
            Self::NegativeContactTiming => {
                formatter.write_str("recording context contact_timing cannot be negative")
            }
            Self::MissingCalibrationReference => formatter.write_str(
                "recording context calibration_reference is required for operator_declared_calibrated",
            ),
            Self::InvalidFieldCount { expected } => write!(
                formatter,
                "recording context requires exactly {expected} fields"
            ),
            Self::MissingField { field } => {
                write!(formatter, "recording context is missing {field}")
            }
            Self::UnsupportedSchema => {
                formatter.write_str("unsupported recording context schema or qualification")
            }
            Self::InvalidTextFieldState { field } => {
                write!(formatter, "recording context {} has invalid state/value", field.key())
            }
            Self::InvalidQuantityState { field } => write!(
                formatter,
                "recording context {} has invalid state/value/unit",
                field.key()
            ),
            Self::InvalidNumber { field } => {
                write!(formatter, "recording context {} is not a number", field.key())
            }
            Self::MetadataExceedsBounds => {
                formatter.write_str("recording context metadata exceeds bounded schema")
            }
            Self::DuplicateField { field } => {
                write!(formatter, "duplicate recording context field {field}")
            }
        }
    }
}

impl Error for RecordingContextError {}

impl From<RecordingContextError> for String {
    fn from(error: RecordingContextError) -> Self {
        error.to_string()
    }
}

macro_rules! context_enum {
    ($name:ident { $first:ident = $first_id:literal => $first_text:literal, $($variant:ident = $id:literal => $text:literal),* $(,)? }) => {
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
        #[repr(u8)]
        pub enum $name {
            #[default]
            $first = $first_id,
            $($variant = $id),*
        }

        impl $name {
            pub fn as_str(self) -> &'static str {
                match self {
                    Self::$first => $first_text,
                    $(Self::$variant => $text),*
                }
            }

            pub fn parse(value: &str) -> Result<Self, RecordingContextError> {
                match value {
                    $first_text => Ok(Self::$first),
                    $($text => Ok(Self::$variant),)*
                    _ => Err(RecordingContextError::InvalidEnumValue {
                        enum_name: stringify!($name),
                        value: value.to_owned(),
                    }),
                }
            }
        }

        impl TryFrom<u8> for $name {
            type Error = RecordingContextError;

            fn try_from(value: u8) -> Result<Self, RecordingContextError> {
                match value {
                    $first_id => Ok(Self::$first),
                    $($id => Ok(Self::$variant),)*
                    _ => Err(RecordingContextError::InvalidEnumDiscriminant {
                        enum_name: stringify!($name),
                        value,
                    }),
                }
            }
        }
    };
}

context_enum!(RecordingIntent {
    Bench = 0 => "bench",
    ResearchDeclared = 1 => "research_declared",
});

context_enum!(LoadingMode {
    Unknown = 0 => "unknown",
    NotApplicable = 1 => "not_applicable",
    NoContact = 2 => "no_contact",
    Pressure = 3 => "pressure",
    Shear = 4 => "shear",
    Combined = 5 => "combined",
});

context_enum!(CalibrationStatus {
    Unknown = 0 => "unknown",
    NotApplicable = 1 => "not_applicable",
    Uncalibrated = 2 => "uncalibrated",
    OperatorDeclaredCalibrated = 3 => "operator_declared_calibrated",
});

context_enum!(ContextUnit {
    Unspecified = 0 => "unspecified",
    MicrometersPerSecond = 1 => "um/s",
    MillimetersPerSecond = 2 => "mm/s",
    NewtonsPerSecond = 3 => "N/s",
    Newtons = 4 => "N",
    Millinewtons = 5 => "mN",
    RawCounts = 6 => "raw_counts",
    Seconds = 7 => "s",
    Milliseconds = 8 => "ms",
    Microseconds = 9 => "us",
});

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextValueState {
    Unknown,
    NotApplicable,
    Known,
}

impl ContextValueState {
    pub const ALL: [Self; 3] = [Self::Unknown, Self::NotApplicable, Self::Known];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::NotApplicable => "not_applicable",
            Self::Known => "known",
        }
    }

    pub fn parse(value: &str) -> Result<Self, RecordingContextError> {
        match value {
            "unknown" => Ok(Self::Unknown),
            "not_applicable" => Ok(Self::NotApplicable),
            "known" => Ok(Self::Known),
            _ => Err(RecordingContextError::InvalidEnumValue {
                enum_name: "ContextValueState",
                value: value.to_owned(),
            }),
        }
    }

    pub const fn is_absent(self) -> bool {
        !matches!(self, Self::Known)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum ContextValue<T> {
    #[default]
    Unknown,
    NotApplicable,
    Known(T),
}

impl<T> ContextValue<T> {
    pub fn state(&self) -> ContextValueState {
        match self {
            Self::Unknown => ContextValueState::Unknown,
            Self::NotApplicable => ContextValueState::NotApplicable,
            Self::Known(_) => ContextValueState::Known,
        }
    }

    pub fn state_name(&self) -> &'static str {
        self.state().as_str()
    }

    pub fn is_unknown(&self) -> bool {
        matches!(self, Self::Unknown)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContextQuantity {
    pub value: f64,
    pub unit: ContextUnit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextField {
    SkinSample,
    CalibrationReference,
    ReferenceChannel,
    RigIdentity,
    ProfileIdentity,
    ProfileSha256,
}

impl TextField {
    pub const ALL: [Self; 6] = [
        Self::SkinSample,
        Self::CalibrationReference,
        Self::ReferenceChannel,
        Self::RigIdentity,
        Self::ProfileIdentity,
        Self::ProfileSha256,
    ];
    pub const COUNT: usize = Self::ALL.len();

    pub const fn key(self) -> &'static str {
        match self {
            Self::SkinSample => "skin_sample",
            Self::CalibrationReference => "calibration_reference",
            Self::ReferenceChannel => "reference_channel",
            Self::RigIdentity => "rig_identity",
            Self::ProfileIdentity => "profile_identity",
            Self::ProfileSha256 => "profile_sha256",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|field| field.key() == key)
    }

    pub const fn index(self) -> usize {
        match self {
            Self::SkinSample => 0,
            Self::CalibrationReference => 1,
            Self::ReferenceChannel => 2,
            Self::RigIdentity => 3,
            Self::ProfileIdentity => 4,
            Self::ProfileSha256 => 5,
        }
    }

    pub const fn is_sha256(self) -> bool {
        matches!(self, Self::ProfileSha256)
    }

    pub fn value(self, context: &RecordingContext) -> &ContextValue<String> {
        match self {
            Self::SkinSample => &context.skin_sample,
            Self::CalibrationReference => &context.calibration_reference,
            Self::ReferenceChannel => &context.reference_channel,
            Self::RigIdentity => &context.rig_identity,
            Self::ProfileIdentity => &context.profile_identity,
            Self::ProfileSha256 => &context.profile_sha256,
        }
    }

    pub fn assign(self, context: &mut RecordingContext, value: ContextValue<String>) {
        match self {
            Self::SkinSample => context.skin_sample = value,
            Self::CalibrationReference => context.calibration_reference = value,
            Self::ReferenceChannel => context.reference_channel = value,
            Self::RigIdentity => context.rig_identity = value,
            Self::ProfileIdentity => context.profile_identity = value,
            Self::ProfileSha256 => context.profile_sha256 = value,
        }
    }

    pub fn validate(self, value: &ContextValue<String>) -> Result<(), RecordingContextError> {
        let ContextValue::Known(text) = value else {
            return Ok(());
        };
        if text.trim().is_empty()
            || text.len() > MAX_CONTEXT_TEXT_BYTES
            || text.chars().any(char::is_control)
        {
            return Err(RecordingContextError::InvalidTextField { field: self });
        }
        if self.is_sha256()
            && (text.len() != 64
                || !text
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()))
        {
            return Err(RecordingContextError::InvalidSha256);
        }
        Ok(())
    }

    pub fn metadata_key(self, part: ContextMetadataPart) -> String {
        format!("{}.{}", self.key(), part.suffix())
    }
}

const DRIFT_RATE_UNITS: [ContextUnit; 3] = [
    ContextUnit::MicrometersPerSecond,
    ContextUnit::MillimetersPerSecond,
    ContextUnit::NewtonsPerSecond,
];
const CONTACT_FORCE_UNITS: [ContextUnit; 3] = [
    ContextUnit::Newtons,
    ContextUnit::Millinewtons,
    ContextUnit::RawCounts,
];
const CONTACT_TIMING_UNITS: [ContextUnit; 3] = [
    ContextUnit::Seconds,
    ContextUnit::Milliseconds,
    ContextUnit::Microseconds,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuantityField {
    DriftRate,
    ContactForce,
    ContactTiming,
}

impl QuantityField {
    pub const ALL: [Self; 3] = [Self::DriftRate, Self::ContactForce, Self::ContactTiming];
    pub const COUNT: usize = Self::ALL.len();

    pub const fn key(self) -> &'static str {
        match self {
            Self::DriftRate => "drift_rate",
            Self::ContactForce => "contact_force",
            Self::ContactTiming => "contact_timing",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|field| field.key() == key)
    }

    pub const fn index(self) -> usize {
        match self {
            Self::DriftRate => 0,
            Self::ContactForce => 1,
            Self::ContactTiming => 2,
        }
    }

    pub const fn units(self) -> &'static [ContextUnit] {
        match self {
            Self::DriftRate => &DRIFT_RATE_UNITS,
            Self::ContactForce => &CONTACT_FORCE_UNITS,
            Self::ContactTiming => &CONTACT_TIMING_UNITS,
        }
    }

    pub const fn accepts_unit(self, unit: ContextUnit) -> bool {
        match (self, unit) {
            (
                Self::DriftRate,
                ContextUnit::MicrometersPerSecond
                | ContextUnit::MillimetersPerSecond
                | ContextUnit::NewtonsPerSecond,
            )
            | (
                Self::ContactForce,
                ContextUnit::Newtons | ContextUnit::Millinewtons | ContextUnit::RawCounts,
            )
            | (
                Self::ContactTiming,
                ContextUnit::Seconds | ContextUnit::Milliseconds | ContextUnit::Microseconds,
            ) => true,
            _ => false,
        }
    }

    pub const fn requires_non_negative(self) -> bool {
        matches!(self, Self::ContactTiming)
    }

    pub fn value(self, context: &RecordingContext) -> &ContextValue<ContextQuantity> {
        match self {
            Self::DriftRate => &context.drift_rate,
            Self::ContactForce => &context.contact_force,
            Self::ContactTiming => &context.contact_timing,
        }
    }

    pub fn assign(self, context: &mut RecordingContext, value: ContextValue<ContextQuantity>) {
        match self {
            Self::DriftRate => context.drift_rate = value,
            Self::ContactForce => context.contact_force = value,
            Self::ContactTiming => context.contact_timing = value,
        }
    }

    pub fn validate(
        self,
        value: &ContextValue<ContextQuantity>,
    ) -> Result<(), RecordingContextError> {
        let ContextValue::Known(quantity) = value else {
            return Ok(());
        };
        if !quantity.value.is_finite() || quantity.value.abs() > 1e12 {
            return Err(RecordingContextError::InvalidQuantityMagnitude { field: self });
        }
        if !self.accepts_unit(quantity.unit) {
            return Err(RecordingContextError::IncompatibleUnit {
                field: self,
                unit: quantity.unit.as_str(),
            });
        }
        if self.requires_non_negative() && quantity.value < 0.0 {
            return Err(RecordingContextError::NegativeContactTiming);
        }
        Ok(())
    }

    pub fn metadata_key(self, part: ContextMetadataPart) -> String {
        format!("{}.{}", self.key(), part.suffix())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextField {
    Text(TextField),
    Quantity(QuantityField),
}

impl ContextField {
    pub const COUNT: usize = 9;
    pub const ALL: [Self; Self::COUNT] = [
        Self::Text(TextField::SkinSample),
        Self::Quantity(QuantityField::DriftRate),
        Self::Quantity(QuantityField::ContactForce),
        Self::Quantity(QuantityField::ContactTiming),
        Self::Text(TextField::CalibrationReference),
        Self::Text(TextField::ReferenceChannel),
        Self::Text(TextField::RigIdentity),
        Self::Text(TextField::ProfileIdentity),
        Self::Text(TextField::ProfileSha256),
    ];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Text(field) => field.key(),
            Self::Quantity(field) => field.key(),
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        TextField::from_key(key)
            .map(Self::Text)
            .or_else(|| QuantityField::from_key(key).map(Self::Quantity))
    }

    pub const fn index(self) -> usize {
        match self {
            Self::Text(TextField::SkinSample) => 0,
            Self::Quantity(QuantityField::DriftRate) => 1,
            Self::Quantity(QuantityField::ContactForce) => 2,
            Self::Quantity(QuantityField::ContactTiming) => 3,
            Self::Text(TextField::CalibrationReference) => 4,
            Self::Text(TextField::ReferenceChannel) => 5,
            Self::Text(TextField::RigIdentity) => 6,
            Self::Text(TextField::ProfileIdentity) => 7,
            Self::Text(TextField::ProfileSha256) => 8,
        }
    }

    pub const fn descriptor(self) -> ContextFieldDescriptor {
        match self {
            Self::Text(field) => ContextFieldDescriptor::Text {
                field,
                key: field.key(),
                is_sha256: field.is_sha256(),
            },
            Self::Quantity(field) => ContextFieldDescriptor::Quantity {
                field,
                key: field.key(),
                units: field.units(),
                non_negative: field.requires_non_negative(),
            },
        }
    }

    pub const fn units(self) -> &'static [ContextUnit] {
        match self {
            Self::Text(_) => &[],
            Self::Quantity(field) => field.units(),
        }
    }

    pub const fn is_quantity(self) -> bool {
        matches!(self, Self::Quantity(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextFieldDescriptor {
    Text {
        field: TextField,
        key: &'static str,
        is_sha256: bool,
    },
    Quantity {
        field: QuantityField,
        key: &'static str,
        units: &'static [ContextUnit],
        non_negative: bool,
    },
}

impl ContextFieldDescriptor {
    pub const fn key(self) -> &'static str {
        match self {
            Self::Text { key, .. } | Self::Quantity { key, .. } => key,
        }
    }

    pub const fn metadata_key_count(self) -> usize {
        match self {
            Self::Text { .. } => TEXT_METADATA_PARTS.len(),
            Self::Quantity { .. } => QUANTITY_METADATA_PARTS.len(),
        }
    }

    pub fn metadata_key(self, part: ContextMetadataPart) -> String {
        format!("{}.{}", self.key(), part.suffix())
    }
}

pub const CONTEXT_FIELD_SCHEMA: [ContextFieldDescriptor; ContextField::COUNT] = [
    ContextField::Text(TextField::SkinSample).descriptor(),
    ContextField::Quantity(QuantityField::DriftRate).descriptor(),
    ContextField::Quantity(QuantityField::ContactForce).descriptor(),
    ContextField::Quantity(QuantityField::ContactTiming).descriptor(),
    ContextField::Text(TextField::CalibrationReference).descriptor(),
    ContextField::Text(TextField::ReferenceChannel).descriptor(),
    ContextField::Text(TextField::RigIdentity).descriptor(),
    ContextField::Text(TextField::ProfileIdentity).descriptor(),
    ContextField::Text(TextField::ProfileSha256).descriptor(),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextMetadataPart {
    State,
    Value,
    Unit,
}

impl ContextMetadataPart {
    pub const fn suffix(self) -> &'static str {
        match self {
            Self::State => "state",
            Self::Value => "value",
            Self::Unit => "unit",
        }
    }
}

const TEXT_METADATA_PARTS: [ContextMetadataPart; 2] =
    [ContextMetadataPart::State, ContextMetadataPart::Value];
const QUANTITY_METADATA_PARTS: [ContextMetadataPart; 3] = [
    ContextMetadataPart::State,
    ContextMetadataPart::Value,
    ContextMetadataPart::Unit,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BaseMetadataField {
    SchemaVersion,
    Qualification,
    Intent,
    LoadingMode,
    CalibrationStatus,
}

impl BaseMetadataField {
    const ALL: [Self; 5] = [
        Self::SchemaVersion,
        Self::Qualification,
        Self::Intent,
        Self::LoadingMode,
        Self::CalibrationStatus,
    ];

    const fn key(self) -> &'static str {
        match self {
            Self::SchemaVersion => "schema_version",
            Self::Qualification => "qualification",
            Self::Intent => "intent",
            Self::LoadingMode => "loading_mode",
            Self::CalibrationStatus => "calibration_status",
        }
    }
}

const fn max_context_fields() -> usize {
    BaseMetadataField::ALL.len()
        + ContextField::Text(TextField::SkinSample)
            .descriptor()
            .metadata_key_count()
        + ContextField::Quantity(QuantityField::DriftRate)
            .descriptor()
            .metadata_key_count()
        + ContextField::Quantity(QuantityField::ContactForce)
            .descriptor()
            .metadata_key_count()
        + ContextField::Quantity(QuantityField::ContactTiming)
            .descriptor()
            .metadata_key_count()
        + ContextField::Text(TextField::CalibrationReference)
            .descriptor()
            .metadata_key_count()
        + ContextField::Text(TextField::ReferenceChannel)
            .descriptor()
            .metadata_key_count()
        + ContextField::Text(TextField::RigIdentity)
            .descriptor()
            .metadata_key_count()
        + ContextField::Text(TextField::ProfileIdentity)
            .descriptor()
            .metadata_key_count()
        + ContextField::Text(TextField::ProfileSha256)
            .descriptor()
            .metadata_key_count()
}

pub const MAX_CONTEXT_FIELDS: usize = max_context_fields();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MissingResearchField {
    LoadingMode,
    Context(ContextField),
    CalibrationStatus,
}

impl MissingResearchField {
    pub const fn key(self) -> &'static str {
        match self {
            Self::LoadingMode => BaseMetadataField::LoadingMode.key(),
            Self::Context(field) => field.key(),
            Self::CalibrationStatus => BaseMetadataField::CalibrationStatus.key(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecordingContext {
    pub intent: RecordingIntent,
    pub loading_mode: LoadingMode,
    pub skin_sample: ContextValue<String>,
    pub drift_rate: ContextValue<ContextQuantity>,
    pub contact_force: ContextValue<ContextQuantity>,
    pub contact_timing: ContextValue<ContextQuantity>,
    pub calibration_status: CalibrationStatus,
    pub calibration_reference: ContextValue<String>,
    pub reference_channel: ContextValue<String>,
    pub rig_identity: ContextValue<String>,
    pub profile_identity: ContextValue<String>,
    pub profile_sha256: ContextValue<String>,
}

impl RecordingContext {
    pub fn validate(&self) -> Result<(), RecordingContextError> {
        self.validate_checked()
    }

    pub fn validate_checked(&self) -> Result<(), RecordingContextError> {
        for field in TextField::ALL {
            field.validate(field.value(self))?;
        }
        for field in QuantityField::ALL {
            field.validate(field.value(self))?;
        }
        if self.calibration_status == CalibrationStatus::OperatorDeclaredCalibrated
            && !matches!(self.calibration_reference, ContextValue::Known(_))
        {
            return Err(RecordingContextError::MissingCalibrationReference);
        }
        Ok(())
    }

    pub fn missing_research_context_fields(&self) -> Vec<MissingResearchField> {
        let mut missing = Vec::new();
        if self.loading_mode == LoadingMode::Unknown {
            missing.push(MissingResearchField::LoadingMode);
        }
        for field in TextField::ALL {
            if field.value(self).is_unknown() {
                missing.push(MissingResearchField::Context(ContextField::Text(field)));
            }
        }
        for field in QuantityField::ALL {
            if field.value(self).is_unknown() {
                missing.push(MissingResearchField::Context(ContextField::Quantity(field)));
            }
        }
        if self.calibration_status == CalibrationStatus::Unknown {
            missing.push(MissingResearchField::CalibrationStatus);
        }
        missing
    }

    pub fn missing_research_fields(&self) -> Vec<&'static str> {
        self.missing_research_context_fields()
            .into_iter()
            .map(MissingResearchField::key)
            .collect()
    }

    pub fn metadata(&self) -> Result<BTreeMap<String, String>, RecordingContextError> {
        self.validate_checked()?;
        let mut metadata = BTreeMap::from([
            (
                BaseMetadataField::SchemaVersion.key().into(),
                CONTEXT_SCHEMA_VERSION.to_string(),
            ),
            (
                BaseMetadataField::Qualification.key().into(),
                CONTEXT_QUALIFICATION.into(),
            ),
            (
                BaseMetadataField::Intent.key().into(),
                self.intent.as_str().into(),
            ),
            (
                BaseMetadataField::LoadingMode.key().into(),
                self.loading_mode.as_str().into(),
            ),
            (
                BaseMetadataField::CalibrationStatus.key().into(),
                self.calibration_status.as_str().into(),
            ),
        ]);
        for field in TextField::ALL {
            let value = field.value(self);
            metadata.insert(
                field.metadata_key(ContextMetadataPart::State),
                value.state_name().into(),
            );
            metadata.insert(
                field.metadata_key(ContextMetadataPart::Value),
                match value {
                    ContextValue::Known(value) => value.clone(),
                    _ => String::new(),
                },
            );
        }
        for field in QuantityField::ALL {
            let value = field.value(self);
            metadata.insert(
                field.metadata_key(ContextMetadataPart::State),
                value.state_name().into(),
            );
            let (number, unit) = match value {
                ContextValue::Known(value) => (value.value.to_string(), value.unit.as_str()),
                _ => (String::new(), ContextUnit::Unspecified.as_str()),
            };
            metadata.insert(field.metadata_key(ContextMetadataPart::Value), number);
            metadata.insert(field.metadata_key(ContextMetadataPart::Unit), unit.into());
        }
        Ok(metadata)
    }

    pub fn from_metadata(
        metadata: &BTreeMap<String, String>,
    ) -> Result<Self, RecordingContextError> {
        Self::from_metadata_checked(metadata)
    }

    pub fn from_metadata_checked(
        metadata: &BTreeMap<String, String>,
    ) -> Result<Self, RecordingContextError> {
        if metadata.len() != MAX_CONTEXT_FIELDS
            || metadata
                .iter()
                .any(|(key, value)| key.len() > 64 || value.len() > MAX_CONTEXT_TEXT_BYTES)
        {
            return Err(RecordingContextError::InvalidFieldCount {
                expected: MAX_CONTEXT_FIELDS,
            });
        }
        let get = |key: &str| {
            metadata.get(key).map(String::as_str).ok_or_else(|| {
                RecordingContextError::MissingField {
                    field: key.to_owned(),
                }
            })
        };
        let expected_schema_version = CONTEXT_SCHEMA_VERSION.to_string();
        if get(BaseMetadataField::SchemaVersion.key())? != expected_schema_version.as_str()
            || get(BaseMetadataField::Qualification.key())? != CONTEXT_QUALIFICATION
        {
            return Err(RecordingContextError::UnsupportedSchema);
        }
        let mut context = Self {
            intent: RecordingIntent::parse(get(BaseMetadataField::Intent.key())?)?,
            loading_mode: LoadingMode::parse(get(BaseMetadataField::LoadingMode.key())?)?,
            calibration_status: CalibrationStatus::parse(get(
                BaseMetadataField::CalibrationStatus.key(),
            )?)?,
            ..Self::default()
        };
        for field in TextField::ALL {
            let state = get(&field.metadata_key(ContextMetadataPart::State))?;
            let value = get(&field.metadata_key(ContextMetadataPart::Value))?;
            let value = match ContextValueState::parse(state) {
                Ok(ContextValueState::Unknown) if value.is_empty() => ContextValue::Unknown,
                Ok(ContextValueState::NotApplicable) if value.is_empty() => {
                    ContextValue::NotApplicable
                }
                Ok(ContextValueState::Known) => ContextValue::Known(value.into()),
                _ => return Err(RecordingContextError::InvalidTextFieldState { field }),
            };
            field.assign(&mut context, value);
        }
        for field in QuantityField::ALL {
            let state = get(&field.metadata_key(ContextMetadataPart::State))?;
            let value = get(&field.metadata_key(ContextMetadataPart::Value))?;
            let unit = ContextUnit::parse(get(&field.metadata_key(ContextMetadataPart::Unit))?)?;
            let value = match ContextValueState::parse(state) {
                Ok(ContextValueState::Unknown)
                    if value.is_empty() && unit == ContextUnit::Unspecified =>
                {
                    ContextValue::Unknown
                }
                Ok(ContextValueState::NotApplicable)
                    if value.is_empty() && unit == ContextUnit::Unspecified =>
                {
                    ContextValue::NotApplicable
                }
                Ok(ContextValueState::Known) => {
                    let quantity = match value.parse::<f64>() {
                        Ok(quantity) => quantity,
                        Err(_) => return Err(RecordingContextError::InvalidNumber { field }),
                    };
                    ContextValue::Known(ContextQuantity {
                        value: quantity,
                        unit,
                    })
                }
                _ => return Err(RecordingContextError::InvalidQuantityState { field }),
            };
            field.assign(&mut context, value);
        }
        context.validate_checked()?;
        Ok(context)
    }
}

impl crate::NativeRecordingConfiguration {
    pub fn set_recording_context(
        &mut self,
        context: &RecordingContext,
    ) -> Result<(), RecordingContextError> {
        let metadata = context.metadata()?;
        self.metadata
            .retain(|(key, _)| !key.starts_with(CONTEXT_METADATA_PREFIX));
        self.metadata.extend(
            metadata
                .into_iter()
                .map(|(key, value)| (format!("{CONTEXT_METADATA_PREFIX}{key}"), value)),
        );
        Ok(())
    }

    pub fn recording_context(&self) -> Result<RecordingContext, RecordingContextError> {
        let mut metadata = BTreeMap::new();
        for (key, value) in &self.metadata {
            if let Some(key) = key.strip_prefix(CONTEXT_METADATA_PREFIX) {
                if key.len() > 64
                    || value.len() > MAX_CONTEXT_TEXT_BYTES
                    || metadata.len() >= MAX_CONTEXT_FIELDS
                {
                    return Err(RecordingContextError::MetadataExceedsBounds);
                }
                if metadata.insert(key.to_owned(), value.clone()).is_some() {
                    return Err(RecordingContextError::DuplicateField {
                        field: key.to_owned(),
                    });
                }
            }
        }
        if metadata.is_empty() {
            Ok(RecordingContext::default())
        } else {
            RecordingContext::from_metadata_checked(&metadata)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_error(message: &'static str) -> Box<dyn std::error::Error> {
        Box::new(std::io::Error::other(message))
    }

    #[test]
    fn context_metadata_preserves_unknown_and_not_applicable()
    -> Result<(), Box<dyn std::error::Error>> {
        let context = RecordingContext {
            intent: RecordingIntent::ResearchDeclared,
            loading_mode: LoadingMode::NoContact,
            contact_force: ContextValue::NotApplicable,
            skin_sample: ContextValue::Known("silicone candidate".into()),
            drift_rate: ContextValue::Known(ContextQuantity {
                value: -0.25,
                unit: ContextUnit::MillimetersPerSecond,
            }),
            ..Default::default()
        };
        let metadata = context.metadata()?;
        assert_eq!(metadata.len(), MAX_CONTEXT_FIELDS);
        assert_eq!(RecordingContext::from_metadata(&metadata)?, context);
        assert!(!context.missing_research_fields().contains(&"contact_force"));
        assert!(
            context
                .missing_research_fields()
                .contains(&"contact_timing")
        );
        let mut invalid = metadata;
        assert!(
            invalid
                .insert("contact_force.value".into(), "0".into())
                .is_some()
        );
        assert_eq!(
            RecordingContext::from_metadata(&invalid),
            Err(RecordingContextError::InvalidQuantityState {
                field: QuantityField::ContactForce,
            })
        );
        Ok(())
    }

    #[test]
    fn context_rejects_units_nonfinite_text_hash_and_false_calibration()
    -> Result<(), Box<dyn std::error::Error>> {
        for value in [f64::NAN, f64::INFINITY, 1e13] {
            let context = RecordingContext {
                contact_force: ContextValue::Known(ContextQuantity {
                    value,
                    unit: ContextUnit::Newtons,
                }),
                ..Default::default()
            };
            let expected = RecordingContextError::InvalidQuantityMagnitude {
                field: QuantityField::ContactForce,
            };
            assert_eq!(context.validate(), Err(expected.clone()));
            assert_eq!(context.validate_checked(), Err(expected));
        }
        for (context, expected) in [
            (
                RecordingContext {
                    contact_force: ContextValue::Known(ContextQuantity {
                        value: 1.0,
                        unit: ContextUnit::Seconds,
                    }),
                    ..Default::default()
                },
                RecordingContextError::IncompatibleUnit {
                    field: QuantityField::ContactForce,
                    unit: "s",
                },
            ),
            (
                RecordingContext {
                    skin_sample: ContextValue::Known("é".repeat(257)),
                    ..Default::default()
                },
                RecordingContextError::InvalidTextField {
                    field: TextField::SkinSample,
                },
            ),
            (
                RecordingContext {
                    skin_sample: ContextValue::Known("a\0b".into()),
                    ..Default::default()
                },
                RecordingContextError::InvalidTextField {
                    field: TextField::SkinSample,
                },
            ),
            (
                RecordingContext {
                    profile_sha256: ContextValue::Known("not a hash".into()),
                    ..Default::default()
                },
                RecordingContextError::InvalidSha256,
            ),
            (
                RecordingContext {
                    calibration_status: CalibrationStatus::OperatorDeclaredCalibrated,
                    ..Default::default()
                },
                RecordingContextError::MissingCalibrationReference,
            ),
        ] {
            assert_eq!(context.validate(), Err(expected));
        }
        Ok(())
    }

    #[test]
    fn context_metadata_pins_exact_on_disk_contract() -> Result<(), Box<dyn std::error::Error>> {
        let profile_sha256 = "a".repeat(64);
        let context = RecordingContext {
            intent: RecordingIntent::ResearchDeclared,
            loading_mode: LoadingMode::Combined,
            skin_sample: ContextValue::Known("sample".into()),
            drift_rate: ContextValue::Known(ContextQuantity {
                value: 1.5,
                unit: ContextUnit::MillimetersPerSecond,
            }),
            contact_force: ContextValue::Known(ContextQuantity {
                value: 2.5,
                unit: ContextUnit::RawCounts,
            }),
            contact_timing: ContextValue::NotApplicable,
            calibration_status: CalibrationStatus::OperatorDeclaredCalibrated,
            calibration_reference: ContextValue::Known("reference".into()),
            reference_channel: ContextValue::Known("external-trigger:1".into()),
            rig_identity: ContextValue::Known("rig".into()),
            profile_identity: ContextValue::Known("profile".into()),
            profile_sha256: ContextValue::Known(profile_sha256.clone()),
        };
        let expected = BTreeMap::from([
            ("schema_version".to_owned(), "1".to_owned()),
            ("qualification".to_owned(), CONTEXT_QUALIFICATION.to_owned()),
            ("intent".to_owned(), "research_declared".to_owned()),
            ("loading_mode".to_owned(), "combined".to_owned()),
            (
                "calibration_status".to_owned(),
                "operator_declared_calibrated".to_owned(),
            ),
            ("skin_sample.state".to_owned(), "known".to_owned()),
            ("skin_sample.value".to_owned(), "sample".to_owned()),
            ("drift_rate.state".to_owned(), "known".to_owned()),
            ("drift_rate.value".to_owned(), "1.5".to_owned()),
            ("drift_rate.unit".to_owned(), "mm/s".to_owned()),
            ("contact_force.state".to_owned(), "known".to_owned()),
            ("contact_force.value".to_owned(), "2.5".to_owned()),
            ("contact_force.unit".to_owned(), "raw_counts".to_owned()),
            (
                "contact_timing.state".to_owned(),
                "not_applicable".to_owned(),
            ),
            ("contact_timing.value".to_owned(), String::new()),
            ("contact_timing.unit".to_owned(), "unspecified".to_owned()),
            ("calibration_reference.state".to_owned(), "known".to_owned()),
            (
                "calibration_reference.value".to_owned(),
                "reference".to_owned(),
            ),
            ("reference_channel.state".to_owned(), "known".to_owned()),
            (
                "reference_channel.value".to_owned(),
                "external-trigger:1".to_owned(),
            ),
            ("rig_identity.state".to_owned(), "known".to_owned()),
            ("rig_identity.value".to_owned(), "rig".to_owned()),
            ("profile_identity.state".to_owned(), "known".to_owned()),
            ("profile_identity.value".to_owned(), "profile".to_owned()),
            ("profile_sha256.state".to_owned(), "known".to_owned()),
            ("profile_sha256.value".to_owned(), profile_sha256.clone()),
        ]);
        assert_eq!(expected.len(), MAX_CONTEXT_FIELDS);
        assert_eq!(context.metadata()?, expected);
        let metadata = context.metadata()?;
        let ordered = metadata
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            ordered,
            [
                ("calibration_reference.state", "known"),
                ("calibration_reference.value", "reference"),
                ("calibration_status", "operator_declared_calibrated"),
                ("contact_force.state", "known"),
                ("contact_force.unit", "raw_counts"),
                ("contact_force.value", "2.5"),
                ("contact_timing.state", "not_applicable"),
                ("contact_timing.unit", "unspecified"),
                ("contact_timing.value", ""),
                ("drift_rate.state", "known"),
                ("drift_rate.unit", "mm/s"),
                ("drift_rate.value", "1.5"),
                ("intent", "research_declared"),
                ("loading_mode", "combined"),
                ("profile_identity.state", "known"),
                ("profile_identity.value", "profile"),
                ("profile_sha256.state", "known"),
                ("profile_sha256.value", profile_sha256.as_str()),
                ("qualification", CONTEXT_QUALIFICATION),
                ("reference_channel.state", "known"),
                ("reference_channel.value", "external-trigger:1"),
                ("rig_identity.state", "known"),
                ("rig_identity.value", "rig"),
                ("schema_version", "1"),
                ("skin_sample.state", "known"),
                ("skin_sample.value", "sample"),
            ]
        );
        assert_eq!(RecordingContext::from_metadata(&expected)?, context);
        assert_eq!(
            ContextValueState::ALL.map(ContextValueState::as_str),
            ["unknown", "not_applicable", "known"]
        );
        for state in ContextValueState::ALL {
            assert_eq!(ContextValueState::parse(state.as_str())?, state);
        }
        assert_eq!(
            ContextValueState::parse("Known"),
            Err(RecordingContextError::InvalidEnumValue {
                enum_name: "ContextValueState",
                value: "Known".into(),
            })
        );
        Ok(())
    }

    #[test]
    fn context_schema_descriptors_cover_accessors_metadata_and_schema_version()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut context = RecordingContext {
            intent: RecordingIntent::ResearchDeclared,
            loading_mode: LoadingMode::Pressure,
            calibration_status: CalibrationStatus::Uncalibrated,
            ..Default::default()
        };
        assert_eq!(CONTEXT_FIELD_SCHEMA.len(), ContextField::COUNT);
        for (index, field) in ContextField::ALL.into_iter().enumerate() {
            assert_eq!(field.index(), index);
            assert_eq!(ContextField::from_key(field.key()), Some(field));
            let descriptor = field.descriptor();
            assert_eq!(CONTEXT_FIELD_SCHEMA.get(index), Some(&descriptor));
            assert_eq!(descriptor.key(), field.key());
            match (field, descriptor) {
                (
                    ContextField::Text(text_field),
                    ContextFieldDescriptor::Text {
                        field: descriptor_field,
                        is_sha256,
                        ..
                    },
                ) => {
                    assert_eq!(descriptor_field, text_field);
                    let value = ContextValue::Known(if is_sha256 {
                        "a".repeat(64)
                    } else {
                        format!("value-{}", text_field.key())
                    });
                    text_field.assign(&mut context, value.clone());
                    assert_eq!(text_field.value(&context), &value);
                }
                (
                    ContextField::Quantity(quantity_field),
                    ContextFieldDescriptor::Quantity {
                        field: descriptor_field,
                        units,
                        non_negative,
                        ..
                    },
                ) => {
                    assert_eq!(descriptor_field, quantity_field);
                    assert_eq!(quantity_field.units(), units);
                    assert_eq!(quantity_field.requires_non_negative(), non_negative);
                    let unit = units
                        .first()
                        .copied()
                        .ok_or_else(|| test_error("quantity descriptor has no units"))?;
                    let value = ContextValue::Known(ContextQuantity { value: 1.0, unit });
                    quantity_field.assign(&mut context, value.clone());
                    assert_eq!(quantity_field.value(&context), &value);
                }
                _ => return Err(test_error("field descriptor kind mismatch")),
            }
        }
        let metadata = context.metadata()?;
        let expected_schema_version = CONTEXT_SCHEMA_VERSION.to_string();
        assert_eq!(metadata.len(), MAX_CONTEXT_FIELDS);
        assert_eq!(
            metadata.get("schema_version").map(String::as_str),
            Some(expected_schema_version.as_str())
        );
        for descriptor in CONTEXT_FIELD_SCHEMA {
            assert!(metadata.contains_key(&format!("{}.state", descriptor.key())));
            assert!(metadata.contains_key(&format!("{}.value", descriptor.key())));
            if let ContextFieldDescriptor::Quantity { .. } = descriptor {
                assert!(metadata.contains_key(&format!("{}.unit", descriptor.key())));
            }
        }
        assert_eq!(RecordingContext::from_metadata(&metadata)?, context);
        let mut unsupported = metadata.clone();
        assert!(
            unsupported
                .insert(
                    "schema_version".into(),
                    (CONTEXT_SCHEMA_VERSION + 1).to_string(),
                )
                .is_some()
        );
        assert_eq!(
            RecordingContext::from_metadata_checked(&unsupported),
            Err(RecordingContextError::UnsupportedSchema)
        );
        Ok(())
    }

    #[test]
    fn context_field_validation_reports_typed_errors_and_missing_fields()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            TextField::SkinSample.validate(&ContextValue::Known("  ".into())),
            Err(RecordingContextError::InvalidTextField {
                field: TextField::SkinSample
            })
        );
        let Err(sha_error) = TextField::ProfileSha256.validate(&ContextValue::Known("ABC".into()))
        else {
            return Err(test_error("expected sha256 validation failure"));
        };
        assert_eq!(sha_error, RecordingContextError::InvalidSha256);
        assert_eq!(
            sha_error.context_field(),
            Some(ContextField::Text(TextField::ProfileSha256))
        );
        let Err(unit_error) =
            QuantityField::ContactForce.validate(&ContextValue::Known(ContextQuantity {
                value: 1.0,
                unit: ContextUnit::Seconds,
            }))
        else {
            return Err(test_error("expected incompatible unit validation failure"));
        };
        assert_eq!(
            unit_error,
            RecordingContextError::IncompatibleUnit {
                field: QuantityField::ContactForce,
                unit: "s"
            }
        );
        assert_eq!(
            unit_error.context_field(),
            Some(ContextField::Quantity(QuantityField::ContactForce))
        );
        assert_eq!(
            QuantityField::ContactTiming.validate(&ContextValue::Known(ContextQuantity {
                value: -1.0,
                unit: ContextUnit::Seconds,
            })),
            Err(RecordingContextError::NegativeContactTiming)
        );
        let missing = RecordingContext::default().missing_research_context_fields();
        assert!(
            missing.contains(&MissingResearchField::Context(ContextField::Text(
                TextField::SkinSample
            )))
        );
        assert!(
            missing.contains(&MissingResearchField::Context(ContextField::Quantity(
                QuantityField::ContactForce
            )))
        );
        Ok(())
    }
}
