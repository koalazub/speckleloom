use super::{
    NotificationDismissals, NotificationKind, bench_display_token, bench_instrument_alert,
    command_problem_alert, ensure_sentence_period, instrument_setup_token, notification_is_visible,
    recording_preparation_alert, scope_setup_token,
};
use crate::command_state::{CommandProblem, NoticeSeverity, NoticeTopic};
use crate::design_controls::AlertTone;
use crate::process_supervisor::RecordingPreparationSnapshot;
use native_instruments::{
    BenchInstrumentTargets, BenchInstrumentsUpdate, InstrumentDisplayState, InstrumentSetupState,
};

#[test]
fn command_problem_severity_and_topic_map_to_typed_alerts() {
    let recording = command_problem_alert(&CommandProblem {
        severity: NoticeSeverity::Failure,
        topic: NoticeTopic::Recording,
        message: "Recording is blocked until the bench displays are darkened.".into(),
    });
    assert_eq!(recording.tone, AlertTone::Danger);
    assert_eq!(recording.title.as_ref(), "Recording problem");
    assert_eq!(
        recording.message.as_ref(),
        "Recording is blocked until the bench displays are darkened."
    );
    let warning = command_problem_alert(&CommandProblem {
        severity: NoticeSeverity::Warning,
        topic: NoticeTopic::Recording,
        message: "Raw EVT3 saved".into(),
    });
    assert_eq!(warning.tone, AlertTone::Warning);
    assert_eq!(warning.title.as_ref(), "Recording needs attention");
    assert_eq!(warning.message.as_ref(), "Raw EVT3 saved.");
}

#[test]
fn recording_preparation_states_map_to_warning_and_danger_alerts() {
    assert!(recording_preparation_alert(&RecordingPreparationSnapshot::Idle).is_none());
    let failed = recording_preparation_alert(&RecordingPreparationSnapshot::Failed {
        stage: crate::process_supervisor::RecordingPreparationStage::ArmingBench,
        message: "Bench setup failed".into(),
    })
    .expect("failed preparation alert");
    assert_eq!(failed.tone, AlertTone::Danger);
    assert_eq!(failed.title.as_ref(), "Recording preparation failed");
    assert_eq!(failed.message.as_ref(), "Bench setup failed.");
    let cancelled = recording_preparation_alert(&RecordingPreparationSnapshot::Cancelled {
        stage: crate::process_supervisor::RecordingPreparationStage::DarkeningDisplays,
        message: "Cancelled by operator".into(),
    })
    .expect("cancelled preparation alert");
    assert_eq!(cancelled.tone, AlertTone::Warning);
    assert_eq!(cancelled.title.as_ref(), "Recording preparation cancelled");
}

fn alert_lines(alert: &crate::design_controls::AlertState) -> Vec<String> {
    alert.lines.iter().map(|line| line.to_string()).collect()
}

