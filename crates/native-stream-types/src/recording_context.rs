use std::{
    collections::BTreeMap,
    error::Error,
    fmt::{Display, Formatter},
};

pub const CONTEXT_SCHEMA_VERSION: u16 = 1;
pub const MAX_CONTEXT_TEXT_BYTES: usize = 512;
pub const MAX_CONTEXT_FIELDS: usize = 26;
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
        field: &'static str,
    },
    InvalidSha256,
    InvalidQuantityMagnitude {
        field: &'static str,
    },
    IncompatibleUnit {
        field: &'static str,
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
        field: &'static str,
    },
    InvalidQuantityState {
        field: &'static str,
    },
    InvalidNumber {
        field: &'static str,
    },
    MetadataExceedsBounds,
    DuplicateField {
        field: String,
    },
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
                "recording context {field} requires nonempty text without control characters, at most {MAX_CONTEXT_TEXT_BYTES} UTF-8 bytes"
            ),
            Self::InvalidSha256 => formatter.write_str(
                "recording context profile_sha256 requires 64 lowercase hexadecimal characters",
            ),
            Self::InvalidQuantityMagnitude { field } => write!(
                formatter,
                "recording context {field} must be finite with magnitude at most 1e12"
            ),
            Self::IncompatibleUnit { field, unit } => write!(
                formatter,
                "recording context {field} has incompatible unit {unit}"
            ),
            Self::NegativeContactTiming => {
                formatter.write_str("recording context contact_timing cannot be negative")
            }
            Self::MissingCalibrationReference => formatter.write_str(
                "recording context calibration_reference is required for operator_declared_calibrated",
            ),
            Self::InvalidFieldCount { expected } => write!(
                formatter,
                "recording context requires exactly {expected} schema fields"
            ),
            Self::MissingField { field } => {
                write!(formatter, "recording context is missing {field}")
            }
            Self::UnsupportedSchema => {
                formatter.write_str("unsupported recording context schema or qualification")
            }
            Self::InvalidTextFieldState { field } => {
                write!(formatter, "recording context {field} has invalid state/value")
            }
            Self::InvalidQuantityState { field } => {
                write!(formatter, "recording context {field} has invalid state/value/unit")
            }
            Self::InvalidNumber { field } => {
                write!(formatter, "recording context {field} is not a number")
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

#[derive(Clone, Debug, Default, PartialEq)]
pub enum ContextValue<T> {
    #[default]
    Unknown,
    NotApplicable,
    Known(T),
}

impl<T> ContextValue<T> {
    pub fn state_name(&self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::NotApplicable => "not_applicable",
            Self::Known(_) => "known",
        }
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
enum TextField {
    SkinSample,
    CalibrationReference,
    ReferenceChannel,
    RigIdentity,
    ProfileIdentity,
    ProfileSha256,
}

impl TextField {
    const ALL: [Self; 6] = [
        Self::SkinSample,
        Self::CalibrationReference,
        Self::ReferenceChannel,
        Self::RigIdentity,
        Self::ProfileIdentity,
        Self::ProfileSha256,
    ];

    const fn name(self) -> &'static str {
        match self {
            Self::SkinSample => "skin_sample",
            Self::CalibrationReference => "calibration_reference",
            Self::ReferenceChannel => "reference_channel",
            Self::RigIdentity => "rig_identity",
            Self::ProfileIdentity => "profile_identity",
            Self::ProfileSha256 => "profile_sha256",
        }
    }

    fn value(self, context: &RecordingContext) -> &ContextValue<String> {
        match self {
            Self::SkinSample => &context.skin_sample,
            Self::CalibrationReference => &context.calibration_reference,
            Self::ReferenceChannel => &context.reference_channel,
            Self::RigIdentity => &context.rig_identity,
            Self::ProfileIdentity => &context.profile_identity,
            Self::ProfileSha256 => &context.profile_sha256,
        }
    }

    fn assign(self, context: &mut RecordingContext, value: ContextValue<String>) {
        match self {
            Self::SkinSample => context.skin_sample = value,
            Self::CalibrationReference => context.calibration_reference = value,
            Self::ReferenceChannel => context.reference_channel = value,
            Self::RigIdentity => context.rig_identity = value,
            Self::ProfileIdentity => context.profile_identity = value,
            Self::ProfileSha256 => context.profile_sha256 = value,
        }
    }

    const fn is_sha256(self) -> bool {
        matches!(self, Self::ProfileSha256)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QuantityField {
    DriftRate,
    ContactForce,
    ContactTiming,
}

impl QuantityField {
    const ALL: [Self; 3] = [Self::DriftRate, Self::ContactForce, Self::ContactTiming];

    const fn name(self) -> &'static str {
        match self {
            Self::DriftRate => "drift_rate",
            Self::ContactForce => "contact_force",
            Self::ContactTiming => "contact_timing",
        }
    }

    fn value(self, context: &RecordingContext) -> &ContextValue<ContextQuantity> {
        match self {
            Self::DriftRate => &context.drift_rate,
            Self::ContactForce => &context.contact_force,
            Self::ContactTiming => &context.contact_timing,
        }
    }

    fn assign(self, context: &mut RecordingContext, value: ContextValue<ContextQuantity>) {
        match self {
            Self::DriftRate => context.drift_rate = value,
            Self::ContactForce => context.contact_force = value,
            Self::ContactTiming => context.contact_timing = value,
        }
    }

    const fn accepts_unit(self, unit: ContextUnit) -> bool {
        match self {
            Self::DriftRate => matches!(
                unit,
                ContextUnit::MicrometersPerSecond
                    | ContextUnit::MillimetersPerSecond
                    | ContextUnit::NewtonsPerSecond
            ),
            Self::ContactForce => matches!(
                unit,
                ContextUnit::Newtons | ContextUnit::Millinewtons | ContextUnit::RawCounts
            ),
            Self::ContactTiming => matches!(
                unit,
                ContextUnit::Seconds | ContextUnit::Milliseconds | ContextUnit::Microseconds
            ),
        }
    }

    const fn requires_non_negative(self) -> bool {
        matches!(self, Self::ContactTiming)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MetadataValueState {
    Unknown,
    NotApplicable,
    Known,
}

impl MetadataValueState {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "unknown" => Some(Self::Unknown),
            "not_applicable" => Some(Self::NotApplicable),
            "known" => Some(Self::Known),
            _ => None,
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
    pub fn validate(&self) -> Result<(), String> {
        self.validate_checked().map_err(String::from)
    }

    pub fn validate_checked(&self) -> Result<(), RecordingContextError> {
        for field in TextField::ALL {
            if let ContextValue::Known(value) = field.value(self) {
                if value.trim().is_empty()
                    || value.len() > MAX_CONTEXT_TEXT_BYTES
                    || value.chars().any(char::is_control)
                {
                    return Err(RecordingContextError::InvalidTextField {
                        field: field.name(),
                    });
                }
                if field.is_sha256()
                    && (value.len() != 64
                        || !value
                            .bytes()
                            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()))
                {
                    return Err(RecordingContextError::InvalidSha256);
                }
            }
        }
        for field in QuantityField::ALL {
            if let ContextValue::Known(quantity) = field.value(self) {
                if !quantity.value.is_finite() || quantity.value.abs() > 1e12 {
                    return Err(RecordingContextError::InvalidQuantityMagnitude {
                        field: field.name(),
                    });
                }
                if !field.accepts_unit(quantity.unit) {
                    return Err(RecordingContextError::IncompatibleUnit {
                        field: field.name(),
                        unit: quantity.unit.as_str(),
                    });
                }
                if field.requires_non_negative() && quantity.value < 0.0 {
                    return Err(RecordingContextError::NegativeContactTiming);
                }
            }
        }
        if self.calibration_status == CalibrationStatus::OperatorDeclaredCalibrated
            && !matches!(self.calibration_reference, ContextValue::Known(_))
        {
            return Err(RecordingContextError::MissingCalibrationReference);
        }
        Ok(())
    }

    pub fn missing_research_fields(&self) -> Vec<&'static str> {
        let mut missing = Vec::new();
        if self.loading_mode == LoadingMode::Unknown {
            missing.push("loading_mode");
        }
        for field in TextField::ALL {
            if field.value(self).is_unknown() {
                missing.push(field.name());
            }
        }
        for field in QuantityField::ALL {
            if field.value(self).is_unknown() {
                missing.push(field.name());
            }
        }
        if self.calibration_status == CalibrationStatus::Unknown {
            missing.push("calibration_status");
        }
        missing
    }

    pub fn metadata(&self) -> Result<BTreeMap<String, String>, RecordingContextError> {
        self.validate_checked()?;
        let mut metadata = BTreeMap::from([
            ("schema_version".into(), CONTEXT_SCHEMA_VERSION.to_string()),
            ("qualification".into(), CONTEXT_QUALIFICATION.into()),
            ("intent".into(), self.intent.as_str().into()),
            ("loading_mode".into(), self.loading_mode.as_str().into()),
            (
                "calibration_status".into(),
                self.calibration_status.as_str().into(),
            ),
        ]);
        for field in TextField::ALL {
            let value = field.value(self);
            let name = field.name();
            metadata.insert(format!("{name}.state"), value.state_name().into());
            metadata.insert(
                format!("{name}.value"),
                match value {
                    ContextValue::Known(value) => value.clone(),
                    _ => String::new(),
                },
            );
        }
        for field in QuantityField::ALL {
            let value = field.value(self);
            let name = field.name();
            metadata.insert(format!("{name}.state"), value.state_name().into());
            let (number, unit) = match value {
                ContextValue::Known(value) => (value.value.to_string(), value.unit.as_str()),
                _ => (String::new(), "unspecified"),
            };
            metadata.insert(format!("{name}.value"), number);
            metadata.insert(format!("{name}.unit"), unit.into());
        }
        Ok(metadata)
    }

    pub fn from_metadata(metadata: &BTreeMap<String, String>) -> Result<Self, String> {
        Self::from_metadata_checked(metadata).map_err(String::from)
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
        let get = |field: &str| {
            metadata.get(field).map(String::as_str).ok_or_else(|| {
                RecordingContextError::MissingField {
                    field: field.to_owned(),
                }
            })
        };
        if get("schema_version")? != "1" || get("qualification")? != CONTEXT_QUALIFICATION {
            return Err(RecordingContextError::UnsupportedSchema);
        }
        let mut context = Self {
            intent: RecordingIntent::parse(get("intent")?)?,
            loading_mode: LoadingMode::parse(get("loading_mode")?)?,
            calibration_status: CalibrationStatus::parse(get("calibration_status")?)?,
            ..Self::default()
        };
        for field in TextField::ALL {
            let state_key = format!("{}.state", field.name());
            let value_key = format!("{}.value", field.name());
            let value = get(&value_key)?;
            let value = match MetadataValueState::parse(get(&state_key)?) {
                Some(MetadataValueState::Unknown) if value.is_empty() => ContextValue::Unknown,
                Some(MetadataValueState::NotApplicable) if value.is_empty() => {
                    ContextValue::NotApplicable
                }
                Some(MetadataValueState::Known) => ContextValue::Known(value.into()),
                _ => {
                    return Err(RecordingContextError::InvalidTextFieldState {
                        field: field.name(),
                    });
                }
            };
            field.assign(&mut context, value);
        }
        for field in QuantityField::ALL {
            let state_key = format!("{}.state", field.name());
            let value_key = format!("{}.value", field.name());
            let unit_key = format!("{}.unit", field.name());
            let value = get(&value_key)?;
            let unit = ContextUnit::parse(get(&unit_key)?)?;
            let value = match MetadataValueState::parse(get(&state_key)?) {
                Some(MetadataValueState::Unknown)
                    if value.is_empty() && unit == ContextUnit::Unspecified =>
                {
                    ContextValue::Unknown
                }
                Some(MetadataValueState::NotApplicable)
                    if value.is_empty() && unit == ContextUnit::Unspecified =>
                {
                    ContextValue::NotApplicable
                }
                Some(MetadataValueState::Known) => ContextValue::Known(ContextQuantity {
                    value: value.parse::<f64>().map_err(|_| {
                        RecordingContextError::InvalidNumber {
                            field: field.name(),
                        }
                    })?,
                    unit,
                }),
                _ => {
                    return Err(RecordingContextError::InvalidQuantityState {
                        field: field.name(),
                    });
                }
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

    #[test]
    fn context_metadata_preserves_unknown_and_not_applicable() {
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
        let metadata = context.metadata().unwrap();
        assert_eq!(metadata.len(), MAX_CONTEXT_FIELDS);
        assert_eq!(RecordingContext::from_metadata(&metadata).unwrap(), context);
        assert!(!context.missing_research_fields().contains(&"contact_force"));
        assert!(
            context
                .missing_research_fields()
                .contains(&"contact_timing")
        );
        let mut invalid = metadata;
        invalid.insert("contact_force.value".into(), "0".into());
        assert!(RecordingContext::from_metadata(&invalid).is_err());
    }

    #[test]
    fn context_rejects_units_nonfinite_text_hash_and_false_calibration() {
        for value in [f64::NAN, f64::INFINITY, 1e13] {
            let context = RecordingContext {
                contact_force: ContextValue::Known(ContextQuantity {
                    value,
                    unit: ContextUnit::Newtons,
                }),
                ..Default::default()
            };
            assert!(context.validate().is_err());
        }
        for context in [
            RecordingContext {
                contact_force: ContextValue::Known(ContextQuantity {
                    value: 1.0,
                    unit: ContextUnit::Seconds,
                }),
                ..Default::default()
            },
            RecordingContext {
                skin_sample: ContextValue::Known("é".repeat(257)),
                ..Default::default()
            },
            RecordingContext {
                skin_sample: ContextValue::Known("a\0b".into()),
                ..Default::default()
            },
            RecordingContext {
                profile_sha256: ContextValue::Known("not a hash".into()),
                ..Default::default()
            },
            RecordingContext {
                calibration_status: CalibrationStatus::OperatorDeclaredCalibrated,
                ..Default::default()
            },
        ] {
            assert!(context.validate().is_err());
        }
    }
}
