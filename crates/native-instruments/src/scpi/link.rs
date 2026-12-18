use crate::instrument::InstrumentKind;
use crate::scpi::attributes::{InstrumentSnapshot, parse_attribute_value, registry_for};
use crate::scpi::error::{DiscoveryFailure, InstrumentError};
use crate::scpi::identity::{InstrumentIdentity, bounded_snippet, verify_identity_response};

pub trait InstrumentLink: Send {
    fn query(&mut self, command: &str) -> Result<String, InstrumentError>;
    fn write(&mut self, command: &str) -> Result<(), InstrumentError>;
}

pub fn verify_link_identity(
    link: &mut dyn InstrumentLink,
    kind: InstrumentKind,
) -> Result<InstrumentIdentity, InstrumentError> {
    let raw = link.query("*IDN?")?;
    match verify_identity_response(kind, &raw) {
        Ok(identity) => Ok(identity),
        Err(message) => Err(InstrumentError::Discovery(
            DiscoveryFailure::IdentityMismatch {
                bus: 0,
                address: 0,
                expected: format!("{} {}", kind.model(), kind.serial()),
                got: format!("{} ({message})", bounded_snippet(&raw)),
            },
        )),
    }
}

pub fn blanket_snapshot(
    link: &mut dyn InstrumentLink,
    kind: InstrumentKind,
) -> Result<InstrumentSnapshot, InstrumentError> {
    let mut snapshot = InstrumentSnapshot::new();
    for definition in registry_for(kind) {
        let raw = match link.query(definition.query) {
            Ok(raw) => raw,
            Err(error) => {
                return Err(InstrumentError::BulkIn {
                    context: format!(
                        "cannot query {} {} on {}",
                        definition.label,
                        definition.query,
                        kind.name()
                    ),
                    source: error.to_string(),
                });
            }
        };
        let value = match parse_attribute_value(definition, &raw) {
            Ok(value) => value,
            Err(message) => {
                return Err(InstrumentError::InvalidResponse {
                    context: format!(
                        "cannot parse {} {} on {}",
                        definition.label,
                        definition.query,
                        kind.name()
                    ),
                    source: message,
                });
            }
        };
        snapshot.insert(definition.id, value);
    }
    Ok(snapshot)
}
