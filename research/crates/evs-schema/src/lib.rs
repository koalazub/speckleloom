use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct EventCd {
    pub t_sensor_us: u64,
    pub x: u16,
    pub y: u16,
    pub polarity: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TriggerEvent {
    pub t_sensor_us: u64,
    pub id: u8,
    pub rising: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Chunk {
    pub events: Vec<EventCd>,
    pub triggers: Vec<TriggerEvent>,
}

impl Chunk {
    pub fn is_empty(&self) -> bool {
        self.events.is_empty() && self.triggers.is_empty()
    }

    pub fn max_t_sensor_us(&self) -> Option<u64> {
        let event_t = self.events.last().map(|e| e.t_sensor_us);
        let trigger_t = self.triggers.iter().map(|t| t.t_sensor_us).max();
        event_t.max(trigger_t)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SensorGeometry {
    pub width: u16,
    pub height: u16,
}

impl SensorGeometry {
    pub const EVK4: Self = Self {
        width: 1280,
        height: 720,
    };
    pub const GENX320: Self = Self {
        width: 320,
        height: 320,
    };

    pub const fn pixel_count(self) -> usize {
        self.width as usize * self.height as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EvtFormat {
    Evt20,
    Evt21,
    Evt30,
}

impl EvtFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            EvtFormat::Evt20 => "EVT2",
            EvtFormat::Evt21 => "EVT21",
            EvtFormat::Evt30 => "EVT3",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LoadingMode {
    Pressure,
    Shear,
    Custom(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReferenceChannel {
    ExternalTrigger,
    CorrelationProxy,
    DenseFrames,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SensorConfig {
    pub name: Option<String>,
    pub serial: Option<String>,
    pub geometry: Option<SensorGeometry>,
    pub evt_format: Option<EvtFormat>,
    pub contrast_threshold_setting_verbatim: Option<String>,
    pub biases_verbatim: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RigConfig {
    pub fields: std::collections::BTreeMap<String, String>,
}

impl RigConfig {
    pub fn set(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.fields.insert(key.into(), value.into());
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum SourceKind {
    Synthetic { params: SyntheticParams },
    RawFile { path: String, sha256: String },
    Camera { device: String },
    Native { source_kind: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SyntheticParams {
    pub geometry: SensorGeometry,
    pub seed: u64,
    pub rate_base_hz: f64,
    pub burst_rate_hz: f64,
    pub burst_period_s: f64,
    pub burst_duration_s: f64,
    pub burst_sigma_px: f64,
    pub ramp_s: f64,
    pub trigger_period_s: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrialMeta {
    pub schema_version: u32,
    pub trial_id: String,
    pub started_at_utc: String,
    pub reference_channel: ReferenceChannel,
    pub dense_reference: bool,
    pub skin_sample: Option<String>,
    pub loading_mode: Option<LoadingMode>,
    pub drift_rate_setting: Option<String>,
    pub contact_force_setting: Option<String>,
    pub contact_timing_setting: Option<String>,
    pub sensor: Option<SensorConfig>,
    pub rig: RigConfig,
    pub source: SourceKind,
    pub software: String,
    pub notes: Option<String>,
}

impl TrialMeta {
    pub fn new(trial_id: impl Into<String>, started_at_utc: impl Into<String>) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            trial_id: trial_id.into(),
            started_at_utc: started_at_utc.into(),
            reference_channel: ReferenceChannel::CorrelationProxy,
            dense_reference: false,
            skin_sample: None,
            loading_mode: None,
            drift_rate_setting: None,
            contact_force_setting: None,
            contact_timing_setting: None,
            sensor: None,
            rig: RigConfig::default(),
            source: SourceKind::Camera {
                device: "unknown".to_string(),
            },
            software: format!("speckle-rec v{}", env!("CARGO_PKG_VERSION")),
            notes: None,
        }
    }

    pub fn validate(&self) -> Result<(), MetaError> {
        if self.trial_id.trim().is_empty() {
            return Err(MetaError::EmptyTrialId);
        }
        if !is_rfc3339ish(&self.started_at_utc) {
            return Err(MetaError::InvalidStartedAtUtc);
        }
        if self.schema_version != SCHEMA_VERSION {
            return Err(MetaError::VersionMismatch {
                found: self.schema_version,
                expected: SCHEMA_VERSION,
            });
        }
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MetaError {
    #[error("invalid trial metadata: trial_id must be non-empty")]
    EmptyTrialId,
    #[error("invalid trial metadata: started_at_utc must look like RFC3339 UTC (e.g. 2026-08-23T14:15:30Z)")]
    InvalidStartedAtUtc,
    #[error("schema version mismatch: found {found}, this build expects {expected}")]
    VersionMismatch { found: u32, expected: u32 },
}

fn is_rfc3339ish(s: &str) -> bool {
    let b = s.as_bytes();
    let [
        y0,
        y1,
        y2,
        y3,
        dash1,
        m0,
        m1,
        dash2,
        d0,
        d1,
        t,
        h0,
        h1,
        colon1,
        mi0,
        mi1,
        colon2,
        s0,
        s1,
        zone,
        ..
    ] = b
    else {
        return false;
    };
    let digits = |bytes: &[u8]| bytes.iter().all(u8::is_ascii_digit);
    *dash1 == b'-'
        && *dash2 == b'-'
        && *colon1 == b':'
        && *colon2 == b':'
        && *t == b'T'
        && (*zone == b'Z' || *zone == b'.' || *zone == b'+' || *zone == b'-')
        && digits(&[*y0, *y1, *y2, *y3])
        && digits(&[*m0, *m1])
        && digits(&[*d0, *d1])
        && digits(&[*h0, *h1])
        && digits(&[*mi0, *mi1])
        && digits(&[*s0, *s1])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn good_meta() -> TrialMeta {
        TrialMeta::new("trial-test", "2026-08-23T00:00:00Z")
    }

    #[test]
    fn chunk_max_timestamp_covers_events_and_triggers() {
        assert_eq!(Chunk::default().max_t_sensor_us(), None);
        let mut chunk = Chunk::default();
        chunk.events.push(EventCd {
            t_sensor_us: 100,
            x: 0,
            y: 0,
            polarity: true,
        });
        assert_eq!(chunk.max_t_sensor_us(), Some(100));
        chunk.triggers.push(TriggerEvent {
            t_sensor_us: 250,
            id: 0,
            rising: true,
        });
        chunk.triggers.push(TriggerEvent {
            t_sensor_us: 200,
            id: 0,
            rising: false,
        });
        assert_eq!(chunk.max_t_sensor_us(), Some(250));
    }

    #[test]
    fn validates_metadata_and_rejects_blank_trial_id() -> Result<(), Box<dyn std::error::Error>> {
        good_meta().validate()?;
        for trial_id in ["", "  \t"] {
            let mut meta = good_meta();
            meta.trial_id = trial_id.into();
            assert!(matches!(meta.validate(), Err(MetaError::EmptyTrialId)));
        }
        Ok(())
    }

    #[test]
    fn rejects_bad_timestamp() -> Result<(), Box<dyn std::error::Error>> {
        let mut m = good_meta();
        m.started_at_utc = "yesterday-ish".into();
        assert!(matches!(
            m.validate(),
            Err(MetaError::InvalidStartedAtUtc)
        ));
        Ok(())
    }

    #[test]
    fn rejects_schema_version_mismatch() -> Result<(), Box<dyn std::error::Error>> {
        let mut m = good_meta();
        m.schema_version = SCHEMA_VERSION + 1;
        let error = m.validate().expect_err("version mismatch must fail");
        assert!(matches!(
            error,
            MetaError::VersionMismatch {
                found,
                expected
            } if found == SCHEMA_VERSION + 1 && expected == SCHEMA_VERSION
        ));
        Ok(())
    }

    #[test]
    fn serde_wire_names_are_stable() -> Result<(), Box<dyn std::error::Error>> {
        for (reference, expected) in [
            (ReferenceChannel::ExternalTrigger, "\"external-trigger\""),
            (ReferenceChannel::CorrelationProxy, "\"correlation-proxy\""),
            (ReferenceChannel::DenseFrames, "\"dense-frames\""),
        ] {
            assert_eq!(serde_json::to_string(&reference)?, expected);
        }
        for (mode, expected) in [
            (LoadingMode::Pressure, "\"pressure\""),
            (LoadingMode::Shear, "\"shear\""),
        ] {
            assert_eq!(serde_json::to_string(&mode)?, expected);
        }
        Ok(())
    }
}
