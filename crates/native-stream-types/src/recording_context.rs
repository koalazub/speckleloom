use std::collections::BTreeMap;

pub const CONTEXT_SCHEMA_VERSION: u16 = 1;
pub const MAX_CONTEXT_TEXT_BYTES: usize = 512;
pub const MAX_CONTEXT_FIELDS: usize = 26;
pub const CONTEXT_METADATA_NAME: &str = "recording_context";
pub const CONTEXT_METADATA_PREFIX: &str = "recording_context.";
pub const CONTEXT_QUALIFICATION: &str = "operator_declaration_not_validation";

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

            pub fn parse(value: &str) -> Result<Self, String> {
                match value {
                    $first_text => Ok(Self::$first),
                    $($text => Ok(Self::$variant),)*
                    _ => Err(format!("invalid {} value {value:?}", stringify!($name))),
                }
            }
        }

        impl TryFrom<u8> for $name {
            type Error = String;

            fn try_from(value: u8) -> Result<Self, String> {
                match value {
                    $first_id => Ok(Self::$first),
                    $($id => Ok(Self::$variant),)*
                    _ => Err(format!("invalid {} enum {value}", stringify!($name))),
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
    fn text_fields(&self) -> [(&'static str, &ContextValue<String>); 6] {
        [
            ("skin_sample", &self.skin_sample),
            ("calibration_reference", &self.calibration_reference),
            ("reference_channel", &self.reference_channel),
            ("rig_identity", &self.rig_identity),
            ("profile_identity", &self.profile_identity),
            ("profile_sha256", &self.profile_sha256),
        ]
    }

    fn quantity_fields(&self) -> [(&'static str, &ContextValue<ContextQuantity>); 3] {
        [
            ("drift_rate", &self.drift_rate),
            ("contact_force", &self.contact_force),
            ("contact_timing", &self.contact_timing),
        ]
    }

    pub fn validate(&self) -> Result<(), String> {
        for (field, value) in self.text_fields() {
            if let ContextValue::Known(value) = value {
                if value.trim().is_empty()
                    || value.len() > MAX_CONTEXT_TEXT_BYTES
                    || value.chars().any(char::is_control)
                {
                    return Err(format!(
                        "recording context {field} requires nonempty text without control characters, at most {MAX_CONTEXT_TEXT_BYTES} UTF-8 bytes"
                    ));
                }
                if field == "profile_sha256"
                    && (value.len() != 64
                        || !value
                            .bytes()
                            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()))
                {
                    return Err("recording context profile_sha256 requires 64 lowercase hexadecimal characters".into());
                }
            }
        }
        for (field, value) in self.quantity_fields() {
            if let ContextValue::Known(quantity) = value {
                if !quantity.value.is_finite() || quantity.value.abs() > 1e12 {
                    return Err(format!(
                        "recording context {field} must be finite with magnitude at most 1e12"
                    ));
                }
                let valid_unit = match field {
                    "drift_rate" => matches!(
                        quantity.unit,
                        ContextUnit::MicrometersPerSecond
                            | ContextUnit::MillimetersPerSecond
                            | ContextUnit::NewtonsPerSecond
                    ),
                    "contact_force" => matches!(
                        quantity.unit,
                        ContextUnit::Newtons | ContextUnit::Millinewtons | ContextUnit::RawCounts
                    ),
                    "contact_timing" => matches!(
                        quantity.unit,
                        ContextUnit::Seconds
                            | ContextUnit::Milliseconds
                            | ContextUnit::Microseconds
                    ),
                    _ => false,
                };
                if !valid_unit {
                    return Err(format!(
                        "recording context {field} has incompatible unit {}",
                        quantity.unit.as_str()
                    ));
                }
                if field == "contact_timing" && quantity.value < 0.0 {
                    return Err("recording context contact_timing cannot be negative".into());
                }
            }
        }
        if self.calibration_status == CalibrationStatus::OperatorDeclaredCalibrated
            && !matches!(self.calibration_reference, ContextValue::Known(_))
        {
            return Err("recording context calibration_reference is required for operator_declared_calibrated".into());
        }
        Ok(())
    }

    pub fn missing_research_fields(&self) -> Vec<&'static str> {
        let mut missing = Vec::new();
        if self.loading_mode == LoadingMode::Unknown {
            missing.push("loading_mode");
        }
        for (field, value) in self.text_fields() {
            if value.is_unknown() {
                missing.push(field);
            }
        }
        for (field, value) in self.quantity_fields() {
            if value.is_unknown() {
                missing.push(field);
            }
        }
        if self.calibration_status == CalibrationStatus::Unknown {
            missing.push("calibration_status");
        }
        missing
    }

    pub fn metadata(&self) -> Result<BTreeMap<String, String>, String> {
        self.validate()?;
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
        for (field, value) in self.text_fields() {
            metadata.insert(format!("{field}.state"), value.state_name().into());
            metadata.insert(
                format!("{field}.value"),
                match value {
                    ContextValue::Known(value) => value.clone(),
                    _ => String::new(),
                },
            );
        }
        for (field, value) in self.quantity_fields() {
            metadata.insert(format!("{field}.state"), value.state_name().into());
            let (number, unit) = match value {
                ContextValue::Known(value) => (value.value.to_string(), value.unit.as_str()),
                _ => (String::new(), "unspecified"),
            };
            metadata.insert(format!("{field}.value"), number);
            metadata.insert(format!("{field}.unit"), unit.into());
        }
        Ok(metadata)
    }

    pub fn from_metadata(metadata: &BTreeMap<String, String>) -> Result<Self, String> {
        if metadata.len() != MAX_CONTEXT_FIELDS
            || metadata
                .iter()
                .any(|(key, value)| key.len() > 64 || value.len() > MAX_CONTEXT_TEXT_BYTES)
        {
            return Err(format!(
                "recording context requires exactly {MAX_CONTEXT_FIELDS} schema fields"
            ));
        }
        let get = |field: &str| {
            metadata
                .get(field)
                .map(String::as_str)
                .ok_or_else(|| format!("recording context is missing {field}"))
        };
        if get("schema_version")? != "1" || get("qualification")? != CONTEXT_QUALIFICATION {
            return Err("unsupported recording context schema or qualification".into());
        }
        let text = |field: &str| -> Result<ContextValue<String>, String> {
            let value = get(&format!("{field}.value"))?;
            match get(&format!("{field}.state"))? {
                "unknown" if value.is_empty() => Ok(ContextValue::Unknown),
                "not_applicable" if value.is_empty() => Ok(ContextValue::NotApplicable),
                "known" => Ok(ContextValue::Known(value.into())),
                _ => Err(format!("recording context {field} has invalid state/value")),
            }
        };
        let quantity = |field: &str| -> Result<ContextValue<ContextQuantity>, String> {
            let value = get(&format!("{field}.value"))?;
            let unit = ContextUnit::parse(get(&format!("{field}.unit"))?)?;
            match get(&format!("{field}.state"))? {
                "unknown" if value.is_empty() && unit == ContextUnit::Unspecified => {
                    Ok(ContextValue::Unknown)
                }
                "not_applicable" if value.is_empty() && unit == ContextUnit::Unspecified => {
                    Ok(ContextValue::NotApplicable)
                }
                "known" => Ok(ContextValue::Known(ContextQuantity {
                    value: value
                        .parse::<f64>()
                        .map_err(|_| format!("recording context {field} is not a number"))?,
                    unit,
                })),
                _ => Err(format!(
                    "recording context {field} has invalid state/value/unit"
                )),
            }
        };
        let context = Self {
            intent: RecordingIntent::parse(get("intent")?)?,
            loading_mode: LoadingMode::parse(get("loading_mode")?)?,
            calibration_status: CalibrationStatus::parse(get("calibration_status")?)?,
            skin_sample: text("skin_sample")?,
            calibration_reference: text("calibration_reference")?,
            reference_channel: text("reference_channel")?,
            rig_identity: text("rig_identity")?,
            profile_identity: text("profile_identity")?,
            profile_sha256: text("profile_sha256")?,
            drift_rate: quantity("drift_rate")?,
            contact_force: quantity("contact_force")?,
            contact_timing: quantity("contact_timing")?,
        };
        context.validate()?;
        Ok(context)
    }
}

impl crate::NativeRecordingConfiguration {
    pub fn set_recording_context(&mut self, context: &RecordingContext) -> Result<(), String> {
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

    pub fn recording_context(&self) -> Result<RecordingContext, String> {
        let mut metadata = BTreeMap::new();
        for (key, value) in &self.metadata {
            if let Some(key) = key.strip_prefix(CONTEXT_METADATA_PREFIX) {
                if key.len() > 64
                    || value.len() > MAX_CONTEXT_TEXT_BYTES
                    || metadata.len() >= MAX_CONTEXT_FIELDS
                {
                    return Err("recording context metadata exceeds bounded schema".into());
                }
                if metadata.insert(key.to_owned(), value.clone()).is_some() {
                    return Err(format!("duplicate recording context field {key}"));
                }
            }
        }
        if metadata.is_empty() {
            Ok(RecordingContext::default())
        } else {
            RecordingContext::from_metadata(&metadata)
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
