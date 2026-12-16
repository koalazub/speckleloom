use crate::bench::recording_gate::*;
use crate::bench::service::*;
use crate::bench::shared::*;
use crate::bench::status::*;
use crate::bench::worker::*;
use crate::discovery::*;
use crate::instrument::*;
use crate::preset::*;
use crate::scope::*;
use crate::scpi::attributes::*;
use crate::scpi::error::*;
use crate::scpi::format::*;
use crate::scpi::identity::*;
use crate::scpi::link::*;
use crate::transport::usb::*;
use crate::transport::usbtmc::*;
use crate::transport::{MAX_RESPONSE_BYTES, USBTMC_MSG_IN};
use crate::wavegen::*;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc::{Receiver, SyncSender, sync_channel},
};
use std::thread;
use std::time::Duration;

struct TestRelease {
    send: Option<Box<dyn FnOnce() + Send>>,
}

impl TestRelease {
    fn new(send: impl FnOnce() + Send + 'static) -> Self {
        Self {
            send: Some(Box::new(send)),
        }
    }

    fn release(mut self) {
        self.send();
    }

    fn send(&mut self) {
        if let Some(send) = self.send.take() {
            send();
        }
    }
}

impl Drop for TestRelease {
    fn drop(&mut self) {
        self.send();
    }
}

struct FakeLink {
    responses: BTreeMap<String, VecDeque<String>>,
    written: Vec<String>,
}

impl FakeLink {
    fn new(entries: Vec<(&str, Vec<&str>)>) -> Self {
        let mut responses: BTreeMap<String, VecDeque<String>> = BTreeMap::new();
        for (query, values) in entries {
            responses.insert(
                query.to_string(),
                values.iter().map(|value| value.to_string()).collect(),
            );
        }
        Self {
            responses,
            written: Vec::new(),
        }
    }
}

impl InstrumentLink for FakeLink {
    fn query(&mut self, command: &str) -> Result<String, InstrumentError> {
        let queue = self
            .responses
            .get_mut(command)
            .ok_or_else(|| InstrumentError::BulkIn {
                context: "fake instrument link query failed".to_owned(),
                source: format!("no scripted response for {command}"),
            })?;
        queue.pop_front().ok_or_else(|| InstrumentError::BulkIn {
            context: "fake instrument link query failed".to_owned(),
            source: format!("scripted responses exhausted for {command}"),
        })
    }

    fn write(&mut self, command: &str) -> Result<(), InstrumentError> {
        self.written.push(command.to_string());
        Ok(())
    }
}

fn wavegen_link(display_after: &str, output_after: &str) -> FakeLink {
    FakeLink::new(vec![
        ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
        ("FUNCtion?", vec!["SINusoid", "SINusoid"]),
        ("FREQuency?", vec!["0.5", "0.5"]),
        ("VOLTage?", vec!["0.36", "0.36"]),
        ("VOLTage:OFFSet?", vec!["0.18", "0.18"]),
        ("PHASe?", vec!["0", "0"]),
        ("OUTPut?", vec!["0", output_after]),
        ("OUTPut:SYNC?", vec!["1", "1"]),
        ("DISPlay?", vec!["1", display_after]),
        ("SYSTem:ERRor?", vec!["+0,No error", "+0,No error"]),
    ])
}

fn scope_link(
    ch4_after: &str,
    scale_after: &str,
    intensity_after: &str,
    labels_after: &str,
) -> FakeLink {
    FakeLink::new(vec![
        (
            "*IDN?",
            vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"],
        ),
        (":CHANnel4:DISPlay?", vec!["1", ch4_after]),
        (":CHANnel4:SCALe?", vec!["0.2", scale_after]),
        (":CHANnel4:COUPling?", vec!["DC", "DC"]),
        (":TIMebase:SCALe?", vec!["0.5", "0.5"]),
        (":DISPlay:INTensity:WAVeform?", vec!["75", intensity_after]),
        (":DISPlay:LABel?", vec!["1", labels_after]),
    ])
}

fn assert_float(value: Option<&InstrumentValue>, expected: f64) {
    match value {
        Some(InstrumentValue::F64(actual)) => {
            assert!((actual - expected).abs() < 1e-12, "{actual} != {expected}")
        }
        other => panic!("expected float {expected}, got {other:?}"),
    }
}

#[test]
fn lvdt_measurement_uses_selected_channel_and_parses_scope_values() {
    let mut link = FakeLink::new(vec![
        (
            "*IDN?",
            vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"],
        ),
        (":CHANnel4:DISPlay?", vec!["1"]),
        (":CHANnel4:COUPling?", vec!["DC"]),
        (":OPERegister:CONDition?", vec!["+4136"]),
        (":MEASure:VAVerage? CHANnel4", vec!["+1.250000E+00"]),
        (":MEASure:VPP? CHANnel4", vec!["+2.500000E-01"]),
    ]);
    let (mean, vpp) = measure_scope_lvdt(&mut link, ScopeChannel::Four).expect("LVDT measurement");
    assert!((mean - 1.25).abs() < 1e-12);
    assert_eq!(vpp.map(|value| (value - 0.25).abs() < 1e-12), Some(true));
    assert_eq!(link.written, vec![":STOP", ":RUN"]);
    assert_eq!(ScopeChannel::parse("ch2"), Some(ScopeChannel::Two));
    assert_eq!(ScopeChannel::default(), ScopeChannel::Four);
}

#[test]
fn lvdt_measurement_rejects_overflow_placeholder_values() {
    assert!(parse_measurement_voltage("LVDT average voltage", "+9.9E+37").is_err());
    assert!(parse_measurement_voltage("LVDT average voltage", "nan").is_err());
    assert!(parse_measurement_voltage("LVDT average voltage", "+1.5E-02").is_ok());
}

#[test]
fn blanket_snapshot_parses_all_wavegen_attributes() {
    let mut link = FakeLink::new(vec![
        ("FUNCtion?", vec!["SINusoid"]),
        ("FREQuency?", vec!["0.5"]),
        ("VOLTage?", vec!["0.36"]),
        ("VOLTage:OFFSet?", vec!["0.18"]),
        ("PHASe?", vec!["0"]),
        ("OUTPut?", vec!["0"]),
        ("OUTPut:SYNC?", vec!["1"]),
        ("DISPlay?", vec!["1"]),
        ("SYSTem:ERRor?", vec!["+0,No error"]),
    ]);
    let snapshot = blanket_snapshot(&mut link, InstrumentKind::WaveformGenerator)
        .expect("wavegen blanket snapshot");
    assert_eq!(snapshot.len(), WAVEFORM_GENERATOR_REGISTRY.len());
    assert_eq!(
        snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::Function)),
        Some(&InstrumentValue::Text("SINusoid".to_string()))
    );
    assert_float(
        snapshot.get(&AttributeId::WaveformGenerator(
            WavegenAttribute::FrequencyHz,
        )),
        0.5,
    );
    assert_float(
        snapshot.get(&AttributeId::WaveformGenerator(
            WavegenAttribute::VoltageVpp,
        )),
        0.36,
    );
    assert_float(
        snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::OffsetV)),
        0.18,
    );
    assert_eq!(
        snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::OutputOn)),
        Some(&InstrumentValue::Bool(false))
    );
    assert_eq!(
        snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::SyncOn)),
        Some(&InstrumentValue::Bool(true))
    );
    assert_eq!(
        snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::DisplayOn)),
        Some(&InstrumentValue::Bool(true))
    );
    assert_eq!(
        snapshot.get(&AttributeId::WaveformGenerator(
            WavegenAttribute::ErrorQueue
        )),
        Some(&InstrumentValue::Text("+0,No error".to_string()))
    );
}

#[test]
fn blanket_snapshot_parses_all_scope_attributes() {
    let mut link = scope_link("1", "0.2", "75", "1");
    let snapshot =
        blanket_snapshot(&mut link, InstrumentKind::Oscilloscope).expect("scope blanket snapshot");
    assert_eq!(snapshot.len(), OSCILLOSCOPE_REGISTRY.len());
    assert_eq!(
        snapshot.get(&AttributeId::Oscilloscope(ScopeAttribute::Ch4DisplayOn)),
        Some(&InstrumentValue::Bool(true))
    );
    assert_float(
        snapshot.get(&AttributeId::Oscilloscope(ScopeAttribute::Ch4ScaleVPerDiv)),
        0.2,
    );
    assert_eq!(
        snapshot.get(&AttributeId::Oscilloscope(ScopeAttribute::Ch4Coupling)),
        Some(&InstrumentValue::Text("DC".to_string()))
    );
    assert_float(
        snapshot.get(&AttributeId::Oscilloscope(ScopeAttribute::TimebaseSPerDiv)),
        0.5,
    );
    assert_eq!(
        snapshot.get(&AttributeId::Oscilloscope(
            ScopeAttribute::WaveformIntensity
        )),
        Some(&InstrumentValue::U64(75))
    );
    assert_eq!(
        snapshot.get(&AttributeId::Oscilloscope(ScopeAttribute::LabelsOn)),
        Some(&InstrumentValue::Bool(true))
    );
}

#[test]
fn verify_unchanged_except_allows_only_listed_changes() {
    let display = AttributeId::WaveformGenerator(WavegenAttribute::DisplayOn);
    let output = AttributeId::WaveformGenerator(WavegenAttribute::OutputOn);
    let before = InstrumentSnapshot::from([
        (display, InstrumentValue::Bool(true)),
        (output, InstrumentValue::Bool(false)),
    ]);
    let after_display_only = InstrumentSnapshot::from([
        (display, InstrumentValue::Bool(false)),
        (output, InstrumentValue::Bool(false)),
    ]);
    assert!(
        verify_unchanged_except(&before, &after_display_only, &BTreeSet::from([display])).is_ok()
    );
    let after_output_changed = InstrumentSnapshot::from([
        (display, InstrumentValue::Bool(false)),
        (output, InstrumentValue::Bool(true)),
    ]);
    assert_eq!(
        verify_unchanged_except(&before, &after_output_changed, &BTreeSet::from([display])),
        Err(vec![output])
    );
}

#[test]
fn wavegen_darkening_confirms_when_only_display_changes() {
    let mut link = wavegen_link("0", "0");
    let mut captured = CapturedDisplaySettings::default();
    let outcome = apply_wavegen_displays(&mut link, false, &mut captured);
    assert_eq!(captured.wavegen_display_on, Some(true));
    assert_eq!(outcome.display, InstrumentDisplayState::DarkConfirmed);
    let snapshot = outcome.snapshot.expect("after snapshot");
    assert_eq!(
        snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::DisplayOn)),
        Some(&InstrumentValue::Bool(false))
    );
    assert_eq!(link.written, vec!["DISPlay OFF".to_string()]);
}

