use std::collections::BTreeSet;

use crate::bench::failure::{BenchFailure, communication_failure, identity_failure};
use crate::instrument::{InstrumentDisplayState, InstrumentKind, InstrumentSetupState};
use crate::scpi::attributes::{
    AttributeId, InstrumentSnapshot, InstrumentValue, ScopeAttribute, WavegenAttribute,
    attribute_definition, build_set_command, format_attribute_value, values_equal,
    verify_unchanged_except,
};
use crate::scpi::link::{InstrumentLink, blanket_snapshot, verify_link_identity};

pub(crate) struct OperationOutcome {
    pub(crate) display: InstrumentDisplayState,
    pub(crate) snapshot: Option<InstrumentSnapshot>,
}

fn failed_outcome(message: String) -> OperationOutcome {
    OperationOutcome {
        display: InstrumentDisplayState::Failed { message },
        snapshot: None,
    }
}

pub(crate) fn failed_display_change(error: DisplayChangeError) -> OperationOutcome {
    OperationOutcome {
        display: InstrumentDisplayState::Failed {
            message: error.message,
        },
        snapshot: error.after,
    }
}

pub(crate) struct DisplayChangeError {
    pub(crate) message: String,
    pub(crate) before: Option<InstrumentSnapshot>,
    pub(crate) after: Option<InstrumentSnapshot>,
}

fn display_change_failure(
    kind: InstrumentKind,
    operation: &'static str,
    summary: impl Into<String>,
    guidance: impl Into<String>,
    technical_detail: impl Into<String>,
    before: Option<InstrumentSnapshot>,
    after: Option<InstrumentSnapshot>,
) -> DisplayChangeError {
    let failure =
        BenchFailure::for_instrument(kind, operation, summary, guidance, technical_detail);
    failure.log();
    DisplayChangeError {
        message: failure.user_message(),
        before,
        after,
    }
}

pub(crate) fn run_display_change(
    link: &mut dyn InstrumentLink,
    kind: InstrumentKind,
    targets: &[(AttributeId, InstrumentValue)],
) -> Result<(InstrumentSnapshot, InstrumentSnapshot), DisplayChangeError> {
    verify_link_identity(link, kind).map_err(|error| {
        display_change_failure(
            kind,
            "apply display state",
            format!(
                "The {} could not be identified before changing its display.",
                kind.name()
            ),
            format!(
                "Reconnect the {} and choose Recheck USB, then retry.",
                kind.name()
            ),
            error.to_string(),
            None,
            None,
        )
    })?;
    let before = blanket_snapshot(link, kind).map_err(|error| {
        display_change_failure(
            kind,
            "read display state",
            format!(
                "The {} stopped responding while reading its display settings.",
                kind.name()
            ),
            format!(
                "Check the {} USB connection and power, then retry.",
                kind.name()
            ),
            error.to_string(),
            None,
            None,
        )
    })?;
    if targets
        .iter()
        .all(|(id, value)| values_equal(before.get(id), Some(value)))
    {
        return Ok((before.clone(), before));
    }
    let mut allowed_changed: BTreeSet<AttributeId> = targets.iter().map(|(id, _)| *id).collect();
    if kind == InstrumentKind::WaveformGenerator {
        allowed_changed.insert(AttributeId::WaveformGenerator(WavegenAttribute::ErrorQueue));
    }
    for (id, value) in targets {
        let definition = attribute_definition(*id).ok_or_else(|| {
            display_change_failure(
                kind,
                "apply display state",
                format!("The {} display request was invalid.", kind.name()),
                "Restart Prophesee Capture and retry.",
                format!("unknown instrument attribute {id:?}"),
                Some(before.clone()),
                None,
            )
        })?;
        if !definition.display_relevant {
            return Err(display_change_failure(
                kind,
                "apply display state",
                format!("The {} display request was invalid.", kind.name()),
                "Restart Prophesee Capture and retry.",
                format!(
                    "attribute {} is not a display attribute and must never be written by a display change",
                    definition.label
                ),
                Some(before.clone()),
                None,
            ));
        }
        let command = build_set_command(definition, value).map_err(|message| {
            display_change_failure(
                kind,
                "apply display state",
                format!("The {} display request was invalid.", kind.name()),
                "Restart Prophesee Capture and retry.",
                message,
                Some(before.clone()),
                None,
            )
        })?;
        link.write(&command).map_err(|error| {
            display_change_failure(
                kind,
                "apply display state",
                format!("The {} rejected a display command.", kind.name()),
                format!(
                    "Check the {} front panel and USB connection, then retry.",
                    kind.name()
                ),
                format!(
                    "command={command:?} attribute={} query={} error={error}",
                    definition.label, definition.query
                ),
                Some(before.clone()),
                None,
            )
        })?;
    }
    let after = blanket_snapshot(link, kind).map_err(|error| {
        display_change_failure(
            kind,
            "verify display state",
            format!(
                "The {} stopped responding while confirming its display state.",
                kind.name()
            ),
            format!(
                "Check the {} USB connection and power, then retry.",
                kind.name()
            ),
            error.to_string(),
            Some(before.clone()),
            None,
        )
    })?;
    verify_unchanged_except(&before, &after, &allowed_changed).map_err(|changed| {
        display_change_failure(
            kind,
            "verify display state",
            format!(
                "The {} changed another setting while its display was being adjusted.",
                kind.name()
            ),
            format!(
                "Check the {} front panel, restore its settings, then retry.",
                kind.name()
            ),
            format!("changed attributes beyond display attributes: {changed:?}"),
            Some(before.clone()),
            Some(after.clone()),
        )
    })?;
    for (id, value) in targets {
        if !values_equal(after.get(id), Some(value)) {
            return Err(display_change_failure(
                kind,
                "verify display state",
                format!(
                    "The {} display did not confirm the requested state.",
                    kind.name()
                ),
                format!(
                    "Check the {} front panel and USB connection, then retry.",
                    kind.name()
                ),
                format!(
                    "attribute {id:?} did not reach requested value {}",
                    format_attribute_value(value)
                ),
                Some(before.clone()),
                Some(after.clone()),
            ));
        }
    }
    Ok((before, after))
}

