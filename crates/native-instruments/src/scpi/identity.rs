use crate::instrument::{
    InstrumentKind, OSCILLOSCOPE_MODEL, OSCILLOSCOPE_SERIAL, WAVEFORM_GENERATOR_MODEL,
    WAVEFORM_GENERATOR_SERIAL,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstrumentIdentity {
    pub manufacturer: String,
    pub model: String,
    pub serial: String,
    pub firmware: String,
}

pub fn parse_identity(raw: &str) -> Result<InstrumentIdentity, String> {
    let fields: Vec<String> = raw
        .split(',')
        .map(|field| field.trim().to_string())
        .collect();
    if fields.len() < 2 {
        return Err(format!("invalid *IDN? response {raw:?}"));
    }
    Ok(InstrumentIdentity {
        manufacturer: fields.first().cloned().unwrap_or_default(),
        model: fields.get(1).cloned().unwrap_or_default(),
        serial: fields.get(2).cloned().unwrap_or_default(),
        firmware: fields.get(3).cloned().unwrap_or_default(),
    })
}

pub fn verify_identity_response(
    kind: InstrumentKind,
    raw: &str,
) -> Result<InstrumentIdentity, String> {
    let identity = parse_identity(raw)?;
    let model_matches = identity.model == kind.model();
    if !model_matches {
        return Err(format!(
            "identity mismatch for {}: expected model {}, got {:?}",
            kind.name(),
            kind.model(),
            identity.model
        ));
    }
    if identity.serial != kind.serial() {
        return Err(format!(
            "identity mismatch for {}: expected serial {}, got {:?}",
            kind.name(),
            kind.serial(),
            identity.serial
        ));
    }
    Ok(identity)
}

pub const IDENTITY_SNIPPET_MAX_CHARS: usize = 64;

pub(crate) fn bounded_snippet(raw: &str) -> String {
    raw.chars().take(IDENTITY_SNIPPET_MAX_CHARS).collect()
}

pub(crate) fn expected_bench_identities() -> String {
    format!(
        "{} {} or {} {}",
        WAVEFORM_GENERATOR_MODEL,
        WAVEFORM_GENERATOR_SERIAL,
        OSCILLOSCOPE_MODEL,
        OSCILLOSCOPE_SERIAL
    )
}