#[test]
fn bench_instrument_states_map_to_honest_usb_warning_and_danger_alerts() {
    let missing = BenchInstrumentsUpdate {
        wavegen_setup: InstrumentSetupState::Unreachable,
        scope_setup: InstrumentSetupState::Unreachable,
        ..BenchInstrumentsUpdate::default()
    };
    let alert = bench_instrument_alert(BenchInstrumentTargets::Both, false, &missing)
        .expect("missing bench alert");
    assert_eq!(alert.tone, AlertTone::Warning);
    assert_eq!(alert.title.as_ref(), "Bench instruments not connected");
    assert_eq!(
        alert_lines(&alert),
        vec![
            "Waveform generator is not connected on USB.".to_owned(),
            "Oscilloscope is not connected on USB.".to_owned(),
        ]
    );
    assert_eq!(
        alert.detail.as_ref().map(|detail| detail.as_ref()),
        Some("Reconnect the USB hub or instrument, then choose Recheck USB.")
    );
    assert!(
        bench_instrument_alert(
            BenchInstrumentTargets::None,
            false,
            &BenchInstrumentsUpdate::default()
        )
        .is_none()
    );
    let failed = BenchInstrumentsUpdate {
            wavegen_setup: InstrumentSetupState::Failed {
                message: "Waveform generator rejected the preset settings. Check the bench settings, then choose Recheck USB.".into(),
                technical_detail: "instrument error queue reported: -221, settings conflict".into(),
            },
            ..BenchInstrumentsUpdate::default()
        };
    let alert = bench_instrument_alert(BenchInstrumentTargets::WavegenOnly, false, &failed)
        .expect("failed bench alert");
    assert_eq!(alert.tone, AlertTone::Danger);
    assert_eq!(alert.title.as_ref(), "Bench instrument failed");
    assert_eq!(
            alert_lines(&alert),
            vec!["Waveform generator rejected the preset settings. Check the bench settings, then choose Recheck USB.".to_owned()]
        );
    assert!(alert.detail.is_none());
    let raw_scpi = BenchInstrumentsUpdate {
            wavegen_setup: InstrumentSetupState::Failed {
                message: "waveform generator readback mismatch: instrument error queue: -222,\"Data out of range; offset; value clipped to lower limit.\"".into(),
                technical_detail: "instrument error queue reported: -222,\"Data out of range; offset; value clipped to lower limit.\"".into(),
            },
            ..BenchInstrumentsUpdate::default()
        };
    let alert = bench_instrument_alert(BenchInstrumentTargets::WavegenOnly, false, &raw_scpi)
        .expect("raw SCPI failure alert");
    let body = alert_lines(&alert).join(" ");
    assert!(!body.contains("-222"), "{body}");
    assert!(!body.contains('"'), "{body}");
    assert!(!body.contains(';'), "{body}");
    assert!(!body.contains("Data out of range"), "{body}");
    assert!(
        body.contains("Waveform generator rejected the preset settings."),
        "{body}"
    );
    let starting = BenchInstrumentsUpdate {
        wavegen_display: InstrumentDisplayState::Failed {
            message: "bench instruments are starting".into(),
        },
        scope_display: InstrumentDisplayState::Failed {
            message: "bench instruments are starting".into(),
        },
        wavegen_setup: InstrumentSetupState::Failed {
            message: "bench instruments are starting".into(),
            technical_detail: String::new(),
        },
        ..BenchInstrumentsUpdate::default()
    };
    assert!(
        bench_instrument_alert(BenchInstrumentTargets::Both, true, &starting).is_none(),
        "starting bench instruments are not a danger alert"
    );
    let mixed = BenchInstrumentsUpdate {
        wavegen_setup: InstrumentSetupState::Failed {
            message: "Identity check failed".into(),
            technical_detail: "expected identity response".into(),
        },
        scope_setup: InstrumentSetupState::Unreachable,
        ..BenchInstrumentsUpdate::default()
    };
    let alert = bench_instrument_alert(BenchInstrumentTargets::Both, false, &mixed)
        .expect("mixed bench alert");
    assert_eq!(alert.tone, AlertTone::Danger);
    assert_eq!(alert.title.as_ref(), "Bench instruments need attention");
    assert_eq!(
        alert_lines(&alert),
        vec![
            "Identity check failed.".to_owned(),
            "Oscilloscope is not connected on USB.".to_owned(),
        ]
    );
    assert_eq!(
        alert.detail.as_ref().map(|detail| detail.as_ref()),
        Some("Reconnect the USB hub or instrument, then choose Recheck USB.")
    );
    let both_failed = BenchInstrumentsUpdate {
        wavegen_setup: InstrumentSetupState::Failed {
            message: "Waveform generator setup failed.".into(),
            technical_detail: "wavegen detail".into(),
        },
        scope_setup: InstrumentSetupState::Failed {
            message: "Oscilloscope setup failed.".into(),
            technical_detail: "scope detail".into(),
        },
        ..BenchInstrumentsUpdate::default()
    };
    let alert = bench_instrument_alert(BenchInstrumentTargets::Both, false, &both_failed)
        .expect("both failed alert");
    assert_eq!(alert.title.as_ref(), "Bench instruments failed");
    assert_eq!(alert_lines(&alert).len(), 2);
    assert_eq!(
        instrument_setup_token(&InstrumentSetupState::Unreachable),
        "not connected on USB"
    );
    assert_eq!(
        scope_setup_token(&InstrumentSetupState::Unreachable),
        "not connected on USB"
    );
    assert_eq!(
        bench_display_token(&InstrumentDisplayState::Unreachable),
        "not connected on USB"
    );
    assert_eq!(ensure_sentence_period("done"), "done.");
    assert_eq!(ensure_sentence_period("done."), "done.");
}

#[test]
fn optional_hardware_warning_alerts_are_hidden_from_notifications_until_real_failure() {
    let missing = BenchInstrumentsUpdate {
        wavegen_setup: InstrumentSetupState::Unreachable,
        scope_setup: InstrumentSetupState::Unreachable,
        ..BenchInstrumentsUpdate::default()
    };
    let bench_warning = bench_instrument_alert(BenchInstrumentTargets::Both, false, &missing)
        .expect("missing bench warning");
    assert_eq!(bench_warning.tone, AlertTone::Warning);
    assert!(!notification_is_visible(
        NotificationKind::BenchInstruments,
        bench_warning.tone
    ));

    let bench_failure = bench_instrument_alert(
        BenchInstrumentTargets::WavegenOnly,
        false,
        &BenchInstrumentsUpdate {
            wavegen_setup: InstrumentSetupState::Failed {
                message: "Identity check failed".into(),
                technical_detail: "identity".into(),
            },
            ..BenchInstrumentsUpdate::default()
        },
    )
    .expect("bench failure");
    assert_eq!(bench_failure.tone, AlertTone::Danger);
    assert!(notification_is_visible(
        NotificationKind::BenchInstruments,
        bench_failure.tone
    ));

    let piezo_warning = crate::design_controls::AlertState::warning(
        "Piezo contact not found",
        "No piezo serial device is available on USB.",
    );
    assert!(!notification_is_visible(
        NotificationKind::PiezoContact,
        piezo_warning.tone
    ));
    let piezo_failure = crate::design_controls::AlertState::danger(
        "Piezo contact failed",
        "The piezo device could not be opened.",
    );
    assert!(notification_is_visible(
        NotificationKind::PiezoContact,
        piezo_failure.tone
    ));

    let mut dismissals = NotificationDismissals::default();
    assert!(!dismissals.is_dismissed(NotificationKind::BenchInstruments));
    dismissals.dismiss(NotificationKind::BenchInstruments);
    assert!(dismissals.is_dismissed(NotificationKind::BenchInstruments));
    dismissals.clear_optional_hardware();
    assert!(!dismissals.is_dismissed(NotificationKind::BenchInstruments));
}