pub(crate) fn query_instrument(
    link: &mut dyn InstrumentLink,
    kind: InstrumentKind,
    previous_display: &InstrumentDisplayState,
) -> OperationOutcome {
    if let Err(error) = verify_link_identity(link, kind) {
        let failure = identity_failure(kind, "query state", error.to_string());
        failure.log();
        return failed_outcome(failure.user_message());
    }
    let snapshot = match blanket_snapshot(link, kind) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            let failure = communication_failure(
                kind,
                "query state",
                format!(
                    "The {} stopped responding while reading its settings.",
                    kind.name()
                ),
                error.to_string(),
            );
            failure.log();
            return failed_outcome(failure.user_message());
        }
    };
    let display = reconcile_display_from_snapshot(kind, previous_display, &snapshot);
    OperationOutcome {
        display,
        snapshot: Some(snapshot),
    }
}

pub(crate) fn reconcile_display_from_snapshot(
    kind: InstrumentKind,
    previous_display: &InstrumentDisplayState,
    snapshot: &InstrumentSnapshot,
) -> InstrumentDisplayState {
    match kind {
        InstrumentKind::WaveformGenerator => {
            let display_on =
                snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::DisplayOn));
            if *previous_display == InstrumentDisplayState::DarkConfirmed
                && display_on == Some(&InstrumentValue::Bool(false))
            {
                InstrumentDisplayState::DarkConfirmed
            } else {
                InstrumentDisplayState::Unknown
            }
        }
        InstrumentKind::Oscilloscope => {
            let blanked = snapshot.get(&AttributeId::Oscilloscope(ScopeAttribute::Ch4DisplayOn))
                == Some(&InstrumentValue::Bool(false))
                && snapshot.get(&AttributeId::Oscilloscope(
                    ScopeAttribute::WaveformIntensity,
                )) == Some(&InstrumentValue::U64(0))
                && snapshot.get(&AttributeId::Oscilloscope(ScopeAttribute::LabelsOn))
                    == Some(&InstrumentValue::Bool(false));
            if *previous_display == InstrumentDisplayState::BlankedConfirmed && blanked {
                InstrumentDisplayState::BlankedConfirmed
            } else {
                InstrumentDisplayState::Unknown
            }
        }
    }
}

pub(crate) fn reconcile_display_after_setup(
    kind: InstrumentKind,
    previous_display: &InstrumentDisplayState,
    setup: &InstrumentSetupState,
    snapshot: &Option<InstrumentSnapshot>,
) -> InstrumentDisplayState {
    match setup {
        InstrumentSetupState::Unreachable => InstrumentDisplayState::Unreachable,
        InstrumentSetupState::Failed { message, .. } => InstrumentDisplayState::Failed {
            message: message.clone(),
        },
        InstrumentSetupState::Idle
        | InstrumentSetupState::Staged { .. }
        | InstrumentSetupState::Armed { .. } => match snapshot {
            Some(snapshot) => reconcile_display_from_snapshot(kind, previous_display, snapshot),
            None => previous_display.clone(),
        },
    }
}

pub(crate) fn setup_state_from_missing_display(
    display: InstrumentDisplayState,
) -> InstrumentSetupState {
    match display {
        InstrumentDisplayState::Failed { message } => InstrumentSetupState::Failed {
            message,
            technical_detail: String::new(),
        },
        InstrumentDisplayState::Unknown
        | InstrumentDisplayState::Unreachable
        | InstrumentDisplayState::DarkConfirmed
        | InstrumentDisplayState::BlankedConfirmed => InstrumentSetupState::Unreachable,
    }
}