#[test]
fn wavegen_darkening_fails_when_output_changes() {
    let mut link = wavegen_link("0", "1");
    let mut captured = CapturedDisplaySettings::default();
    let outcome = apply_wavegen_displays(&mut link, false, &mut captured);
    match outcome.display {
        InstrumentDisplayState::Failed { message } => {
            assert!(
                message.contains("changed another setting while its display was being adjusted"),
                "{message}"
            );
            assert!(message.contains("restore its settings"), "{message}");
            assert!(!message.contains("OutputOn"), "{message}");
            assert!(!message.contains(';'), "{message}");
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    assert_eq!(link.written, vec!["DISPlay OFF".to_string()]);
}

#[test]
fn scope_blanking_confirms_when_channels_and_display_attributes_change() {
    let mut link = scope_link("0", "0.2", "0", "0");
    let mut captured = CapturedDisplaySettings::default();
    let outcome = apply_scope_displays(&mut link, false, &mut captured);
    assert_eq!(outcome.display, InstrumentDisplayState::BlankedConfirmed);
    assert_eq!(captured.scope_waveform_intensity, Some(75));
    assert_eq!(captured.scope_labels_on, Some(true));
    assert_eq!(captured.scope_ch4_display_on, Some(true));
    let snapshot = outcome.snapshot.expect("after snapshot");
    assert_eq!(
        snapshot.get(&AttributeId::Oscilloscope(ScopeAttribute::Ch4DisplayOn)),
        Some(&InstrumentValue::Bool(false))
    );
    assert_eq!(
        snapshot.get(&AttributeId::Oscilloscope(
            ScopeAttribute::WaveformIntensity
        )),
        Some(&InstrumentValue::U64(0))
    );
    assert_eq!(
        snapshot.get(&AttributeId::Oscilloscope(ScopeAttribute::LabelsOn)),
        Some(&InstrumentValue::Bool(false))
    );
    assert_eq!(
        link.written,
        vec![
            ":DISPlay:INTensity:WAVeform 0".to_string(),
            ":DISPlay:LABel OFF".to_string(),
            ":CHANnel4:DISPlay OFF".to_string(),
        ]
    );
}

#[test]
fn scope_blanking_fails_when_scale_changes() {
    let mut link = scope_link("0", "0.5", "0", "0");
    let mut captured = CapturedDisplaySettings::default();
    let outcome = apply_scope_displays(&mut link, false, &mut captured);
    match outcome.display {
        InstrumentDisplayState::Failed { message } => {
            assert!(
                message.contains("changed another setting while its display was being adjusted"),
                "{message}"
            );
            assert!(!message.contains("Ch4ScaleVPerDiv"), "{message}");
            assert!(!message.contains(';'), "{message}");
        }
        other => panic!("expected Failed, got {other:?}"),
    }
}

#[test]
fn identity_model_and_serial_mismatches_fail_without_confirming() {
    let mut wrong_model = FakeLink::new(vec![
        ("*IDN?", vec!["Keysight Technologies,33522A,MY50002254,1.0"]),
        ("DISPlay?", vec!["1"]),
    ]);
    let mut captured = CapturedDisplaySettings::default();
    let outcome = apply_wavegen_displays(&mut wrong_model, false, &mut captured);
    assert!(matches!(
        outcome.display,
        InstrumentDisplayState::Failed { .. }
    ));

    let mut wrong_serial = scope_link("0", "0.2", "0", "0");
    wrong_serial.responses.insert(
        "*IDN?".to_string(),
        ["Keysight Technologies,DSO-X 2024A,MY99999999,1.0".to_string()]
            .into_iter()
            .collect(),
    );
    let mut captured = CapturedDisplaySettings::default();
    let outcome = apply_scope_displays(&mut wrong_serial, false, &mut captured);
    assert!(matches!(
        outcome.display,
        InstrumentDisplayState::Failed { .. }
    ));
    assert!(wrong_serial.written.is_empty());

    let missing_serial = verify_identity_response(
        InstrumentKind::WaveformGenerator,
        "Keysight Technologies,33521A,,1.0",
    )
    .expect_err("empty serial must be rejected");
    assert!(
        missing_serial.contains("expected serial"),
        "{missing_serial}"
    );
}

#[test]
fn set_commands_use_registry_templates() {
    assert_eq!(
        build_set_command_for(
            AttributeId::WaveformGenerator(WavegenAttribute::DisplayOn),
            &InstrumentValue::Bool(false),
        )
        .expect("wavegen display command"),
        "DISPlay OFF"
    );
    assert_eq!(
        build_set_command_for(
            AttributeId::WaveformGenerator(WavegenAttribute::DisplayOn),
            &InstrumentValue::Bool(true),
        )
        .expect("wavegen display command"),
        "DISPlay ON"
    );
    assert_eq!(
        build_set_command_for(
            AttributeId::Oscilloscope(ScopeAttribute::Ch4DisplayOn),
            &InstrumentValue::Bool(false),
        )
        .expect("scope display command"),
        ":CHANnel4:DISPlay OFF"
    );
    assert_eq!(
        build_set_command_for(
            AttributeId::Oscilloscope(ScopeAttribute::WaveformIntensity),
            &InstrumentValue::U64(0),
        )
        .expect("scope intensity command"),
        ":DISPlay:INTensity:WAVeform 0"
    );
    assert_eq!(
        build_set_command_for(
            AttributeId::Oscilloscope(ScopeAttribute::LabelsOn),
            &InstrumentValue::Bool(false),
        )
        .expect("scope labels command"),
        ":DISPlay:LABel OFF"
    );
    assert!(
        build_set_command_for(
            AttributeId::WaveformGenerator(WavegenAttribute::ErrorQueue),
            &InstrumentValue::Text("+0,No error".to_string()),
        )
        .is_err()
    );
}

#[test]
fn worker_restore_returns_scope_display_attributes_to_captured_values() {
    let scope = FakeLink::new(vec![
        (
            "*IDN?",
            vec![
                "Keysight Technologies,DSO-X 2024A,MY51290250,1.0",
                "Keysight Technologies,DSO-X 2024A,MY51290250,1.0",
            ],
        ),
        (":CHANnel4:DISPlay?", vec!["1", "0", "0", "1"]),
        (":CHANnel4:SCALe?", vec!["0.2", "0.2", "0.2", "0.2"]),
        (":CHANnel4:COUPling?", vec!["DC", "DC", "DC", "DC"]),
        (":TIMebase:SCALe?", vec!["0.5", "0.5", "0.5", "0.5"]),
        (":DISPlay:INTensity:WAVeform?", vec!["75", "0", "0", "75"]),
        (":DISPlay:LABel?", vec!["1", "0", "0", "1"]),
    ]);
    let (mut instruments, updates) =
        BenchInstruments::start_with_links(None, Some(Box::new(scope)));
    let initial = updates.recv().expect("initial update");
    assert_eq!(initial.wavegen_display, InstrumentDisplayState::Unreachable);
    assert_eq!(initial.scope_display, InstrumentDisplayState::Unknown);

    instruments.set_displays_off().expect("queue displays off");
    let blanked = updates.recv().expect("blanked update");
    assert_eq!(
        blanked.scope_display,
        InstrumentDisplayState::BlankedConfirmed
    );
    assert_eq!(blanked.wavegen_display, InstrumentDisplayState::Unreachable);
    let blanked_snapshot = blanked.scope_snapshot.expect("blanked snapshot");
    assert_eq!(
        blanked_snapshot.get(&AttributeId::Oscilloscope(
            ScopeAttribute::WaveformIntensity
        )),
        Some(&InstrumentValue::U64(0))
    );

    instruments.set_displays_on().expect("queue displays on");
    let restored = updates.recv().expect("restored update");
    assert_eq!(restored.scope_display, InstrumentDisplayState::Unknown);
    let restored_snapshot = restored.scope_snapshot.expect("restored snapshot");
    assert_eq!(
        restored_snapshot.get(&AttributeId::Oscilloscope(ScopeAttribute::Ch4DisplayOn)),
        Some(&InstrumentValue::Bool(true))
    );
    assert_eq!(
        restored_snapshot.get(&AttributeId::Oscilloscope(
            ScopeAttribute::WaveformIntensity
        )),
        Some(&InstrumentValue::U64(75))
    );
    assert_eq!(
        restored_snapshot.get(&AttributeId::Oscilloscope(ScopeAttribute::LabelsOn)),
        Some(&InstrumentValue::Bool(true))
    );
    instruments.shutdown();
}

#[test]
fn seeded_captures_restore_scope_after_crash_recovery() {
    let scope = FakeLink::new(vec![
        (
            "*IDN?",
            vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"],
        ),
        (":CHANnel4:DISPlay?", vec!["0", "1"]),
        (":CHANnel4:SCALe?", vec!["0.2", "0.2"]),
        (":CHANnel4:COUPling?", vec!["DC", "DC"]),
        (":TIMebase:SCALe?", vec!["0.5", "0.5"]),
        (":DISPlay:INTensity:WAVeform?", vec!["0", "75"]),
        (":DISPlay:LABel?", vec!["0", "1"]),
    ]);
    let (mut instruments, updates) =
        BenchInstruments::start_with_links(None, Some(Box::new(scope)));
    let _initial = updates.recv().expect("initial update");
    instruments
        .seed_captures(CapturedDisplaySettings {
            scope_waveform_intensity: Some(75),
            scope_labels_on: Some(true),
            scope_ch4_display_on: Some(true),
            ..CapturedDisplaySettings::default()
        })
        .expect("queue seed captures");
    let seeded = updates.recv().expect("seeded update");
    assert_eq!(seeded.captured.scope_waveform_intensity, Some(75));
    instruments.set_displays_on().expect("queue displays on");
    let restored = updates.recv().expect("restored update");
    let snapshot = restored.scope_snapshot.expect("restored snapshot");
    assert_eq!(
        snapshot.get(&AttributeId::Oscilloscope(
            ScopeAttribute::WaveformIntensity
        )),
        Some(&InstrumentValue::U64(75))
    );
    assert_eq!(
        snapshot.get(&AttributeId::Oscilloscope(ScopeAttribute::Ch4DisplayOn)),
        Some(&InstrumentValue::Bool(true))
    );
    assert_eq!(restored.captured, CapturedDisplaySettings::default());
    instruments.shutdown();
}

#[test]
fn worker_reports_unreachable_for_absent_instruments() {
    let (mut instruments, updates) = BenchInstruments::start_with_links(None, None);
    let initial = updates.recv().expect("initial update");
    assert_eq!(initial.wavegen_display, InstrumentDisplayState::Unreachable);
    assert_eq!(initial.scope_display, InstrumentDisplayState::Unreachable);
    instruments.set_displays_off().expect("queue displays off");
    let update = updates.recv().expect("unreachable update");
    assert_eq!(update.wavegen_display, InstrumentDisplayState::Unreachable);
    assert_eq!(update.scope_display, InstrumentDisplayState::Unreachable);
    instruments.shutdown();
}

struct BlockingFirstQueryLink {
    inner: FakeLink,
    release: Receiver<()>,
    blocked: bool,
}

impl InstrumentLink for BlockingFirstQueryLink {
    fn query(&mut self, command: &str) -> Result<String, InstrumentError> {
        if !self.blocked {
            self.blocked = true;
            let received = self.release.recv();
            assert!(received.is_ok());
        }
        self.inner.query(command)
    }

    fn write(&mut self, command: &str) -> Result<(), InstrumentError> {
        self.inner.write(command)
    }
}

#[test]
fn worker_spawn_failure_publishes_failed_instead_of_unknown() {
    let (mut instruments, _updates) = BenchInstruments::new_with_discovered_links(
        Some(DiscoveredLink {
            link: Box::new(wavegen_link("0", "0")),
            device_key: None,
        }),
        Some(DiscoveredLink {
            link: Box::new(scope_link("0", "0.2", "0", "0")),
            device_key: None,
        }),
        false,
        false,
        Box::new(RusbBenchUsbBackend::new()),
    );
    let state = instruments.state();
    match state.wavegen_display {
        InstrumentDisplayState::Failed { message } => {
            assert!(message.contains("not running"), "{message}");
        }
        other => panic!("expected wavegen Failed, got {other:?}"),
    }
    match state.scope_display {
        InstrumentDisplayState::Failed { message } => {
            assert!(message.contains("not running"), "{message}");
        }
        other => panic!("expected scope Failed, got {other:?}"),
    }
    assert!(instruments.set_displays_off().is_err());
    let after_send = instruments.state();
    assert!(matches!(
        after_send.wavegen_display,
        InstrumentDisplayState::Failed { .. }
    ));
    assert!(matches!(
        after_send.scope_display,
        InstrumentDisplayState::Failed { .. }
    ));
    instruments.shutdown();

    let (mut absent, _absent_updates) = BenchInstruments::new_with_discovered_links(
        None,
        None,
        false,
        false,
        Box::new(RusbBenchUsbBackend::new()),
    );
    let absent_state = absent.state();
    assert_eq!(
        absent_state.wavegen_display,
        InstrumentDisplayState::Unreachable
    );
    assert_eq!(
        absent_state.scope_display,
        InstrumentDisplayState::Unreachable
    );
    assert!(absent.set_displays_off().is_err());
    assert_eq!(
        absent.state().wavegen_display,
        InstrumentDisplayState::Unreachable
    );
    absent.shutdown();
}

#[test]
fn send_failure_after_worker_exit_publishes_failed_instead_of_unknown() {
    let (mut instruments, updates) = BenchInstruments::start_with_links(
        Some(Box::new(wavegen_link("0", "0"))),
        Some(Box::new(scope_link("0", "0.2", "0", "0"))),
    );
    let initial = updates.recv().expect("initial update");
    assert_eq!(initial.wavegen_display, InstrumentDisplayState::Unknown);
    assert_eq!(initial.scope_display, InstrumentDisplayState::Unknown);
    instruments.shutdown();
    assert!(instruments.set_displays_off().is_err());
    let state = instruments.state();
    match state.wavegen_display {
        InstrumentDisplayState::Failed { message } => {
            assert!(message.contains("not running"), "{message}");
        }
        other => panic!("expected wavegen Failed, got {other:?}"),
    }
    match state.scope_display {
        InstrumentDisplayState::Failed { message } => {
            assert!(message.contains("not running"), "{message}");
        }
        other => panic!("expected scope Failed, got {other:?}"),
    }
}

#[test]
fn duplicate_displays_off_while_in_flight_is_suppressed_until_completion() {
    let (release_sender, release_receiver) = sync_channel(1);
    let release = TestRelease::new(move || {
        let _ = release_sender.send(());
    });
    let inner = FakeLink::new(vec![
        (
            "*IDN?",
            vec![
                "Keysight Technologies,33521A,MY50002254,1.0",
                "Keysight Technologies,33521A,MY50002254,1.0",
            ],
        ),
        (
            "FUNCtion?",
            vec!["SINusoid", "SINusoid", "SINusoid", "SINusoid"],
        ),
        ("FREQuency?", vec!["0.5", "0.5", "0.5", "0.5"]),
        ("VOLTage?", vec!["0.36", "0.36", "0.36", "0.36"]),
        ("VOLTage:OFFSet?", vec!["0.18", "0.18", "0.18", "0.18"]),
        ("PHASe?", vec!["0", "0", "0", "0"]),
        ("OUTPut?", vec!["0", "0", "0", "0"]),
        ("OUTPut:SYNC?", vec!["1", "1", "1", "1"]),
        ("DISPlay?", vec!["1", "0", "0", "1"]),
        (
            "SYSTem:ERRor?",
            vec!["+0,No error", "+0,No error", "+0,No error", "+0,No error"],
        ),
    ]);
    let link = BlockingFirstQueryLink {
        inner,
        release: release_receiver,
        blocked: false,
    };
    let (mut instruments, updates) = BenchInstruments::start_with_links(Some(Box::new(link)), None);
    let initial = updates.recv().expect("initial update");
    assert_eq!(initial.wavegen_display, InstrumentDisplayState::Unknown);
    assert_eq!(initial.scope_display, InstrumentDisplayState::Unreachable);
    instruments.set_displays_off().expect("queue displays off");
    instruments
        .set_displays_off()
        .expect("duplicate displays off while in flight");
    release.release();
    let dark = updates.recv().expect("dark update");
    assert_eq!(dark.wavegen_display, InstrumentDisplayState::DarkConfirmed);
    assert_eq!(dark.scope_display, InstrumentDisplayState::Unreachable);
    instruments.set_displays_on().expect("queue displays on");
    let restored = updates.recv().expect("restored update");
    assert_eq!(restored.wavegen_display, InstrumentDisplayState::Unknown);
    instruments.shutdown();
}

#[test]
fn recording_gate_opens_only_on_verified_dark_and_blanked_states() {
    let update = |wavegen_display, scope_display| BenchInstrumentsUpdate {
        wavegen_display,
        scope_display,
        updated_unix_ms: 1_000_000,
        ..BenchInstrumentsUpdate::default()
    };
    assert!(
        recording_display_gate(
            false,
            &update(
                InstrumentDisplayState::Unreachable,
                InstrumentDisplayState::Unreachable,
            ),
        )
        .is_ok()
    );
    assert!(
        recording_display_gate(
            true,
            &update(
                InstrumentDisplayState::DarkConfirmed,
                InstrumentDisplayState::BlankedConfirmed,
            ),
        )
        .is_ok()
    );
    let blocked = recording_display_gate(
        true,
        &update(
            InstrumentDisplayState::DarkConfirmed,
            InstrumentDisplayState::Unknown,
        ),
    )
    .expect_err("scope not blanked must block recording");
    assert_eq!(
        blocked,
        "The oscilloscope display has not been verified dark or blanked. Start recording again so Capture can darken it, confirm it, and retry."
    );
    let unreachable = recording_display_gate(
        true,
        &update(
            InstrumentDisplayState::Unreachable,
            InstrumentDisplayState::Unknown,
        ),
    )
    .expect_err("absent instruments must be reported clearly");
    assert!(
        unreachable.contains("waveform generator was not found on USB"),
        "{unreachable}"
    );
    assert!(unreachable.contains("Recheck USB"), "{unreachable}");
    let failed = recording_display_gate(
        true,
        &update(
            InstrumentDisplayState::Failed {
                message: "output changed".to_owned(),
            },
            InstrumentDisplayState::BlankedConfirmed,
        ),
    )
    .expect_err("wavegen failure must block recording");
    assert!(
        failed.contains("waveform generator display could not be darkened"),
        "{failed}"
    );
    assert!(!failed.contains("output changed"), "{failed}");
    let mut dark = update(
        InstrumentDisplayState::DarkConfirmed,
        InstrumentDisplayState::BlankedConfirmed,
    );
    assert!(recording_display_gate_for_generation(true, 4, &dark).is_err());
    dark.display_generation = 4;
    assert!(recording_display_gate_for_generation(true, 4, &dark).is_ok());
}

#[test]
fn scope_restore_without_capture_writes_nothing() {
    let mut link = scope_link("1", "0.2", "75", "1");
    let mut captured = CapturedDisplaySettings::default();
    let outcome = apply_scope_displays(&mut link, true, &mut captured);
    assert_eq!(outcome.display, InstrumentDisplayState::Unknown);
    assert!(link.written.is_empty(), "{:?}", link.written);
}

#[test]
fn scope_restore_returns_ch4_to_previously_off_state() {
    let mut off_link = FakeLink::new(vec![
        (
            "*IDN?",
            vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"],
        ),
        (":CHANnel4:DISPlay?", vec!["0", "0"]),
        (":CHANnel4:SCALe?", vec!["0.2", "0.2"]),
        (":CHANnel4:COUPling?", vec!["DC", "DC"]),
        (":TIMebase:SCALe?", vec!["0.5", "0.5"]),
        (":DISPlay:INTensity:WAVeform?", vec!["75", "0"]),
        (":DISPlay:LABel?", vec!["1", "0"]),
    ]);
    let mut captured = CapturedDisplaySettings::default();
    let off = apply_scope_displays(&mut off_link, false, &mut captured);
    assert_eq!(off.display, InstrumentDisplayState::BlankedConfirmed);
    assert_eq!(captured.scope_ch4_display_on, Some(false));

    let mut on_link = FakeLink::new(vec![
        (
            "*IDN?",
            vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"],
        ),
        (":CHANnel4:DISPlay?", vec!["0", "0"]),
        (":CHANnel4:SCALe?", vec!["0.2", "0.2"]),
        (":CHANnel4:COUPling?", vec!["DC", "DC"]),
        (":TIMebase:SCALe?", vec!["0.5", "0.5"]),
        (":DISPlay:INTensity:WAVeform?", vec!["0", "75"]),
        (":DISPlay:LABel?", vec!["0", "1"]),
    ]);
    let on = apply_scope_displays(&mut on_link, true, &mut captured);
    assert_eq!(on.display, InstrumentDisplayState::Unknown);
    assert_eq!(
        on_link.written,
        vec![
            ":DISPlay:INTensity:WAVeform 75".to_string(),
            ":DISPlay:LABel ON".to_string(),
            ":CHANnel4:DISPlay OFF".to_string(),
        ]
    );
    assert_eq!(captured.scope_waveform_intensity, None);
    assert_eq!(captured.scope_labels_on, None);
    assert_eq!(captured.scope_ch4_display_on, None);
}

#[test]
fn scope_repeated_off_keeps_first_captured_originals() {
    let mut link = FakeLink::new(vec![
        (
            "*IDN?",
            vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"],
        ),
        (":CHANnel4:DISPlay?", vec!["0", "0"]),
        (":CHANnel4:SCALe?", vec!["0.2", "0.2"]),
        (":CHANnel4:COUPling?", vec!["DC", "DC"]),
        (":TIMebase:SCALe?", vec!["0.5", "0.5"]),
        (":DISPlay:INTensity:WAVeform?", vec!["0", "0"]),
        (":DISPlay:LABel?", vec!["0", "0"]),
    ]);
    let mut captured = CapturedDisplaySettings {
        scope_waveform_intensity: Some(75),
        scope_labels_on: Some(true),
        scope_ch4_display_on: Some(true),
        ..CapturedDisplaySettings::default()
    };
    let outcome = apply_scope_displays(&mut link, false, &mut captured);
    assert_eq!(outcome.display, InstrumentDisplayState::BlankedConfirmed);
    assert_eq!(captured.scope_waveform_intensity, Some(75));
    assert_eq!(captured.scope_labels_on, Some(true));
    assert_eq!(captured.scope_ch4_display_on, Some(true));
}

struct FakeBulkTransport {
    written: Arc<Mutex<Vec<Vec<u8>>>>,
    read_chunks: VecDeque<Vec<u8>>,
}

impl BulkTransport for FakeBulkTransport {
    fn write_bulk(&mut self, _endpoint: u8, data: &[u8]) -> Result<usize, InstrumentError> {
        self.written
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(data.to_vec());
        Ok(data.len())
    }

    fn read_bulk(&mut self, _endpoint: u8, buffer: &mut [u8]) -> Result<usize, InstrumentError> {
        let chunk = self
            .read_chunks
            .pop_front()
            .ok_or_else(|| InstrumentError::BulkIn {
                context: "fake bulk transport read failed".to_owned(),
                source: "fake bulk transport has no scripted read chunk".to_owned(),
            })?;
        if chunk.len() > buffer.len() {
            return Err(InstrumentError::BulkIn {
                context: "fake bulk transport read failed".to_owned(),
                source: format!(
                    "fake bulk read chunk {} exceeds buffer {}",
                    chunk.len(),
                    buffer.len()
                ),
            });
        }
        buffer[..chunk.len()].copy_from_slice(&chunk);
        Ok(chunk.len())
    }
}

fn fake_usbtmc_link(read_chunks: Vec<Vec<u8>>) -> (UsbtmcLink, Arc<Mutex<Vec<Vec<u8>>>>) {
    let written = Arc::new(Mutex::new(Vec::new()));
    let link = UsbtmcLink::from_parts(
        Box::new(FakeBulkTransport {
            written: Arc::clone(&written),
            read_chunks: read_chunks.into(),
        }),
        0x81,
        0x02,
    );
    (link, written)
}

fn dev_dep_msg_in_segment(b_tag: u8, payload: &[u8], eom: bool) -> Vec<u8> {
    build_bulk_out_packet(
        USBTMC_MSG_IN,
        b_tag,
        payload.len() as u32,
        u8::from(eom),
        0,
        payload,
    )
}

fn captured_written(written: &Arc<Mutex<Vec<Vec<u8>>>>) -> Vec<Vec<u8>> {
    written
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

#[test]
fn usbtmc_query_writes_lf_terminated_command_and_segment_request() {
    let (mut link, written) = fake_usbtmc_link(vec![dev_dep_msg_in_segment(
        2,
        b"Keysight Technologies,33521A,MY50002254,1.0\n",
        true,
    )]);
    let response = link.query("*IDN?").expect("identity response");
    assert_eq!(response, "Keysight Technologies,33521A,MY50002254,1.0");
    assert_eq!(
        captured_written(&written),
        vec![
            vec![
                1, 1, 254, 0, 6, 0, 0, 0, 1, 0, 0, 0, b'*', b'I', b'D', b'N', b'?', b'\n', 0, 0,
            ],
            vec![2, 2, 253, 0, 0, 16, 0, 0, 0, 0, 0, 0],
        ]
    );
}

#[test]
fn usbtmc_write_writes_lf_terminated_command_once() {
    let (mut link, written) = fake_usbtmc_link(vec![]);
    link.write("DISPlay OFF").expect("display command");
    assert_eq!(
        captured_written(&written),
        vec![vec![
            1, 1, 254, 0, 12, 0, 0, 0, 1, 0, 0, 0, b'D', b'I', b'S', b'P', b'l', b'a', b'y', b' ',
            b'O', b'F', b'F', b'\n',
        ]]
    );

    let (mut terminated_link, terminated_written) = fake_usbtmc_link(vec![]);
    terminated_link
        .write("DISPlay OFF\n")
        .expect("display command");
    assert_eq!(
        captured_written(&terminated_written),
        vec![vec![
            1, 1, 254, 0, 12, 0, 0, 0, 1, 0, 0, 0, b'D', b'I', b'S', b'P', b'l', b'a', b'y', b' ',
            b'O', b'F', b'F', b'\n',
        ]]
    );
}

#[test]
fn usbtmc_read_reassembles_segments_with_per_request_headers() {
    let (mut link, written) = fake_usbtmc_link(vec![
        dev_dep_msg_in_segment(2, b"Keysight Technologies,335", false),
        dev_dep_msg_in_segment(3, b"21A,MY50002254,1.0\n", true),
    ]);
    let response = link.query("*IDN?").expect("identity response");
    assert_eq!(response, "Keysight Technologies,33521A,MY50002254,1.0");
    let written = captured_written(&written);
    assert_eq!(written.len(), 3);
    assert_eq!(written[1], vec![2, 2, 253, 0, 0, 16, 0, 0, 0, 0, 0, 0]);
    assert_eq!(written[2], vec![2, 3, 252, 0, 0, 16, 0, 0, 0, 0, 0, 0]);
}

#[test]
fn usbtmc_read_reassembles_headerless_continuations_within_segment() {
    let payload = b"Keysight Technologies,33521A,MY50002254,1.0\n";
    let mut first = vec![USBTMC_MSG_IN, 2, 253, 0];
    first.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    first.extend_from_slice(&[1, 0, 0, 0]);
    first.extend_from_slice(&payload[..10]);
    let (mut link, _written) = fake_usbtmc_link(vec![first, payload[10..].to_vec()]);
    let response = link.query("*IDN?").expect("identity response");
    assert_eq!(response, "Keysight Technologies,33521A,MY50002254,1.0");
}

#[test]
fn usbtmc_read_tolerates_btag_mismatch_when_framing_is_coherent() {
    let (mut link, _written) = fake_usbtmc_link(vec![dev_dep_msg_in_segment(200, b"1\n", true)]);
    let response = link.query("DISPlay?").expect("display response");
    assert_eq!(response, "1");
}

#[test]
fn usbtmc_read_rejects_wrong_message_id() {
    let mut segment = dev_dep_msg_in_segment(2, b"1\n", true);
    segment[0] = 9;
    let (mut link, _written) = fake_usbtmc_link(vec![segment]);
    let error = link.query("DISPlay?").expect_err("wrong message id");
    assert_eq!(
        error,
        InstrumentError::MessageIdMismatch {
            got: 9,
            expected: 2
        }
    );
    assert!(error.to_string().contains("message id mismatch"), "{error}");
}

#[test]
fn usbtmc_read_rejects_segment_exceeding_requested_size() {
    let segment = build_bulk_out_packet(USBTMC_MSG_IN, 2, 4097, 1, 0, b"x");
    let (mut link, _written) = fake_usbtmc_link(vec![segment]);
    let error = link.query("*IDN?").expect_err("oversized segment");
    assert_eq!(
        error,
        InstrumentError::SegmentExceedsRequest {
            declared: 4097,
            requested: 4096
        }
    );
    assert!(
        error.to_string().contains("exceeds requested size"),
        "{error}"
    );
}

#[test]
fn usbtmc_read_rejects_zero_progress_segment_without_eom() {
    let (mut link, _written) = fake_usbtmc_link(vec![dev_dep_msg_in_segment(2, b"", false)]);
    let error = link.query("*IDN?").expect_err("zero progress segment");
    assert_eq!(error, InstrumentError::ZeroProgressNoEom);
    assert!(error.to_string().contains("no progress"), "{error}");
}

#[test]
fn start_publishes_unreachable_without_waiting_for_discovery() {
    let (mut instruments, _updates) = BenchInstruments::start();
    let state = instruments.state();
    assert_eq!(state.wavegen_display, InstrumentDisplayState::Unreachable);
    assert_eq!(state.scope_display, InstrumentDisplayState::Unreachable);
    instruments.shutdown();
}

#[test]
fn instrument_error_display_preserves_context_source_and_bounds() {
    let bulk_out = InstrumentError::BulkOut {
        context: "bulk-out context marker".to_owned(),
        source: "bulk-out source marker".to_owned(),
    };
    let text = bulk_out.to_string();
    assert!(text.contains("bulk-out context marker"), "{text}");
    assert!(text.contains("bulk-out source marker"), "{text}");
    let bulk_in = InstrumentError::BulkIn {
        context: "bulk-in context marker".to_owned(),
        source: "bulk-in source marker".to_owned(),
    };
    let text = bulk_in.to_string();
    assert!(text.contains("bulk-in context marker"), "{text}");
    assert!(text.contains("bulk-in source marker"), "{text}");
    let invalid = InstrumentError::InvalidResponse {
        context: "invalid context marker".to_owned(),
        source: "invalid source marker".to_owned(),
    };
    let text = invalid.to_string();
    assert!(text.contains("invalid context marker"), "{text}");
    assert!(text.contains("invalid source marker"), "{text}");
    let mismatch = InstrumentError::MessageIdMismatch {
        got: 9,
        expected: 2,
    }
    .to_string();
    assert!(
        mismatch.contains('9') && mismatch.contains('2'),
        "{mismatch}"
    );
    let short = InstrumentError::HeaderTooShort { got: 5 }.to_string();
    assert!(short.contains('5'), "{short}");
    let response = InstrumentError::ResponseTooLarge {
        declared: 20000,
        max: 16384,
    }
    .to_string();
    assert!(
        response.contains("20000") && response.contains("16384"),
        "{response}"
    );
    let accumulated = InstrumentError::AccumulatedResponseTooLarge {
        declared: 16384,
        max: 16384,
    }
    .to_string();
    assert!(accumulated.contains("16384"), "{accumulated}");
    let segment = InstrumentError::SegmentExceedsRequest {
        declared: 4097,
        requested: 4096,
    }
    .to_string();
    assert!(
        segment.contains("4097") && segment.contains("4096"),
        "{segment}"
    );
    let preset = InstrumentError::InvalidPreset {
        message: "preset detail marker".to_owned(),
    }
    .to_string();
    assert!(preset.contains("preset detail marker"), "{preset}");
    let worker = InstrumentError::WorkerUnavailable {
        message: "worker detail marker".to_owned(),
    }
    .to_string();
    assert!(worker.contains("worker detail marker"), "{worker}");
    for error in [
        InstrumentError::EmptyCommand,
        InstrumentError::ZeroProgressOut,
        InstrumentError::ZeroProgressIn,
        InstrumentError::ZeroProgressInSegment,
        InstrumentError::ZeroProgressNoEom,
    ] {
        assert!(!error.to_string().is_empty());
    }
}

#[test]
fn discovery_failure_display_preserves_identity_and_source_details() {
    let enumerate = DiscoveryFailure::EnumerateFailed {
        error: "enumeration marker".to_owned().into(),
    };
    let text = enumerate.to_string();
    assert!(text.contains("enumeration marker"), "{text}");
    let open = DiscoveryFailure::OpenFailed {
        bus: 7,
        address: 9,
        error: "open marker".to_owned().into(),
    };
    let text = open.to_string();
    assert!(
        text.contains('7') && text.contains('9') && text.contains("open marker"),
        "{text}"
    );
    let endpoints = DiscoveryFailure::NoUsbtmcEndpoints { bus: 7, address: 9 };
    let text = endpoints.to_string();
    assert!(text.contains('7') && text.contains('9'), "{text}");
    let claim = DiscoveryFailure::ClaimFailed {
        bus: 3,
        address: 4,
        interface: 2,
        error: "claim marker".to_owned().into(),
    };
    let text = claim.to_string();
    assert!(
        text.contains('3')
            && text.contains('4')
            && text.contains('2')
            && text.contains("claim marker"),
        "{text}"
    );
    let identify = DiscoveryFailure::IdentifyQueryFailed {
        bus: 5,
        address: 6,
        error: "identify marker".to_owned().into(),
    };
    let text = identify.to_string();
    assert!(
        text.contains('5') && text.contains('6') && text.contains("identify marker"),
        "{text}"
    );
    let mismatch = DiscoveryFailure::IdentityMismatch {
        bus: 11,
        address: 12,
        expected: "expected-marker".to_owned(),
        got: "other-marker".to_owned(),
    };
    let text = mismatch.to_string();
    assert!(
        text.contains("expected-marker") && text.contains("other-marker"),
        "{text}"
    );
    let descriptor = DiscoveryFailure::DescriptorFailed {
        bus: 8,
        address: 10,
        error: "descriptor marker".to_owned().into(),
    };
    let text = descriptor.to_string();
    assert!(text.contains("descriptor marker"), "{text}");
    let wrapped = InstrumentError::Discovery(endpoints.clone());
    assert_eq!(wrapped.to_string(), endpoints.to_string());
    let preserved_source =
        std::error::Error::source(&claim).expect("claim failure preserves its source");
    assert_eq!(preserved_source.to_string(), "claim marker");
    let wrapped_source =
        std::error::Error::source(&wrapped).expect("wrapped discovery failure preserves source");
    assert_eq!(wrapped_source.to_string(), endpoints.to_string());
}

#[test]
fn discovery_display_distinguishes_absent_from_present_but_failing() {
    assert_eq!(
        discovery_display_for_missing(InstrumentKind::WaveformGenerator, true, 0, None, &[]),
        InstrumentDisplayState::Unreachable
    );
    assert_eq!(
        discovery_display_for_missing(InstrumentKind::WaveformGenerator, false, 4, None, &[]),
        InstrumentDisplayState::Unreachable
    );
    let failures = vec![DiscoveryFailure::ClaimFailed {
        bus: 1,
        address: 3,
        interface: 0,
        error: "Entity not found".to_owned().into(),
    }];
    assert_eq!(
            discovery_display_for_missing(
                InstrumentKind::WaveformGenerator,
                true,
                1,
                None,
                &failures,
            ),
            InstrumentDisplayState::Failed {
                message: "The waveform generator USB interface is busy. Close other software using the waveform generator, reconnect its USB cable, then choose Recheck USB.".to_owned(),
            }
        );
    let enumeration = DiscoveryFailure::EnumerateFailed {
        error: "boom".to_owned().into(),
    };
    assert_eq!(
            discovery_display_for_missing(
                InstrumentKind::Oscilloscope,
                true,
                0,
                Some(&enumeration),
                &[],
            ),
            InstrumentDisplayState::Failed {
                message: "The oscilloscope could not be detected on USB. Check that the USB hub is connected and powered, then choose Recheck USB."
                    .to_owned(),
            }
        );
    assert_eq!(
            discovery_display_for_missing(InstrumentKind::Oscilloscope, true, 1, None, &[]),
            InstrumentDisplayState::Failed {
                message: "The oscilloscope on USB was not recognised. Check that the connected Keysight DSO-X 2024A has serial number MY51290250 and is powered, then choose Recheck USB."
                    .to_owned(),
            }
        );
}

#[test]
fn discovery_attribution_keeps_keyed_wavegen_failure_off_scope() {
    let claim_failure = DiscoveryFailure::ClaimFailed {
        bus: 1,
        address: 3,
        interface: 0,
        error: "Entity not found".to_owned().into(),
    };
    let (wavegen_failures, scope_failures) = resolve_discovery_attribution(
        false,
        true,
        vec![claim_failure.clone()],
        Vec::new(),
        Vec::new(),
    );
    assert_eq!(wavegen_failures, vec![claim_failure]);
    assert!(scope_failures.is_empty());
    assert_eq!(
            discovery_display_for_missing(
                InstrumentKind::WaveformGenerator,
                true,
                1,
                None,
                &wavegen_failures,
            ),
            InstrumentDisplayState::Failed {
                message: "The waveform generator USB interface is busy. Close other software using the waveform generator, reconnect its USB cable, then choose Recheck USB.".to_owned(),
            }
        );
    assert_eq!(
        discovery_display_for_missing(InstrumentKind::Oscilloscope, true, 0, None, &scope_failures,),
        InstrumentDisplayState::Unreachable
    );
}

#[test]
fn discovery_attribution_surfaces_unattributed_failures_to_missing_instruments() {
    let claim_failure = DiscoveryFailure::ClaimFailed {
        bus: 1,
        address: 7,
        interface: 0,
        error: "Entity not found".to_owned().into(),
    };
    let (wavegen_failures, scope_failures) = resolve_discovery_attribution(
        false,
        true,
        Vec::new(),
        Vec::new(),
        vec![claim_failure.clone()],
    );
    assert!(wavegen_failures.is_empty());
    assert_eq!(scope_failures, vec![claim_failure.clone()]);
    let (wavegen_failures, scope_failures) = resolve_discovery_attribution(
        true,
        true,
        Vec::new(),
        Vec::new(),
        vec![claim_failure.clone()],
    );
    assert_eq!(wavegen_failures, vec![claim_failure.clone()]);
    assert_eq!(scope_failures, vec![claim_failure]);
    let mismatch = DiscoveryFailure::IdentityMismatch {
        bus: 1,
        address: 9,
        expected: "33521A MY50002254 or DSO-X 2024A MY51290250".to_owned(),
        got: "other".to_owned(),
    };
    let (wavegen_failures, scope_failures) =
        resolve_discovery_attribution(true, false, Vec::new(), Vec::new(), vec![mismatch.clone()]);
    assert!(scope_failures.is_empty());
    assert_eq!(wavegen_failures, vec![mismatch]);
}

#[derive(Clone)]
enum FakeUsbOutcome {
    Link { idn: String },
    QueryFailed,
    OpenFailed(DiscoveryFailure),
}

struct FakeUsbLink {
    idn: String,
    query_fails: bool,
}

impl InstrumentLink for FakeUsbLink {
    fn query(&mut self, command: &str) -> Result<String, InstrumentError> {
        if self.query_fails {
            return Err(InstrumentError::BulkIn {
                context: "fake USB identification query failed".to_owned(),
                source: "injected query failure".to_owned(),
            });
        }
        if command == "*IDN?" {
            Ok(self.idn.clone())
        } else {
            Err(InstrumentError::BulkIn {
                context: "fake USB link query failed".to_owned(),
                source: format!("no scripted response for {command}"),
            })
        }
    }

    fn write(&mut self, _command: &str) -> Result<(), InstrumentError> {
        Ok(())
    }
}

struct FakeBenchUsb {
    enumerations: VecDeque<Vec<UsbDiscoveryEntry>>,
    outcomes: Vec<(DiscoveredDeviceKey, FakeUsbOutcome)>,
    opened: Vec<DiscoveredDeviceKey>,
}

impl FakeBenchUsb {
    fn new(
        enumerations: Vec<Vec<UsbDiscoveryEntry>>,
        outcomes: Vec<(DiscoveredDeviceKey, FakeUsbOutcome)>,
    ) -> Self {
        Self {
            enumerations: enumerations.into(),
            outcomes,
            opened: Vec::new(),
        }
    }
}

impl BenchUsbBackend for FakeBenchUsb {
    fn enumerate(&mut self) -> Result<Vec<UsbDiscoveryEntry>, DiscoveryFailure> {
        Ok(self.enumerations.pop_front().unwrap_or_default())
    }

    fn open_link(
        &mut self,
        device: &UsbDeviceDescriptor,
    ) -> Result<Box<dyn InstrumentLink>, DiscoveryFailure> {
        self.opened.push(device.key);
        let Some((_, outcome)) = self.outcomes.iter().find(|(key, _)| *key == device.key) else {
            return Err(DiscoveryFailure::OpenFailed {
                bus: device.key.bus_number,
                address: device.key.address,
                error: "fake device has no scripted outcome".to_owned().into(),
            });
        };
        match outcome {
            FakeUsbOutcome::OpenFailed(failure) => Err(failure.clone()),
            FakeUsbOutcome::QueryFailed => Ok(Box::new(FakeUsbLink {
                idn: String::new(),
                query_fails: true,
            })),
            FakeUsbOutcome::Link { idn } => Ok(Box::new(FakeUsbLink {
                idn: idn.clone(),
                query_fails: false,
            })),
        }
    }
}

fn empty_worker_instrument() -> WorkerInstrument {
    WorkerInstrument::disconnected()
}

fn usb_key(bus: u8, address: u8) -> DiscoveredDeviceKey {
    DiscoveredDeviceKey {
        bus_number: bus,
        address,
    }
}

fn usb_device_entry(bus: u8, address: u8, vendor_id: u16) -> UsbDiscoveryEntry {
    UsbDiscoveryEntry::Device(UsbDeviceDescriptor {
        key: usb_key(bus, address),
        vendor_id,
        product_id: 0,
    })
}

const FAKE_WAVEGEN_IDN: &str = "Keysight Technologies,33521A,MY50002254,1.0";
const FAKE_SCOPE_IDN: &str = "Keysight Technologies,DSO-X 2024A,MY51290250,1.0";

fn fake_link_identifies(instrument: &mut WorkerInstrument) -> bool {
    instrument
        .link_mut()
        .and_then(|link| link.query("*IDN?").ok())
        .is_some()
}

#[test]
fn discovery_is_topology_independent_for_direct_and_nested_hub_devices() {
    let direct_wavegen = usb_key(1, 4);
    let direct_scope = usb_key(1, 5);
    let mut direct_backend = FakeBenchUsb::new(
        vec![vec![
            usb_device_entry(1, 4, KEYSIGHT_USB_VID),
            usb_device_entry(1, 5, KEYSIGHT_USB_VID),
        ]],
        vec![
            (
                direct_wavegen,
                FakeUsbOutcome::Link {
                    idn: FAKE_WAVEGEN_IDN.to_owned(),
                },
            ),
            (
                direct_scope,
                FakeUsbOutcome::Link {
                    idn: FAKE_SCOPE_IDN.to_owned(),
                },
            ),
        ],
    );
    let mut direct_wavegen_worker = empty_worker_instrument();
    let mut direct_scope_worker = empty_worker_instrument();
    let direct_displays = discover_bench_links(
        &mut direct_backend,
        &mut direct_wavegen_worker,
        &mut direct_scope_worker,
        BenchInstrumentTargets::Both,
    );
    assert_eq!(direct_wavegen_worker.device_key(), Some(direct_wavegen));
    assert_eq!(direct_scope_worker.device_key(), Some(direct_scope));
    assert!(fake_link_identifies(&mut direct_wavegen_worker));
    assert!(fake_link_identifies(&mut direct_scope_worker));
    assert_eq!(direct_displays.wavegen, InstrumentDisplayState::Unknown);
    assert_eq!(direct_displays.scope, InstrumentDisplayState::Unknown);

    let nested_wavegen = usb_key(3, 11);
    let nested_scope = usb_key(3, 12);
    let mut nested_backend = FakeBenchUsb::new(
        vec![vec![
            usb_device_entry(3, 1, 0x2109),
            usb_device_entry(3, 2, 0x05e3),
            usb_device_entry(3, 3, 0x05e3),
            usb_device_entry(3, 12, KEYSIGHT_USB_VID),
            usb_device_entry(3, 11, KEYSIGHT_USB_VID),
        ]],
        vec![
            (
                nested_wavegen,
                FakeUsbOutcome::Link {
                    idn: FAKE_WAVEGEN_IDN.to_owned(),
                },
            ),
            (
                nested_scope,
                FakeUsbOutcome::Link {
                    idn: FAKE_SCOPE_IDN.to_owned(),
                },
            ),
        ],
    );
    let mut nested_wavegen_worker = empty_worker_instrument();
    let mut nested_scope_worker = empty_worker_instrument();
    let nested_displays = discover_bench_links(
        &mut nested_backend,
        &mut nested_wavegen_worker,
        &mut nested_scope_worker,
        BenchInstrumentTargets::Both,
    );
    assert_eq!(nested_wavegen_worker.device_key(), Some(nested_wavegen));
    assert_eq!(nested_scope_worker.device_key(), Some(nested_scope));
    assert!(fake_link_identifies(&mut nested_wavegen_worker));
    assert!(fake_link_identifies(&mut nested_scope_worker));
    assert_eq!(nested_displays.wavegen, InstrumentDisplayState::Unknown);
    assert_eq!(nested_displays.scope, InstrumentDisplayState::Unknown);
    assert_eq!(nested_backend.opened, vec![nested_scope, nested_wavegen]);
}

#[test]
fn discovery_rediscovers_after_hub_reenumeration_changes_bus_address() {
    let old_wavegen = usb_key(2, 6);
    let old_scope = usb_key(2, 7);
    let new_wavegen = usb_key(4, 21);
    let new_scope = usb_key(4, 22);
    let mut backend = FakeBenchUsb::new(
        vec![
            vec![
                usb_device_entry(2, 6, KEYSIGHT_USB_VID),
                usb_device_entry(2, 7, KEYSIGHT_USB_VID),
            ],
            vec![
                usb_device_entry(4, 22, KEYSIGHT_USB_VID),
                usb_device_entry(4, 21, KEYSIGHT_USB_VID),
            ],
        ],
        vec![
            (
                old_wavegen,
                FakeUsbOutcome::Link {
                    idn: FAKE_WAVEGEN_IDN.to_owned(),
                },
            ),
            (
                old_scope,
                FakeUsbOutcome::Link {
                    idn: FAKE_SCOPE_IDN.to_owned(),
                },
            ),
            (
                new_wavegen,
                FakeUsbOutcome::Link {
                    idn: FAKE_WAVEGEN_IDN.to_owned(),
                },
            ),
            (
                new_scope,
                FakeUsbOutcome::Link {
                    idn: FAKE_SCOPE_IDN.to_owned(),
                },
            ),
        ],
    );
    let mut wavegen = empty_worker_instrument();
    let mut scope = empty_worker_instrument();
    let first = discover_bench_links(
        &mut backend,
        &mut wavegen,
        &mut scope,
        BenchInstrumentTargets::Both,
    );
    assert_eq!(first.wavegen, InstrumentDisplayState::Unknown);
    assert_eq!(wavegen.device_key(), Some(old_wavegen));
    assert_eq!(scope.device_key(), Some(old_scope));
    wavegen.drop_link_after_failed_setup(
        &InstrumentSetupState::Failed {
            message: "transfer failed after hub reset".to_owned(),
            technical_detail: String::new(),
        },
        &None,
    );
    scope.drop_link_after_failed_setup(
        &InstrumentSetupState::Failed {
            message: "transfer failed after hub reset".to_owned(),
            technical_detail: String::new(),
        },
        &None,
    );
    assert!(!wavegen.present());
    assert!(wavegen.device_key().is_none());
    assert!(!scope.present());
    assert!(scope.device_key().is_none());
    let second = discover_bench_links(
        &mut backend,
        &mut wavegen,
        &mut scope,
        BenchInstrumentTargets::Both,
    );
    assert_eq!(second.wavegen, InstrumentDisplayState::Unknown);
    assert_eq!(wavegen.device_key(), Some(new_wavegen));
    assert_eq!(scope.device_key(), Some(new_scope));
    assert!(fake_link_identifies(&mut wavegen));
    assert!(fake_link_identifies(&mut scope));
}

#[test]
fn discovery_assigns_slots_by_identity_across_order_and_address() {
    let scope_key = usb_key(1, 2);
    let wavegen_key = usb_key(1, 9);
    let mut backend = FakeBenchUsb::new(
        vec![vec![
            usb_device_entry(1, 2, KEYSIGHT_USB_VID),
            usb_device_entry(1, 9, KEYSIGHT_USB_VID),
        ]],
        vec![
            (
                scope_key,
                FakeUsbOutcome::Link {
                    idn: FAKE_SCOPE_IDN.to_owned(),
                },
            ),
            (
                wavegen_key,
                FakeUsbOutcome::Link {
                    idn: FAKE_WAVEGEN_IDN.to_owned(),
                },
            ),
        ],
    );
    let mut wavegen = empty_worker_instrument();
    let mut scope = empty_worker_instrument();
    let displays = discover_bench_links(
        &mut backend,
        &mut wavegen,
        &mut scope,
        BenchInstrumentTargets::Both,
    );
    assert_eq!(displays.wavegen, InstrumentDisplayState::Unknown);
    assert_eq!(displays.scope, InstrumentDisplayState::Unknown);
    assert_eq!(wavegen.device_key(), Some(wavegen_key));
    assert_eq!(scope.device_key(), Some(scope_key));
    assert_eq!(
        wavegen.link_mut().unwrap().query("*IDN?").unwrap(),
        FAKE_WAVEGEN_IDN
    );
    assert_eq!(
        scope.link_mut().unwrap().query("*IDN?").unwrap(),
        FAKE_SCOPE_IDN
    );
}

#[test]
fn discovery_ignores_hub_and_dock_devices_without_keysight_vid() {
    let wavegen_key = usb_key(1, 8);
    let scope_key = usb_key(1, 9);
    let mut backend = FakeBenchUsb::new(
        vec![vec![
            usb_device_entry(1, 1, 0x2109),
            usb_device_entry(1, 2, 0x05e3),
            usb_device_entry(1, 3, 0x05e3),
            usb_device_entry(1, 8, KEYSIGHT_USB_VID),
            usb_device_entry(1, 9, KEYSIGHT_USB_VID),
        ]],
        vec![
            (
                wavegen_key,
                FakeUsbOutcome::Link {
                    idn: FAKE_WAVEGEN_IDN.to_owned(),
                },
            ),
            (
                scope_key,
                FakeUsbOutcome::Link {
                    idn: FAKE_SCOPE_IDN.to_owned(),
                },
            ),
        ],
    );
    let mut wavegen = empty_worker_instrument();
    let mut scope = empty_worker_instrument();
    let displays = discover_bench_links(
        &mut backend,
        &mut wavegen,
        &mut scope,
        BenchInstrumentTargets::Both,
    );
    assert_eq!(displays.wavegen, InstrumentDisplayState::Unknown);
    assert_eq!(displays.scope, InstrumentDisplayState::Unknown);
    assert_eq!(backend.opened, vec![wavegen_key, scope_key]);
}

#[test]
fn discovery_failure_on_one_hub_branch_does_not_hide_another_device() {
    let failed_wavegen = usb_key(1, 10);
    let scope_key = usb_key(1, 11);
    let open_failure = DiscoveryFailure::ClaimFailed {
        bus: 1,
        address: 10,
        interface: 0,
        error: "Resource busy".to_owned().into(),
    };
    let mut backend = FakeBenchUsb::new(
        vec![vec![
            usb_device_entry(1, 2, 0x05e3),
            usb_device_entry(1, 10, KEYSIGHT_USB_VID),
            usb_device_entry(1, 11, KEYSIGHT_USB_VID),
        ]],
        vec![
            (
                failed_wavegen,
                FakeUsbOutcome::OpenFailed(open_failure.clone()),
            ),
            (
                scope_key,
                FakeUsbOutcome::Link {
                    idn: FAKE_SCOPE_IDN.to_owned(),
                },
            ),
        ],
    );
    let mut wavegen = empty_worker_instrument();
    let mut scope = empty_worker_instrument();
    let displays = discover_bench_links(
        &mut backend,
        &mut wavegen,
        &mut scope,
        BenchInstrumentTargets::Both,
    );
    assert!(!wavegen.present());
    assert_eq!(scope.device_key(), Some(scope_key));
    assert!(fake_link_identifies(&mut scope));
    assert_eq!(
            displays.wavegen,
            InstrumentDisplayState::Failed {
                message: "The waveform generator USB interface is busy. Close other software using the waveform generator, reconnect its USB cable, then choose Recheck USB."
                    .to_owned(),
            }
        );
    assert_eq!(displays.scope, InstrumentDisplayState::Unknown);
}

#[test]
fn discovery_descriptor_query_and_identity_failures_remain_typed_and_bounded() {
    let scope_key = usb_key(1, 20);
    let failed_key = usb_key(1, 19);
    let long_error = "x".repeat(900);
    let mut descriptor_backend = FakeBenchUsb::new(
        vec![vec![
            UsbDiscoveryEntry::DescriptorFailed {
                key: failed_key,
                error: long_error,
            },
            usb_device_entry(1, 20, KEYSIGHT_USB_VID),
        ]],
        vec![(
            scope_key,
            FakeUsbOutcome::Link {
                idn: FAKE_SCOPE_IDN.to_owned(),
            },
        )],
    );
    let mut wavegen = empty_worker_instrument();
    let mut scope = empty_worker_instrument();
    let displays = discover_bench_links(
        &mut descriptor_backend,
        &mut wavegen,
        &mut scope,
        BenchInstrumentTargets::Both,
    );
    match displays.wavegen {
        InstrumentDisplayState::Failed { message } => {
            assert!(
                message.starts_with("The waveform generator could not be opened on USB."),
                "{message}"
            );
            assert!(!message.contains("Reading USB descriptor"), "{message}");
            assert!(message.chars().count() < 512, "{message}");
        }
        other => panic!("expected bounded discovery failure, got {other:?}"),
    }
    assert_eq!(scope.device_key(), Some(scope_key));
    assert_eq!(displays.scope, InstrumentDisplayState::Unknown);

    let mut query_backend = FakeBenchUsb::new(
        vec![vec![
            usb_device_entry(1, 30, KEYSIGHT_USB_VID),
            usb_device_entry(1, 31, KEYSIGHT_USB_VID),
        ]],
        vec![
            (usb_key(1, 30), FakeUsbOutcome::QueryFailed),
            (
                usb_key(1, 31),
                FakeUsbOutcome::Link {
                    idn: FAKE_SCOPE_IDN.to_owned(),
                },
            ),
        ],
    );
    let mut wavegen = empty_worker_instrument();
    let mut scope = empty_worker_instrument();
    let query_displays = discover_bench_links(
        &mut query_backend,
        &mut wavegen,
        &mut scope,
        BenchInstrumentTargets::Both,
    );
    assert!(matches!(
        query_displays.wavegen,
        InstrumentDisplayState::Failed { ref message }
            if message.contains("did not respond to identification over USB")
                && !message.contains("bus 1 address 30")
    ));
    assert_eq!(scope.device_key(), Some(usb_key(1, 31)));
    assert_eq!(query_displays.scope, InstrumentDisplayState::Unknown);

    let mut mismatch_backend = FakeBenchUsb::new(
        vec![vec![
            usb_device_entry(1, 40, KEYSIGHT_USB_VID),
            usb_device_entry(1, 41, KEYSIGHT_USB_VID),
        ]],
        vec![
            (
                usb_key(1, 40),
                FakeUsbOutcome::Link {
                    idn: "Other,Device,123,1.0".to_owned(),
                },
            ),
            (
                usb_key(1, 41),
                FakeUsbOutcome::Link {
                    idn: FAKE_SCOPE_IDN.to_owned(),
                },
            ),
        ],
    );
    let mut wavegen = empty_worker_instrument();
    let mut scope = empty_worker_instrument();
    let mismatch_displays = discover_bench_links(
        &mut mismatch_backend,
        &mut wavegen,
        &mut scope,
        BenchInstrumentTargets::Both,
    );
    assert!(matches!(
        mismatch_displays.wavegen,
        InstrumentDisplayState::Failed { ref message }
            if message.contains("does not match the expected 33521A")
                && !message.contains("bus 1 address 40")
    ));
    assert_eq!(scope.device_key(), Some(usb_key(1, 41)));

    let mut empty_backend =
        FakeBenchUsb::new(vec![vec![usb_device_entry(1, 1, 0x05e3)]], Vec::new());
    let mut wavegen = empty_worker_instrument();
    let mut scope = empty_worker_instrument();
    let absent = discover_bench_links(
        &mut empty_backend,
        &mut wavegen,
        &mut scope,
        BenchInstrumentTargets::Both,
    );
    assert_eq!(absent.wavegen, InstrumentDisplayState::Unreachable);
    assert_eq!(absent.scope, InstrumentDisplayState::Unreachable);
    assert!(empty_backend.opened.is_empty());
}

struct ResetDisplayLink {
    kind: InstrumentKind,
    offline: Option<Arc<AtomicBool>>,
    attributes: BTreeMap<String, String>,
}

impl ResetDisplayLink {
    fn new(kind: InstrumentKind, offline: Option<Arc<AtomicBool>>) -> Self {
        let mut attributes = BTreeMap::new();
        match kind {
            InstrumentKind::WaveformGenerator => {
                for (query, value) in [
                    ("*IDN?", FAKE_WAVEGEN_IDN),
                    ("FUNCtion?", "SINusoid"),
                    ("FREQuency?", "0.5"),
                    ("VOLTage?", "0.36"),
                    ("VOLTage:OFFSet?", "0.18"),
                    ("PHASe?", "0"),
                    ("OUTPut?", "0"),
                    ("OUTPut:SYNC?", "0"),
                    ("DISPlay?", "1"),
                    ("SYSTem:ERRor?", "+0,No error"),
                ] {
                    attributes.insert(query.to_owned(), value.to_owned());
                }
            }
            InstrumentKind::Oscilloscope => {
                for (query, value) in [
                    ("*IDN?", FAKE_SCOPE_IDN),
                    (":CHANnel4:DISPlay?", "1"),
                    (":CHANnel4:SCALe?", "0.2"),
                    (":CHANnel4:COUPling?", "DC"),
                    (":TIMebase:SCALe?", "0.5"),
                    (":DISPlay:INTensity:WAVeform?", "75"),
                    (":DISPlay:LABel?", "1"),
                ] {
                    attributes.insert(query.to_owned(), value.to_owned());
                }
            }
        }
        Self {
            kind,
            offline,
            attributes,
        }
    }

    fn offline(&self) -> bool {
        self.offline
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::SeqCst))
    }
}

impl InstrumentLink for ResetDisplayLink {
    fn query(&mut self, command: &str) -> Result<String, InstrumentError> {
        if self.offline() {
            return Err(InstrumentError::BulkIn {
                context: "fake reset link query failed".to_owned(),
                source: "hub reset disconnected the device".to_owned(),
            });
        }
        self.attributes
            .get(command)
            .cloned()
            .ok_or_else(|| InstrumentError::BulkIn {
                context: "fake reset link query failed".to_owned(),
                source: format!("no attribute response for {command}"),
            })
    }

    fn write(&mut self, command: &str) -> Result<(), InstrumentError> {
        if self.offline() {
            return Err(InstrumentError::BulkOut {
                context: "fake reset link write failed".to_owned(),
                source: "hub reset disconnected the device".to_owned(),
            });
        }
        match self.kind {
            InstrumentKind::WaveformGenerator => match command {
                "DISPlay OFF" => {
                    self.attributes
                        .insert("DISPlay?".to_owned(), "0".to_owned());
                }
                "DISPlay ON" => {
                    self.attributes
                        .insert("DISPlay?".to_owned(), "1".to_owned());
                }
                _ => {}
            },
            InstrumentKind::Oscilloscope => {
                if command == ":DISPlay:INTensity:WAVeform 0" {
                    self.attributes
                        .insert(":DISPlay:INTensity:WAVeform?".to_owned(), "0".to_owned());
                } else if let Some(value) = command.strip_prefix(":DISPlay:INTensity:WAVeform ") {
                    self.attributes
                        .insert(":DISPlay:INTensity:WAVeform?".to_owned(), value.to_owned());
                } else if command == ":DISPlay:LABel OFF" {
                    self.attributes
                        .insert(":DISPlay:LABel?".to_owned(), "0".to_owned());
                } else if command == ":DISPlay:LABel ON" {
                    self.attributes
                        .insert(":DISPlay:LABel?".to_owned(), "1".to_owned());
                } else if command == ":CHANnel4:DISPlay OFF" {
                    self.attributes
                        .insert(":CHANnel4:DISPlay?".to_owned(), "0".to_owned());
                } else if command == ":CHANnel4:DISPlay ON" {
                    self.attributes
                        .insert(":CHANnel4:DISPlay?".to_owned(), "1".to_owned());
                }
            }
        }
        Ok(())
    }
}

struct ResetUsbBackend {
    enumerations: VecDeque<Vec<UsbDiscoveryEntry>>,
    devices: Vec<(DiscoveredDeviceKey, InstrumentKind, Option<Arc<AtomicBool>>)>,
    opened: Arc<Mutex<Vec<DiscoveredDeviceKey>>>,
}

impl BenchUsbBackend for ResetUsbBackend {
    fn enumerate(&mut self) -> Result<Vec<UsbDiscoveryEntry>, DiscoveryFailure> {
        Ok(self.enumerations.pop_front().unwrap_or_default())
    }

    fn open_link(
        &mut self,
        device: &UsbDeviceDescriptor,
    ) -> Result<Box<dyn InstrumentLink>, DiscoveryFailure> {
        self.opened
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(device.key);
        let Some((_, kind, offline)) = self.devices.iter().find(|(key, _, _)| *key == device.key)
        else {
            return Err(DiscoveryFailure::OpenFailed {
                bus: device.key.bus_number,
                address: device.key.address,
                error: "fake reset device has no scripted identity"
                    .to_owned()
                    .into(),
            });
        };
        Ok(Box::new(ResetDisplayLink::new(*kind, offline.clone())))
    }
}

fn reset_backend(
    enumerations: Vec<Vec<UsbDiscoveryEntry>>,
    devices: Vec<(DiscoveredDeviceKey, InstrumentKind, Option<Arc<AtomicBool>>)>,
) -> (ResetUsbBackend, Arc<Mutex<Vec<DiscoveredDeviceKey>>>) {
    let opened = Arc::new(Mutex::new(Vec::new()));
    (
        ResetUsbBackend {
            enumerations: enumerations.into(),
            devices,
            opened: Arc::clone(&opened),
        },
        opened,
    )
}

#[test]
fn hub_reset_query_downgrades_cached_dark_state_until_fresh_reconfirmation() {
    let offline = Arc::new(AtomicBool::new(false));
    let old_wavegen = usb_key(1, 4);
    let old_scope = usb_key(1, 5);
    let new_wavegen = usb_key(4, 14);
    let new_scope = usb_key(4, 15);
    let (backend, opened) = reset_backend(
        vec![
            vec![
                usb_device_entry(1, 1, 0x05e3),
                usb_device_entry(1, 4, KEYSIGHT_USB_VID),
                usb_device_entry(1, 5, KEYSIGHT_USB_VID),
            ],
            vec![
                usb_device_entry(4, 1, 0x05e3),
                usb_device_entry(4, 14, KEYSIGHT_USB_VID),
                usb_device_entry(4, 15, KEYSIGHT_USB_VID),
            ],
        ],
        vec![
            (
                old_wavegen,
                InstrumentKind::WaveformGenerator,
                Some(Arc::clone(&offline)),
            ),
            (
                old_scope,
                InstrumentKind::Oscilloscope,
                Some(Arc::clone(&offline)),
            ),
            (new_wavegen, InstrumentKind::WaveformGenerator, None),
            (new_scope, InstrumentKind::Oscilloscope, None),
        ],
    );
    let (mut bench, updates) =
        BenchInstruments::start_with_links_and_backend(None, None, Box::new(backend));
    let initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(initial.wavegen_display, InstrumentDisplayState::Unreachable);
    assert_eq!(initial.scope_display, InstrumentDisplayState::Unreachable);
    bench.set_displays_off().expect("initial displays off");
    let dark = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(dark.wavegen_display, InstrumentDisplayState::DarkConfirmed);
    assert_eq!(dark.scope_display, InstrumentDisplayState::BlankedConfirmed);
    offline.store(true, Ordering::SeqCst);
    bench.query_state().expect("queue state query after reset");
    let queried = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(queried.wavegen_display, InstrumentDisplayState::Unknown);
    assert_eq!(queried.scope_display, InstrumentDisplayState::Unknown);
    let opened_keys = opened.lock().unwrap().clone();
    assert_eq!(
        opened_keys,
        vec![old_wavegen, old_scope, new_wavegen, new_scope]
    );
    bench.set_displays_off().expect("re-confirm displays off");
    let redarkened = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(
        redarkened.wavegen_display,
        InstrumentDisplayState::DarkConfirmed
    );
    assert_eq!(
        redarkened.scope_display,
        InstrumentDisplayState::BlankedConfirmed
    );
    bench.shutdown();
}

#[test]
fn hub_reset_without_rediscovered_devices_reports_unreachable_not_dark() {
    let offline = Arc::new(AtomicBool::new(false));
    let old_wavegen = usb_key(1, 4);
    let old_scope = usb_key(1, 5);
    let (backend, _opened) = reset_backend(
        vec![vec![
            usb_device_entry(1, 4, KEYSIGHT_USB_VID),
            usb_device_entry(1, 5, KEYSIGHT_USB_VID),
        ]],
        vec![
            (
                old_wavegen,
                InstrumentKind::WaveformGenerator,
                Some(Arc::clone(&offline)),
            ),
            (
                old_scope,
                InstrumentKind::Oscilloscope,
                Some(Arc::clone(&offline)),
            ),
        ],
    );
    let (mut bench, updates) =
        BenchInstruments::start_with_links_and_backend(None, None, Box::new(backend));
    let _initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    bench.set_displays_off().expect("initial displays off");
    let dark = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(dark.wavegen_display, InstrumentDisplayState::DarkConfirmed);
    assert_eq!(dark.scope_display, InstrumentDisplayState::BlankedConfirmed);
    offline.store(true, Ordering::SeqCst);
    bench
        .set_displays_off()
        .expect("retry displays off after reset");
    let lost = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(lost.wavegen_display, InstrumentDisplayState::Unreachable);
    assert_eq!(lost.scope_display, InstrumentDisplayState::Unreachable);
    bench.shutdown();
}

#[test]
fn retained_scope_link_is_never_reopened_as_wavegen_during_discovery() {
    let retained_scope_key = usb_key(1, 6);
    let wavegen_key = usb_key(1, 7);
    let mut backend = FakeBenchUsb::new(
        vec![vec![
            usb_device_entry(1, 6, KEYSIGHT_USB_VID),
            usb_device_entry(1, 7, KEYSIGHT_USB_VID),
        ]],
        vec![(
            wavegen_key,
            FakeUsbOutcome::Link {
                idn: FAKE_WAVEGEN_IDN.to_owned(),
            },
        )],
    );
    let mut wavegen = empty_worker_instrument();
    let mut scope = WorkerInstrument::connected(
        Box::new(FakeUsbLink {
            idn: FAKE_SCOPE_IDN.to_owned(),
            query_fails: false,
        }),
        Some(retained_scope_key),
    );
    let displays = discover_bench_links(
        &mut backend,
        &mut wavegen,
        &mut scope,
        BenchInstrumentTargets::Both,
    );
    assert_eq!(backend.opened, vec![wavegen_key]);
    assert_eq!(wavegen.device_key(), Some(wavegen_key));
    assert!(fake_link_identifies(&mut wavegen));
    assert_eq!(scope.device_key(), Some(retained_scope_key));
    assert!(fake_link_identifies(&mut scope));
    assert_eq!(displays.wavegen, InstrumentDisplayState::Unknown);
    assert_eq!(displays.scope, InstrumentDisplayState::Unknown);
}

#[test]
fn retained_device_keys_exclude_only_matching_retained_links() {
    let wavegen_key = usb_key(1, 4);
    let scope_key = usb_key(1, 5);
    assert!(retained_device_key_excludes(
        wavegen_key,
        Some(wavegen_key),
        Some(scope_key)
    ));
    assert!(retained_device_key_excludes(
        scope_key,
        Some(wavegen_key),
        Some(scope_key)
    ));
    assert!(!retained_device_key_excludes(
        usb_key(2, 6),
        Some(wavegen_key),
        Some(scope_key)
    ));
    assert!(!retained_device_key_excludes(wavegen_key, None, None));
}

struct ZeroWriteTransport;

impl BulkTransport for ZeroWriteTransport {
    fn write_bulk(&mut self, _endpoint: u8, _data: &[u8]) -> Result<usize, InstrumentError> {
        Ok(0)
    }

    fn read_bulk(&mut self, _endpoint: u8, _buffer: &mut [u8]) -> Result<usize, InstrumentError> {
        Ok(0)
    }
}

#[test]
fn usbtmc_zero_write_and_zero_read_report_direction() {
    let mut write_link = UsbtmcLink::from_parts(Box::new(ZeroWriteTransport), 0x81, 0x02);
    let error = write_link.query("*IDN?").expect_err("zero write");
    assert_eq!(error, InstrumentError::ZeroProgressOut);
    assert_eq!(error.to_string(), "USBTMC bulk-out transfer wrote no bytes");
    let (mut read_link, _written) = fake_usbtmc_link(vec![Vec::new()]);
    let error = read_link.query("*IDN?").expect_err("zero read");
    assert_eq!(error, InstrumentError::ZeroProgressIn);
    assert_eq!(
        error.to_string(),
        "USBTMC bulk-in transfer returned no bytes"
    );
}

#[test]
fn identify_mismatch_bounds_snippet_to_sixty_four_chars() {
    let raw = "X".repeat(100);
    let (mut link, _written) = fake_usbtmc_link(vec![dev_dep_msg_in_segment(
        2,
        format!("{raw}\n").as_bytes(),
        true,
    )]);
    let key = DiscoveredDeviceKey {
        bus_number: 1,
        address: 3,
    };
    let error = identify_instrument_link(&mut link, key).expect_err("unknown identity");
    match error {
        DiscoveryFailure::IdentityMismatch {
            bus,
            address,
            expected,
            got,
        } => {
            assert_eq!(bus, 1);
            assert_eq!(address, 3);
            assert!(expected.contains("33521A"), "{expected}");
            assert!(expected.contains("DSO-X 2024A"), "{expected}");
            assert_eq!(got.chars().count(), 64);
            assert!(got.chars().all(|character| character == 'X'));
        }
        other => panic!("expected IdentityMismatch, got {other:?}"),
    }
}

#[test]
fn assign_discovered_link_fills_each_slot_once_and_rejects_duplicates() {
    let wavegen_key = DiscoveredDeviceKey {
        bus_number: 1,
        address: 3,
    };
    let scope_key = DiscoveredDeviceKey {
        bus_number: 1,
        address: 4,
    };
    let mut wavegen: Option<DiscoveredLink> = None;
    let mut scope: Option<DiscoveredLink> = None;
    assign_discovered_link(
        InstrumentKind::WaveformGenerator,
        Box::new(FakeLink::new(vec![])),
        wavegen_key,
        &mut wavegen,
        &mut scope,
    )
    .expect("assign wavegen");
    assign_discovered_link(
        InstrumentKind::Oscilloscope,
        Box::new(FakeLink::new(vec![])),
        scope_key,
        &mut wavegen,
        &mut scope,
    )
    .expect("assign scope");
    assert_eq!(
        wavegen.as_ref().and_then(|link| link.device_key),
        Some(wavegen_key)
    );
    assert_eq!(
        scope.as_ref().and_then(|link| link.device_key),
        Some(scope_key)
    );
    let duplicate = assign_discovered_link(
        InstrumentKind::WaveformGenerator,
        Box::new(FakeLink::new(vec![])),
        DiscoveredDeviceKey {
            bus_number: 2,
            address: 9,
        },
        &mut wavegen,
        &mut scope,
    );
    match duplicate {
        Err(DiscoveryFailure::IdentityMismatch { bus, address, .. }) => {
            assert_eq!(bus, 2);
            assert_eq!(address, 9);
        }
        other => panic!("expected IdentityMismatch, got {other:?}"),
    }
    assert_eq!(
        wavegen.as_ref().and_then(|link| link.device_key),
        Some(wavegen_key)
    );
}

#[test]
fn usbtmc_read_rejects_declared_size_above_response_bound() {
    let segment = build_bulk_out_packet(USBTMC_MSG_IN, 2, 20000, 1, 0, b"x");
    let (mut link, _written) = fake_usbtmc_link(vec![segment]);
    let error = link.query("*IDN?").expect_err("declared size above bound");
    assert_eq!(
        error,
        InstrumentError::ResponseTooLarge {
            declared: 20000,
            max: MAX_RESPONSE_BYTES
        }
    );
}

#[test]
fn bench_default_preset_matches_verified_values_and_rejects_50ohm_headroom_overflow() {
    let preset = BenchPreset::default();
    assert_eq!(preset.wavegen.waveform, WaveformFunction::Sine);
    assert!((preset.wavegen.frequency_hz - 0.5).abs() < 1e-12);
    assert!((preset.wavegen.amplitude_vpp - 0.36).abs() < 1e-12);
    assert!((preset.wavegen.offset_v - 0.18).abs() < 1e-12);
    assert!((preset.wavegen.phase_deg - 0.0).abs() < 1e-12);
    assert!(preset.wavegen.sync);
    assert!((preset.scope.ch4_scale_v_per_div - 0.2).abs() < 1e-12);
    assert!((preset.scope.timebase_scale_s_per_div - 0.5).abs() < 1e-12);
    assert!(preset.validate().is_ok());

    let mut overflow = preset.wavegen;
    overflow.offset_v = 3.0;
    overflow.amplitude_vpp = 5.0;
    assert!(overflow.validate().is_err());

    let mut zero_freq = preset.wavegen;
    zero_freq.frequency_hz = 0.0;
    assert!(zero_freq.validate().is_err());

    let mut bad_scope = preset.scope;
    bad_scope.ch4_scale_v_per_div = 0.0;
    assert!(bad_scope.validate().is_err());

    let mut dc_over_5v = WavegenPreset {
        waveform: WaveformFunction::Dc,
        offset_v: 5.5,
        ..WavegenPreset::default()
    };
    assert!(dc_over_5v.validate().is_err());
    dc_over_5v.offset_v = 5.0;
    assert!(dc_over_5v.validate().is_ok());

    let mut too_fast = preset.wavegen;
    too_fast.frequency_hz = MAX_WAVEGEN_FREQUENCY_HZ + 1.0;
    assert!(too_fast.validate().is_err());

    let mut tiny_timebase = preset.scope;
    tiny_timebase.timebase_scale_s_per_div = MIN_SCOPE_TIMEBASE_S_PER_DIV;
    assert!(tiny_timebase.validate().is_ok());
    assert_ne!(format_scpi_number(MIN_SCOPE_TIMEBASE_S_PER_DIV), "0");
    assert_eq!(format_scpi_number(MIN_SCOPE_TIMEBASE_S_PER_DIV), "2e-9");
    assert_eq!(format_scpi_number(MIN_WAVEGEN_FREQUENCY_HZ), "1e-6");
}

#[test]
fn wavegen_commands_transit_at_bounded_low_amplitude_clear_transit_errors_and_never_enable_sync_while_output_off()
 {
    let preset = WavegenPreset::default();
    let staged =
        build_wavegen_commands(&preset, WavegenOutputMode::StagedOff).expect("staged cmds");
    assert!(
        staged
            .iter()
            .all(|cmd| !cmd.to_ascii_uppercase().contains("APPL")),
        "{staged:?}"
    );
    assert_eq!(staged[0], "*CLS");
    assert_eq!(staged[1], "OUTPut:SYNC OFF");
    assert_eq!(staged[2], "OUTPut OFF");
    assert_eq!(staged[3], "VOLTage:UNIT VPP");
    assert_eq!(staged[4], "VOLTage 0.01");
    assert_eq!(staged[5], "*CLS");
    assert_eq!(staged[6], "FUNCtion SINusoid");
    assert_eq!(staged[7], "FREQuency 0.5");
    assert_eq!(staged[8], "VOLTage:OFFSet 0.18");
    assert_eq!(staged[9], "VOLTage 0.36");
    let low_target = WavegenPreset {
        amplitude_vpp: 0.005,
        ..WavegenPreset::default()
    };
    let low_commands = build_wavegen_parameter_commands(&low_target).expect("low amplitude cmds");
    assert_eq!(low_commands[4], "VOLTage 0.005");
    assert_eq!(low_commands[5], "*CLS");
    assert_eq!(low_commands[9], "VOLTage 0.005");
    assert!(
        staged
            .iter()
            .all(|command| !command.to_ascii_uppercase().starts_with("OUTPUT:LOAD")),
        "preset must preserve the front-panel output termination and voltage limits: {staged:?}"
    );
    assert!(
        staged
            .iter()
            .all(|command| !command.to_ascii_uppercase().starts_with("VOLTAGE:LIMIT")),
        "preset must preserve the front-panel voltage limits: {staged:?}"
    );
    assert!(
        !staged.iter().any(|command| command == "VOLTage:OFFSet 0"),
        "offset must not transit through zero while amplitude is still large: {staged:?}"
    );
    assert!(!staged.iter().any(|cmd| cmd == "OUTPut ON"));
    assert!(!staged.iter().any(|cmd| cmd == "OUTPut:SYNC ON"));

    let armed = build_wavegen_commands(&preset, WavegenOutputMode::ArmedOn { sync: true })
        .expect("armed cmds");
    assert!(
        armed
            .iter()
            .all(|cmd| !cmd.to_ascii_uppercase().contains("APPL")),
        "{armed:?}"
    );
    let out_on = armed.iter().position(|cmd| cmd == "OUTPut ON").unwrap();
    let sync_on = armed
        .iter()
        .position(|cmd| cmd == "OUTPut:SYNC ON")
        .unwrap();
    assert!(
        out_on < sync_on,
        "OUTPut ON must precede OUTPut:SYNC ON to avoid floating amplifier crosstalk: {armed:?}"
    );
}

struct ClippingWavegen {
    function: String,
    frequency: f64,
    amplitude_vpp: f64,
    offset_v: f64,
    phase_deg: f64,
    output_on: bool,
    sync_on: bool,
    display_on: bool,
    min_amplitude_vpp: f64,
    error_queue: VecDeque<String>,
    written: Vec<String>,
}

impl ClippingWavegen {
    fn new(min_amplitude_vpp: f64) -> Self {
        Self {
            function: "SINusoid".to_owned(),
            frequency: 0.5,
            amplitude_vpp: 0.36,
            offset_v: 0.18,
            phase_deg: 0.0,
            output_on: false,
            sync_on: false,
            display_on: true,
            min_amplitude_vpp,
            error_queue: VecDeque::new(),
            written: Vec::new(),
        }
    }

    fn set_amplitude(&mut self, amplitude_vpp: f64) {
        if amplitude_vpp < self.min_amplitude_vpp {
            self.error_queue.push_back(
                "-222,\"Data out of range; amplitude;value clipped to lower limit.\"".to_owned(),
            );
            self.amplitude_vpp = self.min_amplitude_vpp;
        } else {
            self.amplitude_vpp = amplitude_vpp;
        }
    }
}

impl InstrumentLink for ClippingWavegen {
    fn query(&mut self, command: &str) -> Result<String, InstrumentError> {
        Ok(match command {
            "*IDN?" => "Keysight Technologies,33521A,MY50002254,1.0".to_owned(),
            "FUNCtion?" => self.function.clone(),
            "FREQuency?" => self.frequency.to_string(),
            "VOLTage?" => self.amplitude_vpp.to_string(),
            "VOLTage:OFFSet?" => self.offset_v.to_string(),
            "PHASe?" => self.phase_deg.to_string(),
            "OUTPut?" => if self.output_on { "1" } else { "0" }.to_owned(),
            "OUTPut:SYNC?" => if self.sync_on { "1" } else { "0" }.to_owned(),
            "DISPlay?" => if self.display_on { "1" } else { "0" }.to_owned(),
            "SYSTem:ERRor?" => self
                .error_queue
                .pop_front()
                .unwrap_or_else(|| "+0,No error".to_owned()),
            other => {
                return Err(InstrumentError::BulkIn {
                    context: "clipping wavegen query failed".to_owned(),
                    source: other.to_owned(),
                });
            }
        })
    }

    fn write(&mut self, command: &str) -> Result<(), InstrumentError> {
        self.written.push(command.to_owned());
        if command == "*CLS" {
            self.error_queue.clear();
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("DISPlay ") {
            self.display_on = value.eq_ignore_ascii_case("ON") || value == "1";
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("FUNCtion ") {
            self.function = value.to_owned();
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("FREQuency ") {
            if let Ok(parsed) = value.parse() {
                self.frequency = parsed;
            }
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("VOLTage:OFFSet ") {
            if let Ok(parsed) = value.parse() {
                self.offset_v = parsed;
            }
            return Ok(());
        }
        if command.starts_with("VOLTage:UNIT ") {
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("VOLTage ") {
            if let Ok(parsed) = value.parse() {
                self.set_amplitude(parsed);
            }
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("PHASe ") {
            if let Ok(parsed) = value.parse() {
                self.phase_deg = parsed;
            }
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("OUTPut:SYNC ") {
            self.sync_on = value.eq_ignore_ascii_case("ON") || value == "1";
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("OUTPut ") {
            self.output_on = value.eq_ignore_ascii_case("ON") || value == "1";
            return Ok(());
        }
        Ok(())
    }
}

#[test]
fn wavegen_staging_clears_lower_limit_clip_from_protective_transit() {
    let mut link = ClippingWavegen::new(0.02);
    let outcome = apply_wavegen_preset(
        &mut link,
        &WavegenPreset::default(),
        WavegenOutputMode::StagedOff,
    );
    assert!(
        matches!(outcome.setup, InstrumentSetupState::Staged { .. }),
        "{:?}",
        outcome.setup
    );
    assert_eq!(link.amplitude_vpp, 0.36);
    assert!(link.error_queue.is_empty());
    let transit = link
        .written
        .iter()
        .position(|command| command == "VOLTage 0.01")
        .expect("bounded transit amplitude");
    assert_eq!(link.written[transit + 1], "*CLS");
    assert_eq!(
        link.written
            .iter()
            .filter(|command| command.as_str() == "*CLS")
            .count(),
        2
    );
}

#[test]
fn wavegen_staging_still_rejects_target_amplitude_lower_limit_clipping() {
    let mut link = ClippingWavegen::new(0.02);
    let preset = WavegenPreset {
        amplitude_vpp: 0.01,
        ..WavegenPreset::default()
    };
    let outcome = apply_wavegen_preset(&mut link, &preset, WavegenOutputMode::StagedOff);
    match outcome.setup {
        InstrumentSetupState::Failed {
            technical_detail, ..
        } => {
            assert!(technical_detail.contains("-222"), "{technical_detail}");
            assert!(technical_detail.contains("amplitude"), "{technical_detail}");
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    assert_eq!(link.amplitude_vpp, 0.02);
}

#[test]
fn scope_commands_touch_only_ch4_scale_and_timebase() {
    let commands = build_scope_commands(&ScopePreset::default()).expect("scope cmds");
    assert_eq!(commands, vec![":CHANnel4:SCALe 0.2", ":TIMebase:SCALe 0.5"]);
}

#[test]
fn worker_stages_then_arms_presets_preserving_darkened_displays_and_verifying_gate() {
    let wavegen = FakeLink::new(vec![
        (
            "*IDN?",
            vec![
                "Keysight Technologies,33521A,MY50002254,1.0",
                "Keysight Technologies,33521A,MY50002254,1.0",
                "Keysight Technologies,33521A,MY50002254,1.0",
            ],
        ),
        (
            "FUNCtion?",
            vec!["SIN", "SIN", "SIN", "SIN", "SIN", "SIN", "SIN"],
        ),
        (
            "FREQuency?",
            vec!["1.0", "0.5", "0.5", "0.5", "0.5", "0.5", "0.5"],
        ),
        (
            "VOLTage?",
            vec!["0.1", "0.36", "0.36", "0.36", "0.36", "0.36", "0.36"],
        ),
        (
            "VOLTage:OFFSet?",
            vec!["0", "0.18", "0.18", "0.18", "0.18", "0.18", "0.18"],
        ),
        ("PHASe?", vec!["0", "0", "0", "0", "0", "0", "0"]),
        ("OUTPut?", vec!["0", "0", "0", "0", "0", "0", "1"]),
        ("OUTPut:SYNC?", vec!["0", "0", "0", "0", "0", "0", "1"]),
        ("DISPlay?", vec!["1", "1", "1", "0", "0", "0", "0"]),
        (
            "SYSTem:ERRor?",
            vec![
                "-113,Undefined header",
                "+0,No error",
                "+0,No error",
                "+0,No error",
                "+0,No error",
                "+0,No error",
                "+0,No error",
            ],
        ),
    ]);
    let scope = FakeLink::new(vec![
        (
            "*IDN?",
            vec![
                "Keysight Technologies,DSO-X 2024A,MY51290250,1.0",
                "Keysight Technologies,DSO-X 2024A,MY51290250,1.0",
                "Keysight Technologies,DSO-X 2024A,MY51290250,1.0",
            ],
        ),
        (":CHANnel4:DISPlay?", vec!["1", "1", "1", "0", "0", "0"]),
        (
            ":CHANnel4:SCALe?",
            vec!["0.5", "0.2", "0.2", "0.2", "0.2", "0.2"],
        ),
        (
            ":CHANnel4:COUPling?",
            vec!["DC", "DC", "DC", "DC", "DC", "DC"],
        ),
        (
            ":TIMebase:SCALe?",
            vec!["1.0", "0.5", "0.5", "0.5", "0.5", "0.5"],
        ),
        (
            ":DISPlay:INTensity:WAVeform?",
            vec!["75", "75", "75", "0", "0", "0"],
        ),
        (":DISPlay:LABel?", vec!["1", "1", "1", "0", "0", "0"]),
    ]);
    let (mut bench, updates) =
        BenchInstruments::start_with_links(Some(Box::new(wavegen)), Some(Box::new(scope)));
    let _initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();

    let preset = BenchPreset::default();
    let stage_gen = bench
        .stage_setup(BenchInstrumentTargets::Both, preset)
        .expect("stage");
    let staged = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(staged.setup_generation, stage_gen);
    assert!(matches!(
        staged.wavegen_setup,
        InstrumentSetupState::Staged { .. }
    ));
    assert!(matches!(
        staged.scope_setup,
        InstrumentSetupState::Staged { .. }
    ));
    assert!(
        recording_setup_gate(BenchInstrumentTargets::Both, stage_gen, &preset, &staged).is_err()
    );

    bench.set_displays_off().expect("darken");
    let darkened = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(
        darkened.wavegen_display,
        InstrumentDisplayState::DarkConfirmed
    );
    assert_eq!(
        darkened.scope_display,
        InstrumentDisplayState::BlankedConfirmed
    );
    assert!(matches!(
        darkened.wavegen_setup,
        InstrumentSetupState::Staged { .. }
    ));

    let arm_gen = bench
        .arm_for_recording(BenchInstrumentTargets::Both, preset)
        .expect("arm");
    let armed = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(armed.setup_generation, arm_gen);
    assert!(matches!(
        armed.wavegen_setup,
        InstrumentSetupState::Armed { .. }
    ));
    assert!(matches!(
        armed.scope_setup,
        InstrumentSetupState::Staged { .. }
    ));
    assert_eq!(armed.wavegen_display, InstrumentDisplayState::DarkConfirmed);
    assert_eq!(
        armed.scope_display,
        InstrumentDisplayState::BlankedConfirmed
    );
    assert!(recording_setup_gate(BenchInstrumentTargets::Both, arm_gen, &preset, &armed).is_ok());
    assert!(recording_display_gate(true, &armed).is_ok());

    bench.shutdown();
}

struct RecordingFakeLink<L = FakeLink> {
    inner: L,
    written: Arc<Mutex<Vec<String>>>,
}

impl<L: InstrumentLink> InstrumentLink for RecordingFakeLink<L> {
    fn query(&mut self, command: &str) -> Result<String, InstrumentError> {
        self.inner.query(command)
    }

    fn write(&mut self, command: &str) -> Result<(), InstrumentError> {
        self.written
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(command.to_owned());
        self.inner.write(command)
    }
}

#[test]
fn arm_for_recording_aborts_without_activating_wavegen_when_scope_is_missing() {
    let wavegen_written = Arc::new(Mutex::new(Vec::new()));
    let wavegen = RecordingFakeLink {
        inner: FakeLink::new(vec![
            ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
            ("FUNCtion?", vec!["SIN"]),
            ("FREQuency?", vec!["0.5"]),
            ("VOLTage?", vec!["0.36"]),
            ("VOLTage:OFFSet?", vec!["0.18"]),
            ("PHASe?", vec!["0"]),
            ("OUTPut?", vec!["0"]),
            ("OUTPut:SYNC?", vec!["0"]),
            ("DISPlay?", vec!["1"]),
            ("SYSTem:ERRor?", vec!["+0,No error"]),
        ]),
        written: Arc::clone(&wavegen_written),
    };
    let (mut bench, updates) = BenchInstruments::start_with_links(Some(Box::new(wavegen)), None);
    let _initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();

    let preset = BenchPreset::default();
    let generation = bench
        .arm_for_recording(BenchInstrumentTargets::Both, preset)
        .expect("arm command queued");
    let after = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(after.setup_generation, generation);
    assert_eq!(after.scope_setup, InstrumentSetupState::Unreachable);
    assert!(matches!(
        after.wavegen_setup,
        InstrumentSetupState::Failed { ref message, .. }
            if message.contains("waveform generator was not set up")
                && message.contains("oscilloscope")
    ));
    assert!(
        wavegen_written.lock().unwrap().is_empty(),
        "wavegen must receive zero write commands when scope is missing: {:?}",
        *wavegen_written.lock().unwrap()
    );
    assert!(
        recording_setup_gate(BenchInstrumentTargets::Both, generation, &preset, &after).is_err()
    );
    bench.shutdown();
}

#[test]
fn arm_for_recording_aborts_without_activating_wavegen_when_scope_readback_fails() {
    let wavegen_written = Arc::new(Mutex::new(Vec::new()));
    let wavegen = RecordingFakeLink {
        inner: FakeLink::new(vec![
            ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
            ("FUNCtion?", vec!["SIN"]),
            ("FREQuency?", vec!["0.5"]),
            ("VOLTage?", vec!["0.36"]),
            ("VOLTage:OFFSet?", vec!["0.18"]),
            ("PHASe?", vec!["0"]),
            ("OUTPut?", vec!["0"]),
            ("OUTPut:SYNC?", vec!["0"]),
            ("DISPlay?", vec!["1"]),
            ("SYSTem:ERRor?", vec!["+0,No error"]),
        ]),
        written: Arc::clone(&wavegen_written),
    };
    let bad_scope = FakeLink::new(vec![
        (
            "*IDN?",
            vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"],
        ),
        (":CHANnel4:DISPlay?", vec!["1", "1"]),
        (":CHANnel4:SCALe?", vec!["0.5", "0.5"]),
        (":CHANnel4:COUPling?", vec!["DC", "DC"]),
        (":TIMebase:SCALe?", vec!["1.0", "0.5"]),
        (":DISPlay:INTensity:WAVeform?", vec!["75", "75"]),
        (":DISPlay:LABel?", vec!["1", "1"]),
    ]);
    let (mut bench, updates) =
        BenchInstruments::start_with_links(Some(Box::new(wavegen)), Some(Box::new(bad_scope)));
    let _initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();

    let preset = BenchPreset::default();
    let generation = bench
        .arm_for_recording(BenchInstrumentTargets::Both, preset)
        .expect("arm command queued");
    let after = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(after.setup_generation, generation);
    assert!(matches!(
        after.scope_setup,
        InstrumentSetupState::Failed { .. }
    ));
    assert!(matches!(
        after.wavegen_setup,
        InstrumentSetupState::Failed { ref message, .. }
            if message.contains("waveform generator was not set up")
                && message.contains("oscilloscope")
    ));
    assert!(
        wavegen_written.lock().unwrap().is_empty(),
        "wavegen must receive zero write commands when scope fails verification: {:?}",
        *wavegen_written.lock().unwrap()
    );
    bench.shutdown();
}

#[test]
fn arm_for_recording_aborts_without_writing_scope_when_wavegen_is_missing() {
    let scope_written = Arc::new(Mutex::new(Vec::new()));
    let scope = RecordingFakeLink {
        inner: FakeLink::new(vec![
            (
                "*IDN?",
                vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"],
            ),
            (":CHANnel4:DISPlay?", vec!["1"]),
            (":CHANnel4:SCALe?", vec!["0.2"]),
            (":CHANnel4:COUPling?", vec!["DC"]),
            (":TIMebase:SCALe?", vec!["0.5"]),
            (":DISPlay:INTensity:WAVeform?", vec!["75"]),
            (":DISPlay:LABel?", vec!["1"]),
        ]),
        written: Arc::clone(&scope_written),
    };
    let (mut bench, updates) = BenchInstruments::start_with_links(None, Some(Box::new(scope)));
    let _initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();

    let preset = BenchPreset::default();
    let generation = bench
        .arm_for_recording(BenchInstrumentTargets::Both, preset)
        .expect("arm command queued");
    let after = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(after.setup_generation, generation);
    assert_eq!(after.wavegen_setup, InstrumentSetupState::Unreachable);
    assert!(
        scope_written.lock().unwrap().is_empty(),
        "scope must receive zero write commands when wavegen is missing: {:?}",
        *scope_written.lock().unwrap()
    );
    bench.shutdown();
}

#[test]
fn independent_section_targets_arm_enabled_instrument_without_requiring_disabled_one() {
    let wavegen = FakeLink::new(vec![
        ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
        ("FUNCtion?", vec!["SIN", "SIN", "SIN"]),
        ("FREQuency?", vec!["0.5", "0.5", "0.5"]),
        ("VOLTage?", vec!["0.36", "0.36", "0.36"]),
        ("VOLTage:OFFSet?", vec!["0.18", "0.18", "0.18"]),
        ("PHASe?", vec!["0", "0", "0"]),
        ("OUTPut?", vec!["0", "0", "1"]),
        ("OUTPut:SYNC?", vec!["0", "0", "1"]),
        ("DISPlay?", vec!["1", "1", "1"]),
        (
            "SYSTem:ERRor?",
            vec!["+0,No error", "+0,No error", "+0,No error"],
        ),
    ]);
    let (mut bench, updates) = BenchInstruments::start_with_links(Some(Box::new(wavegen)), None);
    let _initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();

    let preset = BenchPreset::default();
    let generation = bench
        .arm_for_recording(BenchInstrumentTargets::WavegenOnly, preset)
        .expect("wavegen only arm");
    let after = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(matches!(
        after.wavegen_setup,
        InstrumentSetupState::Armed { .. }
    ));
    assert_eq!(after.scope_setup, InstrumentSetupState::Idle);
    assert!(
        recording_setup_gate(
            BenchInstrumentTargets::WavegenOnly,
            generation,
            &preset,
            &after
        )
        .is_ok()
    );
    assert!(
        recording_setup_gate(BenchInstrumentTargets::Both, generation, &preset, &after).is_err()
    );
    bench.shutdown();
}

#[test]
fn wavegen_preset_rejects_unexpected_display_change_and_error_queue() {
    let mut display_drifted = FakeLink::new(vec![
        ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
        ("FUNCtion?", vec!["SIN", "SIN"]),
        ("FREQuency?", vec!["0.5", "0.5"]),
        ("VOLTage?", vec!["0.36", "0.36"]),
        ("VOLTage:OFFSet?", vec!["0.18", "0.18"]),
        ("PHASe?", vec!["0", "0"]),
        ("OUTPut?", vec!["0", "0"]),
        ("OUTPut:SYNC?", vec!["0", "0"]),
        ("DISPlay?", vec!["0", "1"]),
        ("SYSTem:ERRor?", vec!["+0,No error", "+0,No error"]),
    ]);
    let outcome = apply_wavegen_preset(
        &mut display_drifted,
        &WavegenPreset::default(),
        WavegenOutputMode::StagedOff,
    );
    assert!(matches!(
        outcome.setup,
        InstrumentSetupState::Failed { ref message, .. }
            if message.contains("changed another instrument setting")
    ));

    let written = Arc::new(Mutex::new(Vec::new()));
    let mut error_queued = RecordingFakeLink {
        inner: FakeLink::new(vec![
            ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
            ("FUNCtion?", vec!["SIN", "SIN"]),
            ("FREQuency?", vec!["0.5", "0.5"]),
            ("VOLTage?", vec!["0.36", "0.36"]),
            ("VOLTage:OFFSet?", vec!["0.18", "0.18"]),
            ("PHASe?", vec!["0", "0"]),
            ("OUTPut?", vec!["0", "0"]),
            ("OUTPut:SYNC?", vec!["0", "0"]),
            ("DISPlay?", vec!["1", "1"]),
            (
                "SYSTem:ERRor?",
                vec!["+0,No error", "-222,Data out of range"],
            ),
        ]),
        written: Arc::clone(&written),
    };
    let err_outcome = apply_wavegen_preset(
        &mut error_queued,
        &WavegenPreset::default(),
        WavegenOutputMode::ArmedOn { sync: true },
    );
    assert!(matches!(
        err_outcome.setup,
        InstrumentSetupState::Failed { ref message, .. }
            if message.contains("reported an error")
                && message.contains("apply the preset again")
    ));
    let sent = written.lock().unwrap();
    assert!(
        !sent
            .iter()
            .any(|cmd| cmd == "OUTPut ON" || cmd == "OUTPut:SYNC ON"),
        "output must never be energized when phase 1 parameter verification fails: {sent:?}"
    );
}

#[test]
fn arm_cancellation_fence_skips_queued_arm_without_writing_hardware() {
    let (release_sender, release_receiver) = std::sync::mpsc::channel();
    let release = TestRelease::new(move || {
        let _ = release_sender.send(());
    });
    let written = Arc::new(Mutex::new(Vec::new()));
    let blocked = RecordingFakeLink {
        inner: BlockingFirstQueryLink {
            inner: FakeLink::new(vec![
                ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
                ("FUNCtion?", vec!["SIN", "SIN"]),
                ("FREQuency?", vec!["0.5", "0.5"]),
                ("VOLTage?", vec!["0.36", "0.36"]),
                ("VOLTage:OFFSet?", vec!["0.18", "0.18"]),
                ("PHASe?", vec!["0", "0"]),
                ("OUTPut?", vec!["0", "0"]),
                ("OUTPut:SYNC?", vec!["0", "0"]),
                ("DISPlay?", vec!["1", "0"]),
                ("SYSTem:ERRor?", vec!["+0,No error", "+0,No error"]),
            ]),
            release: release_receiver,
            blocked: false,
        },
        written: Arc::clone(&written),
    };
    let (mut bench, updates) = BenchInstruments::start_with_links(Some(Box::new(blocked)), None);
    let _initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();

    let _disp_gen = bench.set_displays_off().expect("queue displays off");
    let arm_gen = bench
        .arm_for_recording(BenchInstrumentTargets::WavegenOnly, BenchPreset::default())
        .expect("queue arm");
    bench.cancel_arm_through(arm_gen);
    release.release();

    let _dark = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    let cancelled = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(cancelled.setup_generation, arm_gen);
    assert!(matches!(
        cancelled.wavegen_setup,
        InstrumentSetupState::Failed { ref message, .. } if message.contains("cancelled")
    ));
    let sent = written.lock().unwrap();
    assert!(
        !sent
            .iter()
            .any(|cmd| cmd == "OUTPut ON" || cmd == "OUTPut:SYNC ON"),
        "cancelled arm must never send activation commands: {sent:?}"
    );
    bench.shutdown();
}

#[test]
fn display_generation_advances_across_off_on_off_and_setup_reconciles_drifted_display() {
    let wavegen = FakeLink::new(vec![
        (
            "*IDN?",
            vec![
                "Keysight Technologies,33521A,MY50002254,1.0",
                "Keysight Technologies,33521A,MY50002254,1.0",
                "Keysight Technologies,33521A,MY50002254,1.0",
                "Keysight Technologies,33521A,MY50002254,1.0",
            ],
        ),
        (
            "FUNCtion?",
            vec!["SIN", "SIN", "SIN", "SIN", "SIN", "SIN", "SIN", "SIN"],
        ),
        (
            "FREQuency?",
            vec!["0.5", "0.5", "0.5", "0.5", "0.5", "0.5", "0.5", "0.5"],
        ),
        (
            "VOLTage?",
            vec![
                "0.36", "0.36", "0.36", "0.36", "0.36", "0.36", "0.36", "0.36",
            ],
        ),
        (
            "VOLTage:OFFSet?",
            vec![
                "0.18", "0.18", "0.18", "0.18", "0.18", "0.18", "0.18", "0.18",
            ],
        ),
        ("PHASe?", vec!["0", "0", "0", "0", "0", "0", "0", "0"]),
        ("OUTPut?", vec!["0", "0", "0", "0", "0", "0", "0", "0"]),
        ("OUTPut:SYNC?", vec!["0", "0", "0", "0", "0", "0", "0", "0"]),
        ("DISPlay?", vec!["1", "0", "0", "1", "1", "0", "1", "1"]),
        (
            "SYSTem:ERRor?",
            vec![
                "+0,No error",
                "+0,No error",
                "+0,No error",
                "+0,No error",
                "+0,No error",
                "+0,No error",
                "+0,No error",
                "+0,No error",
            ],
        ),
    ]);
    let (mut bench, updates) = BenchInstruments::start_with_links(Some(Box::new(wavegen)), None);
    let _initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();

    let off1 = bench.set_displays_off().expect("off1");
    let u1 = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(u1.display_generation, off1);
    assert_eq!(u1.wavegen_display, InstrumentDisplayState::DarkConfirmed);
    let on1 = bench.set_displays_on().expect("on1");
    let u2 = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(u2.display_generation, on1);
    assert_eq!(u2.wavegen_display, InstrumentDisplayState::Unknown);
    let off2 = bench.set_displays_off().expect("off2");
    assert!(
        off1 < on1 && on1 < off2,
        "generations must strictly increase: {off1}, {on1}, {off2}"
    );
    let u3 = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(u3.display_generation, off2);
    assert_eq!(u3.wavegen_display, InstrumentDisplayState::DarkConfirmed);

    let stage_gen = bench
        .stage_setup(BenchInstrumentTargets::WavegenOnly, BenchPreset::default())
        .expect("stage");
    let u4 = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(u4.setup_generation, stage_gen);
    assert_eq!(
        u4.wavegen_display,
        InstrumentDisplayState::Unknown,
        "StageSetup must downgrade stale DarkConfirmed when hardware DISPlay? read back 1"
    );
    bench.shutdown();
}

#[test]
fn preset_validation_enforces_50ohm_limits_and_bounds() {
    let valid = BenchPreset::default();
    assert!(valid.validate().is_ok());

    let mut over_offset = valid.wavegen;
    over_offset.offset_v = 5.5;
    over_offset.amplitude_vpp = MIN_WAVEGEN_VPP_INTO_50OHM;
    let error = over_offset.validate().expect_err("offset above ±5 V");
    assert!(error.contains("±5 V"), "{error}");
    assert!(error.contains("50 Ω"), "{error}");
    assert!(!error.contains(';'), "{error}");

    let mut at_offset_limit = valid.wavegen;
    at_offset_limit.offset_v = -5.0;
    at_offset_limit.amplitude_vpp = MIN_WAVEGEN_VPP_INTO_50OHM;
    assert!(at_offset_limit.validate().is_err());

    let mut headroom = valid.wavegen;
    headroom.offset_v = 1.0;
    headroom.amplitude_vpp = 8.0;
    assert!(headroom.validate().is_ok());
    headroom.amplitude_vpp = 8.001;
    assert!(headroom.validate().is_err());

    let mut below_min_amplitude = valid.wavegen;
    below_min_amplitude.amplitude_vpp = MIN_WAVEGEN_VPP_INTO_50OHM - 0.0001;
    assert!(below_min_amplitude.validate().is_err());

    let mut phase_range = valid.wavegen;
    phase_range.phase_deg = 361.0;
    assert!(phase_range.validate().is_err());
    phase_range.phase_deg = -360.0;
    assert!(phase_range.validate().is_ok());

    let mut non_finite = valid.wavegen;
    non_finite.frequency_hz = f64::NAN;
    assert!(non_finite.validate().is_err());
    non_finite.frequency_hz = 1.0;
    non_finite.amplitude_vpp = f64::INFINITY;
    assert!(non_finite.validate().is_err());

    let dc = WavegenPreset {
        waveform: WaveformFunction::Dc,
        frequency_hz: 0.0,
        amplitude_vpp: 0.0,
        offset_v: -5.0,
        phase_deg: 0.0,
        sync: false,
    };
    assert!(dc.validate().is_ok());
    let mut dc_over = dc;
    dc_over.offset_v = -5.0001;
    assert!(dc_over.validate().is_err());

    let scope_low = ScopePreset {
        ch4_scale_v_per_div: MIN_SCOPE_CH4_SCALE_V_PER_DIV,
        timebase_scale_s_per_div: MIN_SCOPE_TIMEBASE_S_PER_DIV,
    };
    assert!(scope_low.validate().is_ok());
    let mut scope_high = valid.scope;
    scope_high.ch4_scale_v_per_div = MAX_SCOPE_CH4_SCALE_V_PER_DIV;
    scope_high.timebase_scale_s_per_div = MAX_SCOPE_TIMEBASE_S_PER_DIV;
    assert!(scope_high.validate().is_ok());
    scope_high.ch4_scale_v_per_div = MAX_SCOPE_CH4_SCALE_V_PER_DIV + 0.1;
    assert!(scope_high.validate().is_err());
    scope_high.ch4_scale_v_per_div = MAX_SCOPE_CH4_SCALE_V_PER_DIV;
    scope_high.timebase_scale_s_per_div = MAX_SCOPE_TIMEBASE_S_PER_DIV + 0.1;
    assert!(scope_high.validate().is_err());
    scope_high.timebase_scale_s_per_div = f64::NAN;
    assert!(scope_high.validate().is_err());
}

#[test]
fn recording_gates_report_clear_sentence_copy_for_each_instrument() {
    let preset = BenchPreset::default();
    let mut update = BenchInstrumentsUpdate {
        wavegen_setup: InstrumentSetupState::Armed {
            applied_unix_ms: 10,
        },
        scope_setup: InstrumentSetupState::Staged {
            applied_unix_ms: 10,
        },
        setup_generation: 4,
        applied_targets: BenchInstrumentTargets::Both,
        applied_preset: Some(preset),
        ..BenchInstrumentsUpdate::default()
    };
    assert!(recording_setup_gate(BenchInstrumentTargets::Both, 4, &preset, &update).is_ok());
    assert!(recording_setup_gate(BenchInstrumentTargets::Both, 5, &preset, &update).is_err());
    update.scope_setup = InstrumentSetupState::Failed {
        message: "readback failed.".to_owned(),
        technical_detail: "scope readback mismatch".to_owned(),
    };
    let error = recording_setup_gate(BenchInstrumentTargets::Both, 4, &preset, &update)
        .expect_err("failed scope must block");
    assert_eq!(
        error,
        "The oscilloscope setup failed. Open Bench and Piezo to see what failed, fix it, then choose Apply Scope Settings again and retry."
    );
    assert!(!error.contains("readback failed"), "{error}");
    update.scope_setup = InstrumentSetupState::Armed {
        applied_unix_ms: 10,
    };
    let error = recording_setup_gate(BenchInstrumentTargets::Both, 4, &preset, &update)
        .expect_err("scope must be staged, not armed");
    assert!(
        error.contains("oscilloscope settings are not ready for recording"),
        "{error}"
    );
    update.scope_setup = InstrumentSetupState::Unreachable;
    let error = recording_setup_gate(BenchInstrumentTargets::Both, 4, &preset, &update)
        .expect_err("unreachable scope must block");
    assert!(
        error.contains("oscilloscope was not found on USB"),
        "{error}"
    );
    assert!(!error.contains(';'), "{error}");
    let mut wavegen_only_update = update.clone();
    wavegen_only_update.applied_targets = BenchInstrumentTargets::WavegenOnly;
    wavegen_only_update.scope_setup = InstrumentSetupState::Idle;
    assert!(
        recording_setup_gate(
            BenchInstrumentTargets::WavegenOnly,
            4,
            &preset,
            &wavegen_only_update
        )
        .is_ok()
    );
    assert!(
        recording_setup_gate(
            BenchInstrumentTargets::Both,
            4,
            &preset,
            &wavegen_only_update
        )
        .is_err()
    );
    update.wavegen_setup = InstrumentSetupState::Staged {
        applied_unix_ms: 10,
    };
    let error = recording_setup_gate(BenchInstrumentTargets::Both, 4, &preset, &update)
        .expect_err("staged wavegen cannot arm recording");
    assert_eq!(
        error,
        "The waveform generator output is staged with output off. Start recording from the Record control so Capture arms the output, then retry. The oscilloscope was not found on USB. Check its USB cable and power, then choose Apply Scope Settings again and retry."
    );
    let mut wrong_preset = preset;
    wrong_preset.wavegen.amplitude_vpp = 0.5;
    update.wavegen_setup = InstrumentSetupState::Armed {
        applied_unix_ms: 10,
    };
    update.scope_setup = InstrumentSetupState::Staged {
        applied_unix_ms: 10,
    };
    assert!(recording_setup_gate(BenchInstrumentTargets::Both, 4, &wrong_preset, &update).is_err());
    let mut scope_only_update = update.clone();
    scope_only_update.applied_targets = BenchInstrumentTargets::ScopeOnly;
    scope_only_update.wavegen_setup = InstrumentSetupState::Failed {
        message: "stale wavegen failure".to_owned(),
        technical_detail: "stale wavegen detail".to_owned(),
    };
    assert!(
        recording_setup_gate(
            BenchInstrumentTargets::ScopeOnly,
            4,
            &wrong_preset,
            &scope_only_update
        )
        .is_ok()
    );
    assert!(
        recording_setup_gate(
            BenchInstrumentTargets::Both,
            4,
            &wrong_preset,
            &scope_only_update
        )
        .is_err()
    );
}

#[test]
fn error_queue_cleanliness_rejects_empty_and_nonzero_readbacks() {
    assert!(error_queue_is_clean("+0,No error"));
    assert!(error_queue_is_clean("0"));
    assert!(error_queue_is_clean("+0"));
    assert!(!error_queue_is_clean(""));
    assert!(!error_queue_is_clean("   "));
    assert!(!error_queue_is_clean("-222,Data out of range"));
    assert!(!error_queue_is_clean("+1,Command error"));
}

#[test]
fn wavegen_rejections_keep_technical_detail_out_of_operator_copy() {
    let snapshot = |error_queue: &str| {
        InstrumentSnapshot::from([
            (
                AttributeId::WaveformGenerator(WavegenAttribute::Function),
                InstrumentValue::Text("SINusoid".to_owned()),
            ),
            (
                AttributeId::WaveformGenerator(WavegenAttribute::FrequencyHz),
                InstrumentValue::F64(0.5),
            ),
            (
                AttributeId::WaveformGenerator(WavegenAttribute::VoltageVpp),
                InstrumentValue::F64(0.36),
            ),
            (
                AttributeId::WaveformGenerator(WavegenAttribute::OffsetV),
                InstrumentValue::F64(0.18),
            ),
            (
                AttributeId::WaveformGenerator(WavegenAttribute::PhaseDeg),
                InstrumentValue::F64(0.0),
            ),
            (
                AttributeId::WaveformGenerator(WavegenAttribute::OutputOn),
                InstrumentValue::Bool(false),
            ),
            (
                AttributeId::WaveformGenerator(WavegenAttribute::SyncOn),
                InstrumentValue::Bool(false),
            ),
            (
                AttributeId::WaveformGenerator(WavegenAttribute::ErrorQueue),
                InstrumentValue::Text(error_queue.to_owned()),
            ),
        ])
    };
    let failure = verify_wavegen_snapshot(
        &snapshot("+0,No error"),
        &snapshot("-222,\"Data out of range; amplitude;value clipped to lower limit.\""),
        &WavegenPreset::default(),
        false,
        false,
    )
    .expect_err("error queue must reject the preset");
    let operator_copy = failure.user_message();
    assert!(
        operator_copy.contains("reported an error"),
        "{operator_copy}"
    );
    assert!(
        operator_copy.contains("apply the preset again"),
        "{operator_copy}"
    );
    assert!(!operator_copy.contains("-222"), "{operator_copy}");
    assert!(!operator_copy.contains("clipped"), "{operator_copy}");
    assert!(!operator_copy.contains(';'), "{operator_copy}");
    assert!(
        failure.technical_detail.contains("-222"),
        "{}",
        failure.technical_detail
    );
}

struct FailingActivationLink {
    inner: FakeLink,
    written: Arc<Mutex<Vec<String>>>,
}

impl InstrumentLink for FailingActivationLink {
    fn query(&mut self, command: &str) -> Result<String, InstrumentError> {
        self.inner.query(command)
    }

    fn write(&mut self, command: &str) -> Result<(), InstrumentError> {
        self.written
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(command.to_owned());
        if command == "OUTPut:SYNC ON" {
            return Err(InstrumentError::BulkOut {
                context: "injected activation failure".to_owned(),
                source: "sync command rejected".to_owned(),
            });
        }
        self.inner.write(command)
    }
}

#[test]
fn activation_failure_rolls_back_output_off_and_keeps_link_identity() {
    let written = Arc::new(Mutex::new(Vec::new()));
    let mut link = FailingActivationLink {
        inner: FakeLink::new(vec![
            ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
            ("FUNCtion?", vec!["SINusoid", "SINusoid", "SINusoid"]),
            ("FREQuency?", vec!["0.5", "0.5", "0.5"]),
            ("VOLTage?", vec!["0.36", "0.36", "0.36"]),
            ("VOLTage:OFFSet?", vec!["0.18", "0.18", "0.18"]),
            ("PHASe?", vec!["0", "0", "0"]),
            ("OUTPut?", vec!["0", "0", "0"]),
            ("OUTPut:SYNC?", vec!["0", "0", "0"]),
            ("DISPlay?", vec!["1", "1", "1"]),
            (
                "SYSTem:ERRor?",
                vec!["+0,No error", "+0,No error", "+0,No error"],
            ),
        ]),
        written: Arc::clone(&written),
    };
    let outcome = apply_wavegen_preset(
        &mut link,
        &WavegenPreset::default(),
        WavegenOutputMode::ArmedOn { sync: true },
    );
    match outcome.setup {
        InstrumentSetupState::Failed { message, .. } => {
            assert!(
                message.contains("could not arm the output for recording"),
                "{message}"
            );
            assert!(message.contains("start recording again"), "{message}");
            assert!(!message.contains("OUTPut:SYNC ON"), "{message}");
            assert!(!message.contains(';'), "{message}");
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    let snapshot = outcome.snapshot.expect("rollback snapshot");
    assert_eq!(
        snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::OutputOn)),
        Some(&InstrumentValue::Bool(false))
    );
    let commands = written.lock().unwrap().clone();
    let activated = commands
        .iter()
        .position(|command| command == "OUTPut ON")
        .expect("activation attempted");
    assert_eq!(commands[activated + 1], "OUTPut:SYNC ON");
    assert_eq!(commands[activated + 2], "OUTPut:SYNC OFF");
    assert_eq!(commands[activated + 3], "OUTPut OFF");
    assert_eq!(commands[activated + 4], "*CLS");
    assert!(
        commands.iter().all(|command| {
            let upper = command.to_ascii_uppercase();
            !upper.contains("APPL") && !upper.contains("*RST")
        }),
        "{commands:?}"
    );
}

#[test]
fn restoring_wavegen_displays_only_writes_display_attribute_and_keeps_output() {
    let mut link = FakeLink::new(vec![
        (
            "*IDN?",
            vec![
                "Keysight Technologies,33521A,MY50002254,1.0",
                "Keysight Technologies,33521A,MY50002254,1.0",
            ],
        ),
        (
            "FUNCtion?",
            vec!["SINusoid", "SINusoid", "SINusoid", "SINusoid"],
        ),
        ("FREQuency?", vec!["0.5", "0.5", "0.5", "0.5"]),
        ("VOLTage?", vec!["0.36", "0.36", "0.36", "0.36"]),
        ("VOLTage:OFFSet?", vec!["0.18", "0.18", "0.18", "0.18"]),
        ("PHASe?", vec!["0", "0", "0", "0"]),
        ("OUTPut?", vec!["1", "1", "1", "1"]),
        ("OUTPut:SYNC?", vec!["1", "1", "1", "1"]),
        ("DISPlay?", vec!["1", "0", "0", "1"]),
        (
            "SYSTem:ERRor?",
            vec!["+0,No error", "+0,No error", "+0,No error", "+0,No error"],
        ),
    ]);
    let mut captured = CapturedDisplaySettings::default();
    let dark = apply_wavegen_displays(&mut link, false, &mut captured);
    assert_eq!(dark.display, InstrumentDisplayState::DarkConfirmed);
    assert_eq!(captured.wavegen_display_on, Some(true));
    link.written.clear();
    let restored = apply_wavegen_displays(&mut link, true, &mut captured);
    assert_eq!(restored.display, InstrumentDisplayState::Unknown);
    assert_eq!(link.written, vec!["DISPlay ON".to_string()]);
    let snapshot = restored.snapshot.expect("restored snapshot");
    assert_eq!(
        snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::OutputOn)),
        Some(&InstrumentValue::Bool(true))
    );
    assert_eq!(captured.wavegen_display_on, None);
}

#[test]
fn display_changes_preserve_setup_gate_state_generation_targets_and_preset() {
    let wavegen = FakeLink::new(vec![
        (
            "*IDN?",
            vec![
                "Keysight Technologies,33521A,MY50002254,1.0",
                "Keysight Technologies,33521A,MY50002254,1.0",
                "Keysight Technologies,33521A,MY50002254,1.0",
            ],
        ),
        ("FUNCtion?", vec!["SINusoid"; 6]),
        ("FREQuency?", vec!["0.5"; 6]),
        ("VOLTage?", vec!["0.36"; 6]),
        ("VOLTage:OFFSet?", vec!["0.18"; 6]),
        ("PHASe?", vec!["0"; 6]),
        ("OUTPut?", vec!["0"; 6]),
        ("OUTPut:SYNC?", vec!["0"; 6]),
        ("DISPlay?", vec!["1", "1", "1", "0", "0", "1"]),
        ("SYSTem:ERRor?", vec!["+0,No error"; 6]),
    ]);
    let (mut bench, updates) = BenchInstruments::start_with_links(Some(Box::new(wavegen)), None);
    let _initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    let preset = BenchPreset::default();
    let stage_generation = bench
        .stage_setup(BenchInstrumentTargets::WavegenOnly, preset)
        .expect("stage wavegen");
    let staged = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(staged.setup_generation, stage_generation);
    assert_eq!(staged.applied_targets, BenchInstrumentTargets::WavegenOnly);
    assert_eq!(staged.applied_preset, Some(preset));
    assert!(matches!(
        staged.wavegen_setup,
        InstrumentSetupState::Staged { .. }
    ));

    let off_generation = bench.set_displays_off().expect("displays off");
    let dark = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(dark.display_generation, off_generation);
    assert_eq!(dark.wavegen_display, InstrumentDisplayState::DarkConfirmed);
    assert_eq!(dark.setup_generation, stage_generation);
    assert_eq!(dark.applied_targets, BenchInstrumentTargets::WavegenOnly);
    assert_eq!(dark.applied_preset, Some(preset));
    assert!(matches!(
        dark.wavegen_setup,
        InstrumentSetupState::Staged { .. }
    ));

    let on_generation = bench.set_displays_on().expect("displays on");
    let restored = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(restored.display_generation, on_generation);
    assert_eq!(restored.wavegen_display, InstrumentDisplayState::Unknown);
    assert_eq!(restored.setup_generation, stage_generation);
    assert_eq!(
        restored.applied_targets,
        BenchInstrumentTargets::WavegenOnly
    );
    assert_eq!(restored.applied_preset, Some(preset));
    assert!(matches!(
        restored.wavegen_setup,
        InstrumentSetupState::Staged { .. }
    ));
    bench.shutdown();
}

#[test]
fn identity_matching_requires_exact_model_token_and_serial() {
    assert!(
        verify_identity_response(
            InstrumentKind::WaveformGenerator,
            "Keysight Technologies,33521A,MY50002254,1.0",
        )
        .is_ok()
    );
    assert!(
        verify_identity_response(
            InstrumentKind::Oscilloscope,
            "Keysight Technologies,DSO-X 2024A,MY51290250,1.0",
        )
        .is_ok()
    );
    for raw in [
        "Keysight Technologies,33521A-X,MY50002254,1.0",
        "Keysight Technologies,33521,MY50002254,1.0",
        "Agilent Technologies,33522A,MY50002254,1.0",
    ] {
        let error = verify_identity_response(InstrumentKind::WaveformGenerator, raw)
            .expect_err("near-miss wavegen model must fail");
        assert!(error.contains("expected model 33521A"), "{error}");
    }
    for raw in [
        "Keysight Technologies,DSO-X 2024,MY51290250,1.0",
        "Keysight Technologies,DSO-X 2024A Plus,MY51290250,1.0",
        "Keysight Technologies,DSO-X 2022A,MY51290250,1.0",
    ] {
        let error = verify_identity_response(InstrumentKind::Oscilloscope, raw)
            .expect_err("near-miss scope model must fail");
        assert!(error.contains("expected model DSO-X 2024A"), "{error}");
    }
    let serial_error = verify_identity_response(
        InstrumentKind::Oscilloscope,
        "Keysight Technologies,DSO-X 2024A,MY51290251,1.0",
    )
    .expect_err("wrong serial must fail");
    assert!(
        serial_error.contains("expected serial MY51290250"),
        "{serial_error}"
    );
}

#[test]
fn activation_failure_reports_partial_or_unconfirmed_rollback() {
    let dirty = InstrumentSnapshot::from([
        (
            AttributeId::WaveformGenerator(WavegenAttribute::OutputOn),
            InstrumentValue::Bool(true),
        ),
        (
            AttributeId::WaveformGenerator(WavegenAttribute::SyncOn),
            InstrumentValue::Bool(true),
        ),
        (
            AttributeId::WaveformGenerator(WavegenAttribute::ErrorQueue),
            InstrumentValue::Text("-113,Undefined header".to_owned()),
        ),
    ]);
    let outcome = activation_failure_outcome("activation failed".to_owned(), Some(dirty));
    match outcome.setup {
        InstrumentSetupState::Failed { message, .. } => {
            assert!(message.contains("activation failed"), "{message}");
            assert!(
                message.contains("output could not be confirmed off"),
                "{message}"
            );
            assert!(
                message.contains("sync could not be confirmed off"),
                "{message}"
            );
            assert!(message.contains("still reported an error"), "{message}");
            assert!(message.contains("Clear the error"), "{message}");
            assert!(!message.contains(';'), "{message}");
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    let lost = activation_failure_outcome("activation failed".to_owned(), None);
    match lost.setup {
        InstrumentSetupState::Failed { message, .. } => {
            assert!(message.contains("link was lost"), "{message}");
        }
        other => panic!("expected Failed, got {other:?}"),
    }
}

#[test]
fn armed_sync_false_confirms_output_on_then_sync_off() {
    let preset = WavegenPreset {
        sync: false,
        ..WavegenPreset::default()
    };
    let commands = build_wavegen_commands(&preset, WavegenOutputMode::ArmedOn { sync: false })
        .expect("sync-off armed commands");
    let out_on = commands
        .iter()
        .position(|command| command == "OUTPut ON")
        .expect("output activation");
    assert!(
        commands[..out_on]
            .iter()
            .any(|command| command == "OUTPut:SYNC OFF")
    );
    assert_eq!(commands[out_on + 1], "OUTPut:SYNC OFF");
    assert!(
        commands.iter().all(|command| command != "OUTPut:SYNC ON"),
        "{commands:?}"
    );
    let mut link = FakeLink::new(vec![
        ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
        ("FUNCtion?", vec!["SINusoid", "SINusoid", "SINusoid"]),
        ("FREQuency?", vec!["0.5", "0.5", "0.5"]),
        ("VOLTage?", vec!["0.36", "0.36", "0.36"]),
        ("VOLTage:OFFSet?", vec!["0.18", "0.18", "0.18"]),
        ("PHASe?", vec!["0", "0", "0"]),
        ("OUTPut?", vec!["0", "0", "1"]),
        ("OUTPut:SYNC?", vec!["0", "0", "0"]),
        ("DISPlay?", vec!["1", "1", "1"]),
        (
            "SYSTem:ERRor?",
            vec!["+0,No error", "+0,No error", "+0,No error"],
        ),
    ]);
    let outcome = apply_wavegen_preset(
        &mut link,
        &preset,
        WavegenOutputMode::ArmedOn { sync: false },
    );
    assert!(matches!(outcome.setup, InstrumentSetupState::Armed { .. }));
    let snapshot = outcome.snapshot.expect("armed snapshot");
    assert_eq!(
        snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::OutputOn)),
        Some(&InstrumentValue::Bool(true))
    );
    assert_eq!(
        snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::SyncOn)),
        Some(&InstrumentValue::Bool(false))
    );
}

struct StatefulTestWavegen {
    writes: Arc<Mutex<Vec<String>>>,
    idn_queries: Arc<AtomicUsize>,
    function: String,
    frequency: String,
    voltage: String,
    offset: String,
    phase: String,
    output_on: bool,
    sync_on: bool,
    display_on: bool,
}

impl StatefulTestWavegen {
    fn new(writes: Arc<Mutex<Vec<String>>>, idn_queries: Arc<AtomicUsize>) -> Self {
        Self {
            writes,
            idn_queries,
            function: "SINusoid".to_owned(),
            frequency: "0.5".to_owned(),
            voltage: "0.36".to_owned(),
            offset: "0.18".to_owned(),
            phase: "0".to_owned(),
            output_on: false,
            sync_on: true,
            display_on: true,
        }
    }
}

impl InstrumentLink for StatefulTestWavegen {
    fn query(&mut self, command: &str) -> Result<String, InstrumentError> {
        match command {
            "*IDN?" => {
                self.idn_queries.fetch_add(1, Ordering::SeqCst);
                Ok("Keysight Technologies,33521A,MY50002254,1.0".to_owned())
            }
            "FUNCtion?" => Ok(self.function.clone()),
            "FREQuency?" => Ok(self.frequency.clone()),
            "VOLTage?" => Ok(self.voltage.clone()),
            "VOLTage:OFFSet?" => Ok(self.offset.clone()),
            "PHASe?" => Ok(self.phase.clone()),
            "OUTPut?" => Ok(if self.output_on { "1" } else { "0" }.to_owned()),
            "OUTPut:SYNC?" => Ok(if self.sync_on { "1" } else { "0" }.to_owned()),
            "DISPlay?" => Ok(if self.display_on { "1" } else { "0" }.to_owned()),
            "SYSTem:ERRor?" => Ok("+0,No error".to_owned()),
            other => Err(InstrumentError::BulkIn {
                context: "unexpected test wavegen query".to_owned(),
                source: other.to_owned(),
            }),
        }
    }

    fn write(&mut self, command: &str) -> Result<(), InstrumentError> {
        self.writes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(command.to_owned());
        if command == "*CLS" {
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("DISPlay ") {
            self.display_on = value.eq_ignore_ascii_case("ON") || value == "1";
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("FUNCtion ") {
            self.function = value.to_owned();
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("FREQuency ") {
            self.frequency = value.to_owned();
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("VOLTage:OFFSet ") {
            self.offset = value.to_owned();
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("VOLTage ") {
            self.voltage = value.to_owned();
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("PHASe ") {
            self.phase = value.to_owned();
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("OUTPut:SYNC ") {
            self.sync_on = value.eq_ignore_ascii_case("ON") || value == "1";
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("OUTPut ") {
            self.output_on = value.eq_ignore_ascii_case("ON") || value == "1";
            return Ok(());
        }
        Ok(())
    }
}

struct BlockingStatefulWavegen {
    inner: StatefulTestWavegen,
    entered: SyncSender<()>,
    release: Receiver<()>,
    blocked: bool,
}

impl InstrumentLink for BlockingStatefulWavegen {
    fn query(&mut self, command: &str) -> Result<String, InstrumentError> {
        if !self.blocked {
            self.blocked = true;
            let _ = self.entered.try_send(());
            let received = self.release.recv();
            assert!(received.is_ok());
        }
        self.inner.query(command)
    }

    fn write(&mut self, command: &str) -> Result<(), InstrumentError> {
        self.inner.write(command)
    }
}

#[test]
fn queued_off_then_on_before_worker_starts_executes_only_latest_on() {
    let writes = Arc::new(Mutex::new(Vec::new()));
    let idn_queries = Arc::new(AtomicUsize::new(0));
    let link = StatefulTestWavegen::new(Arc::clone(&writes), Arc::clone(&idn_queries));
    let start_gate = WorkerStartGate::new();
    let (mut bench, updates) = BenchInstruments::start_with_links_paused(
        Some(Box::new(link)),
        None,
        Arc::clone(&start_gate),
    );
    let off_generation = bench.set_displays_off().expect("queue displays off");
    let on_generation = bench.set_displays_on().expect("queue displays on");
    assert!(off_generation < on_generation);
    start_gate.release();
    let _initial = updates
        .recv_timeout(Duration::from_secs(2))
        .expect("initial update");
    let update = updates
        .recv_timeout(Duration::from_secs(2))
        .expect("coalesced display update");
    assert_eq!(update.display_generation, on_generation);
    assert_eq!(update.wavegen_display, InstrumentDisplayState::Unknown);
    assert!(updates.try_recv().is_err());
    assert!(
        !writes
            .lock()
            .unwrap()
            .iter()
            .any(|command| command == "DISPlay OFF")
    );
    bench.shutdown();
}

#[test]
fn duplicate_queries_coalesce_to_one_hardware_query_while_active() {
    let writes = Arc::new(Mutex::new(Vec::new()));
    let idn_queries = Arc::new(AtomicUsize::new(0));
    let (entered_sender, entered_receiver) = sync_channel(1);
    let (release_sender, release_receiver) = sync_channel(1);
    let release = TestRelease::new(move || {
        let _ = release_sender.send(());
    });
    let link = BlockingStatefulWavegen {
        inner: StatefulTestWavegen::new(Arc::clone(&writes), Arc::clone(&idn_queries)),
        entered: entered_sender,
        release: release_receiver,
        blocked: false,
    };
    let (mut bench, updates) = BenchInstruments::start_with_links(Some(Box::new(link)), None);
    let _initial = updates
        .recv_timeout(Duration::from_secs(2))
        .expect("initial update");
    bench.query_state().expect("queue state query");
    entered_receiver
        .recv_timeout(Duration::from_secs(2))
        .expect("query entered hardware");
    for _ in 0..8 {
        bench
            .query_state()
            .expect("duplicate state query while active");
    }
    release.release();
    let queried = updates
        .recv_timeout(Duration::from_secs(2))
        .expect("query update");
    assert_eq!(queried.wavegen_display, InstrumentDisplayState::Unknown);
    assert!(updates.try_recv().is_err());
    assert_eq!(idn_queries.load(Ordering::SeqCst), 1);
    bench.shutdown();
}

#[test]
fn queued_duplicate_queries_coalesce_before_worker_starts() {
    let writes = Arc::new(Mutex::new(Vec::new()));
    let idn_queries = Arc::new(AtomicUsize::new(0));
    let link = StatefulTestWavegen::new(Arc::clone(&writes), Arc::clone(&idn_queries));
    let start_gate = WorkerStartGate::new();
    let (mut bench, updates) = BenchInstruments::start_with_links_paused(
        Some(Box::new(link)),
        None,
        Arc::clone(&start_gate),
    );
    for _ in 0..6 {
        bench.query_state().expect("queue duplicate query");
    }
    start_gate.release();
    let _initial = updates
        .recv_timeout(Duration::from_secs(2))
        .expect("initial update");
    let _queried = updates
        .recv_timeout(Duration::from_secs(2))
        .expect("coalesced query update");
    assert!(updates.try_recv().is_err());
    assert_eq!(idn_queries.load(Ordering::SeqCst), 1);
    bench.shutdown();
}

#[test]
fn queued_stage_generations_coalesce_to_latest_pending_stage() {
    let writes = Arc::new(Mutex::new(Vec::new()));
    let idn_queries = Arc::new(AtomicUsize::new(0));
    let link = StatefulTestWavegen::new(Arc::clone(&writes), Arc::clone(&idn_queries));
    let start_gate = WorkerStartGate::new();
    let (mut bench, updates) = BenchInstruments::start_with_links_paused(
        Some(Box::new(link)),
        None,
        Arc::clone(&start_gate),
    );
    let mut first_preset = BenchPreset::default();
    first_preset.wavegen.amplitude_vpp = 0.36;
    let mut latest_preset = BenchPreset::default();
    latest_preset.wavegen.amplitude_vpp = 0.5;
    let first_generation = bench
        .stage_setup(BenchInstrumentTargets::WavegenOnly, first_preset)
        .expect("queue first stage");
    let latest_generation = bench
        .stage_setup(BenchInstrumentTargets::WavegenOnly, latest_preset)
        .expect("queue latest stage");
    assert!(first_generation < latest_generation);
    start_gate.release();
    let _initial = updates
        .recv_timeout(Duration::from_secs(2))
        .expect("initial update");
    let staged = updates
        .recv_timeout(Duration::from_secs(2))
        .expect("coalesced stage update");
    assert_eq!(staged.setup_generation, latest_generation);
    assert_eq!(staged.applied_targets, BenchInstrumentTargets::WavegenOnly);
    assert!(
        staged
            .applied_preset
            .as_ref()
            .is_some_and(|preset| preset.wavegen.amplitude_vpp == 0.5)
    );
    assert!(matches!(
        staged.wavegen_setup,
        InstrumentSetupState::Staged { .. }
    ));
    assert!(updates.try_recv().is_err());
    bench.shutdown();
}

#[test]
fn queued_stage_then_arm_executes_only_latest_arm() {
    let writes = Arc::new(Mutex::new(Vec::new()));
    let idn_queries = Arc::new(AtomicUsize::new(0));
    let link = StatefulTestWavegen::new(Arc::clone(&writes), Arc::clone(&idn_queries));
    let start_gate = WorkerStartGate::new();
    let (mut bench, updates) = BenchInstruments::start_with_links_paused(
        Some(Box::new(link)),
        None,
        Arc::clone(&start_gate),
    );
    let preset = BenchPreset::default();
    let stage_generation = bench
        .stage_setup(BenchInstrumentTargets::WavegenOnly, preset)
        .expect("queue stage");
    let arm_generation = bench
        .arm_for_recording(BenchInstrumentTargets::WavegenOnly, preset)
        .expect("queue arm");
    assert!(stage_generation < arm_generation);
    start_gate.release();
    let _initial = updates
        .recv_timeout(Duration::from_secs(2))
        .expect("initial update");
    let armed = updates
        .recv_timeout(Duration::from_secs(2))
        .expect("coalesced arm update");
    assert_eq!(armed.setup_generation, arm_generation);
    assert!(matches!(
        armed.wavegen_setup,
        InstrumentSetupState::Armed { .. }
    ));
    assert!(updates.try_recv().is_err());
    assert!(
        writes
            .lock()
            .unwrap()
            .iter()
            .any(|command| command == "OUTPut ON")
    );
    bench.shutdown();
}

#[test]
fn queued_arm_then_stage_executes_only_latest_stage() {
    let writes = Arc::new(Mutex::new(Vec::new()));
    let idn_queries = Arc::new(AtomicUsize::new(0));
    let link = StatefulTestWavegen::new(Arc::clone(&writes), Arc::clone(&idn_queries));
    let start_gate = WorkerStartGate::new();
    let (mut bench, updates) = BenchInstruments::start_with_links_paused(
        Some(Box::new(link)),
        None,
        Arc::clone(&start_gate),
    );
    let preset = BenchPreset::default();
    let arm_generation = bench
        .arm_for_recording(BenchInstrumentTargets::WavegenOnly, preset)
        .expect("queue arm");
    let stage_generation = bench
        .stage_setup(BenchInstrumentTargets::WavegenOnly, preset)
        .expect("queue stage");
    assert!(arm_generation < stage_generation);
    start_gate.release();
    let _initial = updates
        .recv_timeout(Duration::from_secs(2))
        .expect("initial update");
    let staged = updates
        .recv_timeout(Duration::from_secs(2))
        .expect("coalesced stage update");
    assert_eq!(staged.setup_generation, stage_generation);
    assert!(matches!(
        staged.wavegen_setup,
        InstrumentSetupState::Staged { .. }
    ));
    assert!(updates.try_recv().is_err());
    assert!(
        !writes
            .lock()
            .unwrap()
            .iter()
            .any(|command| command == "OUTPut ON")
    );
    bench.shutdown();
}

#[test]
fn queued_seed_captures_merge_first_some_wins_per_field() {
    let start_gate = WorkerStartGate::new();
    let (mut bench, updates) =
        BenchInstruments::start_with_links_paused(None, None, Arc::clone(&start_gate));
    bench
        .seed_captures(CapturedDisplaySettings {
            wavegen_display_on: Some(false),
            scope_waveform_intensity: Some(60),
            scope_labels_on: None,
            scope_ch4_display_on: Some(false),
        })
        .expect("queue first seed");
    bench
        .seed_captures(CapturedDisplaySettings {
            wavegen_display_on: Some(true),
            scope_waveform_intensity: Some(75),
            scope_labels_on: Some(true),
            scope_ch4_display_on: Some(true),
        })
        .expect("queue second seed");
    start_gate.release();
    let _initial = updates
        .recv_timeout(Duration::from_secs(2))
        .expect("initial update");
    let seeded = updates
        .recv_timeout(Duration::from_secs(2))
        .expect("merged seed update");
    assert_eq!(
        seeded.captured,
        CapturedDisplaySettings {
            wavegen_display_on: Some(false),
            scope_waveform_intensity: Some(60),
            scope_labels_on: Some(true),
            scope_ch4_display_on: Some(false),
        }
    );
    assert!(updates.try_recv().is_err());
    bench.shutdown();
}

#[test]
fn display_duplicates_and_opposite_intents_coalesce_while_off_is_blocked() {
    let writes = Arc::new(Mutex::new(Vec::new()));
    let idn_queries = Arc::new(AtomicUsize::new(0));
    let (entered_sender, entered_receiver) = sync_channel(1);
    let (release_sender, release_receiver) = sync_channel(1);
    let release = TestRelease::new(move || {
        let _ = release_sender.send(());
    });
    let link = BlockingStatefulWavegen {
        inner: StatefulTestWavegen::new(Arc::clone(&writes), Arc::clone(&idn_queries)),
        entered: entered_sender,
        release: release_receiver,
        blocked: false,
    };
    let (mut bench, updates) = BenchInstruments::start_with_links(Some(Box::new(link)), None);
    let _initial = updates
        .recv_timeout(Duration::from_secs(2))
        .expect("initial update");
    let off_generation = bench.set_displays_off().expect("queue displays off");
    entered_receiver
        .recv_timeout(Duration::from_secs(2))
        .expect("off entered hardware");
    assert_eq!(
        bench.set_displays_off().expect("duplicate off"),
        off_generation
    );
    let on_generation = bench.set_displays_on().expect("queue opposite on");
    assert!(on_generation > off_generation);
    assert_eq!(
        bench.set_displays_on().expect("duplicate pending on"),
        on_generation
    );
    assert_eq!(
        bench
            .set_displays_off()
            .expect("off cancels pending opposite"),
        off_generation
    );
    release.release();
    let dark = updates
        .recv_timeout(Duration::from_secs(2))
        .expect("dark update");
    assert_eq!(dark.display_generation, off_generation);
    assert_eq!(dark.wavegen_display, InstrumentDisplayState::DarkConfirmed);
    assert!(updates.try_recv().is_err());
    let fresh_on = bench.set_displays_on().expect("queue fresh on");
    assert!(fresh_on > on_generation);
    let restored = updates
        .recv_timeout(Duration::from_secs(2))
        .expect("restored update");
    assert_eq!(restored.display_generation, fresh_on);
    assert_eq!(restored.wavegen_display, InstrumentDisplayState::Unknown);
    bench.shutdown();
}

#[test]
fn concurrent_display_senders_preserve_generation_order_and_single_pending_intent() {
    let writes = Arc::new(Mutex::new(Vec::new()));
    let idn_queries = Arc::new(AtomicUsize::new(0));
    let link = StatefulTestWavegen::new(Arc::clone(&writes), Arc::clone(&idn_queries));
    let start_gate = WorkerStartGate::new();
    let (mut bench, updates) = BenchInstruments::start_with_links_paused(
        Some(Box::new(link)),
        None,
        Arc::clone(&start_gate),
    );
    let barrier = std::sync::Barrier::new(8);
    let generations = Arc::new(Mutex::new(Vec::new()));
    thread::scope(|scope| {
        for thread_index in 0..8 {
            let bench_ref = &bench;
            let barrier_ref = &barrier;
            let generations_ref = Arc::clone(&generations);
            scope.spawn(move || {
                barrier_ref.wait();
                let mut local = Vec::new();
                for step in 0..32 {
                    let generation = if (thread_index + step) % 3 == 0 {
                        bench_ref.set_displays_on().expect("concurrent displays on")
                    } else {
                        bench_ref
                            .set_displays_off()
                            .expect("concurrent displays off")
                    };
                    local.push(generation);
                }
                generations_ref
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .extend(local);
            });
        }
    });
    let final_off = bench.set_displays_off().expect("final displays off");
    let mut all_generations = generations
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    all_generations.push(final_off);
    let maximum_generation = *all_generations.iter().max().expect("allocated generations");
    assert!(all_generations.iter().all(|generation| *generation > 0));
    start_gate.release();
    let _initial = updates
        .recv_timeout(Duration::from_secs(2))
        .expect("initial update");
    let update = updates
        .recv_timeout(Duration::from_secs(2))
        .expect("coalesced final display update");
    assert_eq!(update.display_generation, maximum_generation);
    assert_eq!(
        update.wavegen_display,
        InstrumentDisplayState::DarkConfirmed
    );
    assert!(updates.try_recv().is_err());
    bench.shutdown();
}

#[test]
fn bench_state_owner_versions_updates_and_records_typed_delivery_errors() {
    let (state, receiver) = BenchStateOwner::new(BenchInstrumentsUpdate::default());
    assert_eq!(state.version(), 0);
    assert_eq!(state.publish(BenchInstrumentsUpdate::default()), Ok(1));
    assert_eq!(state.version(), 1);
    for expected in 2..=(UPDATE_CHANNEL_CAPACITY as u64) {
        assert_eq!(
            state.publish(BenchInstrumentsUpdate::default()),
            Ok(expected)
        );
    }
    let latest = BenchInstrumentsUpdate {
        lvdt_channel: ScopeChannel::Two,
        ..BenchInstrumentsUpdate::default()
    };
    assert_eq!(state.publish(latest), Err(UpdateDeliveryError::Dropped));
    assert_eq!(state.delivery_error_counts(), (1, 0));
    assert_eq!(state.snapshot().lvdt_channel, ScopeChannel::Two);
    assert_eq!(state.version(), UPDATE_CHANNEL_CAPACITY as u64 + 1);
    drop(receiver);
    assert_eq!(
        state.publish(BenchInstrumentsUpdate::default()),
        Err(UpdateDeliveryError::Closed)
    );
    assert_eq!(state.delivery_error_counts(), (1, 1));
    assert_eq!(state.version(), UPDATE_CHANNEL_CAPACITY as u64 + 2);
}

struct ProbeLink;

impl InstrumentLink for ProbeLink {
    fn query(&mut self, command: &str) -> Result<String, InstrumentError> {
        Ok(match command {
            "*IDN?" => "Keysight Technologies,33521A,MY50002254,1.0".to_owned(),
            "FUNCtion?" => "SINusoid".to_owned(),
            "FREQuency?" => "0.5".to_owned(),
            "VOLTage?" => "0.36".to_owned(),
            "VOLTage:OFFSet?" => "0.18".to_owned(),
            "PHASe?" => "0".to_owned(),
            "OUTPut?" => "0".to_owned(),
            "OUTPut:SYNC?" => "1".to_owned(),
            "DISPlay?" => "1".to_owned(),
            "SYSTem:ERRor?" => "+0,No error".to_owned(),
            _ => "0".to_owned(),
        })
    }

    fn write(&mut self, _command: &str) -> Result<(), InstrumentError> {
        Ok(())
    }
}

struct ProbeBackend {
    entries: Vec<UsbDiscoveryEntry>,
    link: Option<Box<dyn InstrumentLink>>,
}

impl BenchUsbBackend for ProbeBackend {
    fn enumerate(&mut self) -> Result<Vec<UsbDiscoveryEntry>, DiscoveryFailure> {
        Ok(std::mem::take(&mut self.entries))
    }

    fn open_link(
        &mut self,
        _device: &UsbDeviceDescriptor,
    ) -> Result<Box<dyn InstrumentLink>, DiscoveryFailure> {
        self.link
            .take()
            .ok_or_else(|| DiscoveryFailure::OpenFailed {
                bus: 1,
                address: 4,
                error: "no scripted probe link".to_owned().into(),
            })
    }

    fn selected_endpoints(
        &mut self,
        _device: &UsbDeviceDescriptor,
    ) -> Result<Option<UsbtmcEndpoints>, DiscoveryFailure> {
        Ok(Some(UsbtmcEndpoints {
            configuration: 1,
            interface: 0,
            setting: 0,
            bulk_in: 0x81,
            bulk_out: 0x02,
        }))
    }
}

#[test]
fn bench_probe_report_uses_backend_and_instrument_link() {
    let mut backend = ProbeBackend {
        entries: vec![
            UsbDiscoveryEntry::Device(UsbDeviceDescriptor {
                key: usb_key(1, 4),
                vendor_id: KEYSIGHT_USB_VID,
                product_id: 0x2e3a,
            }),
            usb_device_entry(1, 5, 0x05e3),
        ],
        link: Some(Box::new(ProbeLink)),
    };
    let lines = probe_report_with_backend(&mut backend);
    assert_eq!(lines[0], "keysight bus=1 address=4 product_id=0x2e3a");
    assert_eq!(
        lines[1],
        "  selected usbtmc config=1 interface=0 setting=0 bulk_in=0x81 bulk_out=0x02"
    );
    assert_eq!(lines[2], "  open/claim ok");
    assert_eq!(
        lines[3],
        "  *IDN? -> \"Keysight Technologies,33521A,MY50002254,1.0\""
    );
    assert_eq!(lines[4], "  identified=waveform generator");
    assert!(lines.iter().any(|line| line.contains("query function ->")));
    assert!(
        lines
            .iter()
            .any(|line| line.contains("probe OUTPut:LOAD? ->"))
    );
}

#[test]
fn wavegen_display_change_ignores_error_queue_drift() {
    let mut link = FakeLink::new(vec![
        ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
        ("FUNCtion?", vec!["SINusoid", "SINusoid"]),
        ("FREQuency?", vec!["0.5", "0.5"]),
        ("VOLTage?", vec!["0.36", "0.36"]),
        ("VOLTage:OFFSet?", vec!["0.18", "0.18"]),
        ("PHASe?", vec!["0", "0"]),
        ("OUTPut?", vec!["0", "0"]),
        ("OUTPut:SYNC?", vec!["1", "1"]),
        ("DISPlay?", vec!["1", "0"]),
        (
            "SYSTem:ERRor?",
            vec!["+0,No error", "-113,Undefined header"],
        ),
    ]);
    let mut captured = CapturedDisplaySettings::default();
    let outcome = apply_wavegen_displays(&mut link, false, &mut captured);
    assert_eq!(outcome.display, InstrumentDisplayState::DarkConfirmed);
    assert_eq!(captured.wavegen_display_on, Some(true));
    assert_eq!(link.written, vec!["DISPlay OFF".to_string()]);
}

#[test]
fn scope_preset_readback_uses_tight_tolerances() {
    let accepted = |scale: &str, timebase: &str| {
        let mut before_link = scope_link("1", "0.2", "75", "1");
        let before =
            blanket_snapshot(&mut before_link, InstrumentKind::Oscilloscope).expect("before");
        let mut after_link = FakeLink::new(vec![
            (":CHANnel4:DISPlay?", vec!["1"]),
            (":CHANnel4:SCALe?", vec![scale]),
            (":CHANnel4:COUPling?", vec!["DC"]),
            (":TIMebase:SCALe?", vec![timebase]),
            (":DISPlay:INTensity:WAVeform?", vec!["75"]),
            (":DISPlay:LABel?", vec!["1"]),
        ]);
        apply_scope_preset_with_before(&mut after_link, &ScopePreset::default(), before)
    };
    assert!(matches!(
        accepted("0.2035", "0.509").setup,
        InstrumentSetupState::Staged { .. }
    ));
    let scale_rejected = accepted("0.2041", "0.5");
    match scale_rejected.setup {
        InstrumentSetupState::Failed {
            technical_detail, ..
        } => assert!(
            technical_detail.contains("channel 4 scale"),
            "{technical_detail}"
        ),
        other => panic!("expected scale rejection, got {other:?}"),
    }
    let timebase_rejected = accepted("0.2", "0.512");
    match timebase_rejected.setup {
        InstrumentSetupState::Failed {
            technical_detail, ..
        } => assert!(technical_detail.contains("timebase"), "{technical_detail}"),
        other => panic!("expected timebase rejection, got {other:?}"),
    }
}

#[test]
fn wavegen_snapshot_readback_uses_tight_tolerances() {
    let snapshot = |frequency: f64, amplitude: f64, offset: f64, phase: f64| {
        InstrumentSnapshot::from([
            (
                AttributeId::WaveformGenerator(WavegenAttribute::Function),
                InstrumentValue::Text("SINusoid".to_owned()),
            ),
            (
                AttributeId::WaveformGenerator(WavegenAttribute::FrequencyHz),
                InstrumentValue::F64(frequency),
            ),
            (
                AttributeId::WaveformGenerator(WavegenAttribute::VoltageVpp),
                InstrumentValue::F64(amplitude),
            ),
            (
                AttributeId::WaveformGenerator(WavegenAttribute::OffsetV),
                InstrumentValue::F64(offset),
            ),
            (
                AttributeId::WaveformGenerator(WavegenAttribute::PhaseDeg),
                InstrumentValue::F64(phase),
            ),
            (
                AttributeId::WaveformGenerator(WavegenAttribute::OutputOn),
                InstrumentValue::Bool(false),
            ),
            (
                AttributeId::WaveformGenerator(WavegenAttribute::SyncOn),
                InstrumentValue::Bool(false),
            ),
            (
                AttributeId::WaveformGenerator(WavegenAttribute::ErrorQueue),
                InstrumentValue::Text("+0,No error".to_owned()),
            ),
        ])
    };
    let preset = WavegenPreset::default();
    let before = snapshot(0.5, 0.36, 0.18, 0.0);
    let near = snapshot(0.5004, 0.3617, 0.1808, 0.09);
    assert!(
        verify_wavegen_snapshot(&before, &near, &preset, false, false).is_ok(),
        "readback just inside tolerances must pass"
    );
    for (label, after) in [
        ("frequency", snapshot(0.5006, 0.36, 0.18, 0.0)),
        ("amplitude", snapshot(0.5, 0.3619, 0.18, 0.0)),
        ("offset", snapshot(0.5, 0.36, 0.181, 0.0)),
        ("phase", snapshot(0.5, 0.36, 0.18, 0.11)),
    ] {
        let failure = verify_wavegen_snapshot(&before, &after, &preset, false, false)
            .expect_err("out-of-tolerance readback must fail");
        assert!(
            failure.technical_detail.contains(label),
            "{label}: {}",
            failure.technical_detail
        );
    }
}

#[test]
fn lvdt_measurement_marks_transport_failure_and_rejects_off_channel_without_dropping_link() {
    let mut failure_link = FakeLink::new(vec![
        (
            "*IDN?",
            vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"],
        ),
        (":CHANnel4:DISPlay?", vec!["1"]),
        (":CHANnel4:COUPling?", vec!["DC"]),
    ]);
    let error = measure_scope_lvdt(&mut failure_link, ScopeChannel::Four)
        .expect_err("missing measurement response must fail");
    assert!(error.link_failed);
    let mut off_link = FakeLink::new(vec![
        (
            "*IDN?",
            vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"],
        ),
        (":CHANnel4:DISPlay?", vec!["0"]),
    ]);
    let error =
        measure_scope_lvdt(&mut off_link, ScopeChannel::Four).expect_err("off channel is rejected");
    assert!(!error.link_failed);
    assert!(error.failure.user_message().contains("switched off"));
}

fn stageable_scope_script(extra_display: Vec<&str>) -> FakeLink {
    let mut displays = vec!["1", "1"];
    displays.extend(extra_display);
    FakeLink::new(vec![
        (
            "*IDN?",
            vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"; 3],
        ),
        (":CHANnel4:DISPlay?", displays),
        (":CHANnel4:SCALe?", vec!["0.5", "0.2"]),
        (":CHANnel4:COUPling?", vec!["DC", "DC", "DC"]),
        (":TIMebase:SCALe?", vec!["1.0", "0.5"]),
        (":DISPlay:INTensity:WAVeform?", vec!["75", "75"]),
        (":DISPlay:LABel?", vec!["1", "1"]),
    ])
}

#[test]
fn lvdt_link_failure_disconnects_scope_and_invalidates_setup() {
    let (bench, updates) = BenchInstruments::start_with_links(
        None,
        Some(Box::new(stageable_scope_script(Vec::new()))),
    );
    let _initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    let preset = BenchPreset::default();
    bench
        .stage_setup(BenchInstrumentTargets::ScopeOnly, preset)
        .expect("stage scope");
    let staged = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(matches!(
        staged.scope_setup,
        InstrumentSetupState::Staged { .. }
    ));
    bench
        .measure_lvdt(ScopeChannel::Four)
        .expect("queue lvdt measurement");
    let after = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(matches!(after.lvdt, LvdtReading::Failed { .. }));
    assert_eq!(after.scope_display, InstrumentDisplayState::Unreachable);
    assert!(after.scope_snapshot.is_none());
    assert!(matches!(
        after.scope_setup,
        InstrumentSetupState::Failed { ref message, .. }
            if message.contains("connection was lost")
    ));
}

#[test]
fn lvdt_channel_off_failure_keeps_link_and_recovers_on_retry() {
    let (bench, updates) = BenchInstruments::start_with_links(
        None,
        Some(Box::new(FakeLink::new(vec![
            (
                "*IDN?",
                vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"; 3],
            ),
            (":CHANnel4:DISPlay?", vec!["1", "1", "0", "1"]),
            (":CHANnel4:SCALe?", vec!["0.5", "0.2"]),
            (":CHANnel4:COUPling?", vec!["DC", "DC", "DC"]),
            (":TIMebase:SCALe?", vec!["1.0", "0.5"]),
            (":DISPlay:INTensity:WAVeform?", vec!["75", "75"]),
            (":DISPlay:LABel?", vec!["1", "1"]),
            (":MEASure:VAVerage? CHANnel4", vec!["+1.250000E+00"]),
            (":MEASure:VPP? CHANnel4", vec!["+2.500000E-01"]),
        ]))),
    );
    let _initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    bench
        .stage_setup(BenchInstrumentTargets::ScopeOnly, BenchPreset::default())
        .expect("stage scope");
    let staged = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    bench
        .measure_lvdt(ScopeChannel::Four)
        .expect("queue rejected lvdt measurement");
    let rejected = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(rejected.scope_setup, staged.scope_setup);
    assert_eq!(rejected.scope_display, staged.scope_display);
    assert_eq!(rejected.scope_snapshot, staged.scope_snapshot);
    assert!(matches!(
        rejected.lvdt,
        LvdtReading::Failed { ref message, .. } if message.contains("switched off")
    ));
    bench
        .measure_lvdt(ScopeChannel::Four)
        .expect("queue retry lvdt measurement");
    let measured = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    match measured.lvdt {
        LvdtReading::Measured {
            mean_voltage_v,
            peak_to_peak_voltage_v,
            ..
        } => {
            assert!((mean_voltage_v - 1.25).abs() < 1e-12);
            assert_eq!(
                peak_to_peak_voltage_v.map(|value| (value - 0.25).abs() < 1e-12),
                Some(true)
            );
        }
        other => panic!("expected measured LVDT reading, got {other:?}"),
    }
    assert_eq!(measured.scope_setup, staged.scope_setup);
}

#[test]
fn worker_setup_outcome_preserves_non_target_instrument_state() {
    let scope = FakeLink::new(vec![
        (
            "*IDN?",
            vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"],
        ),
        (":CHANnel4:DISPlay?", vec!["1", "1"]),
        (":CHANnel4:SCALe?", vec!["0.5", "0.2"]),
        (":CHANnel4:COUPling?", vec!["DC", "DC"]),
        (":TIMebase:SCALe?", vec!["1.0", "0.5"]),
        (":DISPlay:INTensity:WAVeform?", vec!["75", "75"]),
        (":DISPlay:LABel?", vec!["1", "1"]),
    ]);
    let wavegen = FakeLink::new(vec![
        ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
        ("FUNCtion?", vec!["SINusoid", "SINusoid"]),
        ("FREQuency?", vec!["0.5", "0.5"]),
        ("VOLTage?", vec!["0.36", "0.36"]),
        ("VOLTage:OFFSet?", vec!["0.18", "0.18"]),
        ("PHASe?", vec!["0", "0"]),
        ("OUTPut?", vec!["0", "0"]),
        ("OUTPut:SYNC?", vec!["0", "0"]),
        ("DISPlay?", vec!["1", "1"]),
        ("SYSTem:ERRor?", vec!["+0,No error", "+0,No error"]),
    ]);
    let (bench, updates) =
        BenchInstruments::start_with_links(Some(Box::new(wavegen)), Some(Box::new(scope)));
    let _initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    let preset = BenchPreset::default();
    bench
        .stage_setup(BenchInstrumentTargets::ScopeOnly, preset)
        .expect("stage scope only");
    let scope_staged = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(matches!(
        scope_staged.scope_setup,
        InstrumentSetupState::Staged { .. }
    ));
    assert_eq!(scope_staged.wavegen_setup, InstrumentSetupState::Idle);
    bench
        .stage_setup(BenchInstrumentTargets::WavegenOnly, preset)
        .expect("stage wavegen only");
    let wavegen_staged = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(matches!(
        wavegen_staged.scope_setup,
        InstrumentSetupState::Staged { .. }
    ));
    assert!(matches!(
        wavegen_staged.wavegen_setup,
        InstrumentSetupState::Staged { .. }
    ));
    assert_eq!(wavegen_staged.scope_snapshot, scope_staged.scope_snapshot);
    assert_eq!(
        wavegen_staged.applied_targets,
        BenchInstrumentTargets::WavegenOnly
    );
}

#[test]
fn failed_wavegen_setup_clears_stale_snapshot_and_dark_confirmation() {
    let wavegen = FakeLink::new(vec![
        (
            "*IDN?",
            vec!["Keysight Technologies,33521A,MY50002254,1.0"; 2],
        ),
        ("FUNCtion?", vec!["SINusoid"; 3]),
        ("FREQuency?", vec!["0.5"; 3]),
        ("VOLTage?", vec!["0.36"; 3]),
        ("VOLTage:OFFSet?", vec!["0.18"; 3]),
        ("PHASe?", vec!["0"; 3]),
        ("OUTPut?", vec!["0"; 3]),
        ("OUTPut:SYNC?", vec!["1"; 3]),
        ("DISPlay?", vec!["1", "0", "0"]),
        ("SYSTem:ERRor?", vec!["+0,No error"; 3]),
    ]);
    let (mut bench, updates) = BenchInstruments::start_with_links(Some(Box::new(wavegen)), None);
    let _initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    bench.set_displays_off().expect("darken wavegen");
    let dark = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(dark.wavegen_display, InstrumentDisplayState::DarkConfirmed);
    assert!(dark.wavegen_snapshot.is_some());

    let generation = bench
        .stage_setup(BenchInstrumentTargets::WavegenOnly, BenchPreset::default())
        .expect("stage wavegen");
    let failed = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(failed.setup_generation, generation);
    assert!(matches!(
        failed.wavegen_setup,
        InstrumentSetupState::Failed { ref message, .. }
            if message.contains("stopped responding after applying the preset")
    ));
    assert!(
        failed.wavegen_snapshot.is_none(),
        "failed setup must not retain the preflight snapshot"
    );
    assert!(
        matches!(
            failed.wavegen_display,
            InstrumentDisplayState::Failed { .. }
        ),
        "disconnected instrument must not stay DarkConfirmed: {:?}",
        failed.wavegen_display
    );
    assert_eq!(failed.applied_targets, BenchInstrumentTargets::None);
    assert!(failed.applied_preset.is_none());
    bench.shutdown();
}

#[test]
fn failed_scope_setup_clears_stale_snapshot_and_blank_confirmation() {
    let scope = FakeLink::new(vec![
        (
            "*IDN?",
            vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"; 2],
        ),
        (":CHANnel4:DISPlay?", vec!["1", "0", "0"]),
        (":CHANnel4:SCALe?", vec!["0.2"; 3]),
        (":CHANnel4:COUPling?", vec!["DC"; 3]),
        (":TIMebase:SCALe?", vec!["0.5"; 3]),
        (":DISPlay:INTensity:WAVeform?", vec!["75", "0", "0"]),
        (":DISPlay:LABel?", vec!["1", "0", "0"]),
    ]);
    let (mut bench, updates) = BenchInstruments::start_with_links(None, Some(Box::new(scope)));
    let _initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    bench.set_displays_off().expect("blank scope");
    let blanked = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(
        blanked.scope_display,
        InstrumentDisplayState::BlankedConfirmed
    );
    assert!(blanked.scope_snapshot.is_some());

    let generation = bench
        .stage_setup(BenchInstrumentTargets::ScopeOnly, BenchPreset::default())
        .expect("stage scope");
    let failed = updates.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(failed.setup_generation, generation);
    assert!(matches!(
        failed.scope_setup,
        InstrumentSetupState::Failed { ref message, .. }
            if message.contains("stopped responding after applying the preset")
    ));
    assert!(
        failed.scope_snapshot.is_none(),
        "failed setup must not retain the preflight snapshot"
    );
    assert!(
        matches!(failed.scope_display, InstrumentDisplayState::Failed { .. }),
        "disconnected instrument must not stay BlankedConfirmed: {:?}",
        failed.scope_display
    );
    assert_eq!(failed.applied_targets, BenchInstrumentTargets::None);
    assert!(failed.applied_preset.is_none());
    bench.shutdown();
}

#[test]
fn failed_atomic_setup_drops_link_and_clears_preflight_snapshot() {
    let link = FakeLink::new(vec![
        ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
        ("FUNCtion?", vec!["SINusoid"]),
        ("FREQuency?", vec!["0.5"]),
        ("VOLTage?", vec!["0.36"]),
        ("VOLTage:OFFSet?", vec!["0.18"]),
        ("PHASe?", vec!["0"]),
        ("OUTPut?", vec!["0"]),
        ("OUTPut:SYNC?", vec!["1"]),
        ("DISPlay?", vec!["0"]),
        ("SYSTem:ERRor?", vec!["+0,No error"]),
    ]);
    let mut wavegen = WorkerInstrument::connected(Box::new(link), None);
    let mut scope = WorkerInstrument::disconnected();
    let mut usb = FakeBenchUsb::new(Vec::new(), Vec::new());
    let outcome = crate::bench::setup::execute_atomic_bench_setup(
        &mut usb,
        &mut wavegen,
        &mut scope,
        false,
        BenchInstrumentTargets::WavegenOnly,
        BenchPreset::default(),
        WavegenOutputMode::StagedOff,
    );
    assert!(matches!(
        outcome.wavegen_setup,
        InstrumentSetupState::Failed { .. }
    ));
    assert!(outcome.wavegen_snapshot.is_none());
    assert!(!wavegen.present(), "failed setup must drop the link");
    assert_eq!(outcome.applied_targets, BenchInstrumentTargets::None);
    let display = crate::bench::display::reconcile_display_after_setup(
        InstrumentKind::WaveformGenerator,
        &InstrumentDisplayState::DarkConfirmed,
        &outcome.wavegen_setup,
        &outcome.wavegen_snapshot,
    );
    assert!(matches!(display, InstrumentDisplayState::Failed { .. }));
}

#[test]
fn failed_or_unreachable_setup_overrides_display_confirmation_even_with_snapshot() {
    let wavegen_snapshot = InstrumentSnapshot::from([(
        AttributeId::WaveformGenerator(WavegenAttribute::DisplayOn),
        InstrumentValue::Bool(false),
    )]);
    let scope_snapshot = InstrumentSnapshot::from([
        (
            AttributeId::Oscilloscope(ScopeAttribute::Ch4DisplayOn),
            InstrumentValue::Bool(false),
        ),
        (
            AttributeId::Oscilloscope(ScopeAttribute::WaveformIntensity),
            InstrumentValue::U64(0),
        ),
        (
            AttributeId::Oscilloscope(ScopeAttribute::LabelsOn),
            InstrumentValue::Bool(false),
        ),
    ]);
    let failed = InstrumentSetupState::Failed {
        message: "setup failed".to_owned(),
        technical_detail: "detail".to_owned(),
    };
    assert_eq!(
        crate::bench::display::reconcile_display_after_setup(
            InstrumentKind::WaveformGenerator,
            &InstrumentDisplayState::DarkConfirmed,
            &failed,
            &Some(wavegen_snapshot.clone()),
        ),
        InstrumentDisplayState::Failed {
            message: "setup failed".to_owned(),
        }
    );
    assert_eq!(
        crate::bench::display::reconcile_display_after_setup(
            InstrumentKind::Oscilloscope,
            &InstrumentDisplayState::BlankedConfirmed,
            &failed,
            &Some(scope_snapshot.clone()),
        ),
        InstrumentDisplayState::Failed {
            message: "setup failed".to_owned(),
        }
    );
    assert_eq!(
        crate::bench::display::reconcile_display_after_setup(
            InstrumentKind::Oscilloscope,
            &InstrumentDisplayState::BlankedConfirmed,
            &InstrumentSetupState::Unreachable,
            &Some(scope_snapshot),
        ),
        InstrumentDisplayState::Unreachable
    );
    assert_eq!(
        crate::bench::display::reconcile_display_after_setup(
            InstrumentKind::WaveformGenerator,
            &InstrumentDisplayState::DarkConfirmed,
            &InstrumentSetupState::Staged { applied_unix_ms: 1 },
            &Some(wavegen_snapshot),
        ),
        InstrumentDisplayState::DarkConfirmed
    );
}
