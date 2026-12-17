use crate::*;

pub(crate) fn bench_piezo_card(
    capture: &CaptureWindow,
    s: &Snapshot,
    p: ui_design::Palette,
    preferences: &settings::Settings,
    cx: &mut Context<'_, CaptureWindow>,
) -> Stateful<Div> {
    let bench = super::super::actions::cached_bench_state(&capture.supervisor);
    let targets = capture.effective_bench_targets();
    let preset = preferences.bench_preset();
    let actions_blocked = capture.close_state.borrow().blocks_actions();
    let recording_busy = capture.command_state.recording_active() == Some(true)
        || capture.supervisor.is_recording_preparation_active()
        || capture.supervisor.calibrated_recording().is_active();
    let camera_running = matches!(s.phase, Phase::Running) && s.source == Some(Source::Camera);
    let bench_enabled = !actions_blocked && !recording_busy;
    let piezo = s.diagnostics.as_ref().map(|diagnostics| &diagnostics.piezo);
    let piezo_port = piezo
        .and_then(|piezo| piezo.port.as_deref())
        .unwrap_or("the piezo serial port");
    let (piezo_label, piezo_detail, piezo_color) = match piezo.and_then(|piezo| piezo.phase) {
        Some(capture_protocol::wire::PiezoPhase::Streaming) => (
            "Streaming".to_owned(),
            format!(
                "{} on {piezo_port}.",
                ui_design::format_count(
                    piezo.and_then(|piezo| piezo.samples_received),
                    ui_design::CountUnit::Samples
                ),
            ),
            p.success,
        ),
        Some(capture_protocol::wire::PiezoPhase::Connecting) => (
            "Connecting".to_owned(),
            format!("Opening {piezo_port} and waiting for the piezo to report ready."),
            p.warning,
        ),
        Some(capture_protocol::wire::PiezoPhase::Failed) => (
            "Failed".to_owned(),
            piezo
                .and_then(|piezo| piezo.message.as_deref())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    "The piezo device could not be opened. Check the USB connection, then reconnect."
                        .to_owned()
                }),
            p.danger,
        ),
        Some(capture_protocol::wire::PiezoPhase::Absent) | None => (
            "Not found".to_owned(),
            if camera_running {
                "No piezo serial device is available on USB. Check the cable and dock, then click Reconnect Piezo."
                    .to_owned()
            } else {
                "Start the camera preview, then click Reconnect Piezo to search for the piezo device."
                    .to_owned()
            },
            p.warning,
        ),
    };
    let wavegen_status = if targets.includes_wavegen() {
        match &bench.wavegen_setup {
            native_instruments::InstrumentSetupState::Idle => {
                ("Waiting for wavegen".to_owned(), p.secondary)
            }
            native_instruments::InstrumentSetupState::Staged { .. } => {
                ("Staged, output off".to_owned(), p.success)
            }
            native_instruments::InstrumentSetupState::Armed { .. } => {
                ("Armed, output on".to_owned(), p.accent)
            }
            native_instruments::InstrumentSetupState::Unreachable => {
                ("Not found on USB".to_owned(), p.warning)
            }
            native_instruments::InstrumentSetupState::Failed { message, .. } => (
                ui_design::concise_instrument_message("Waveform generator", &message),
                p.danger,
            ),
        }
    } else {
        ("Not active".to_owned(), p.secondary)
    };
    let scope_status = if targets.includes_scope() {
        match &bench.scope_setup {
            native_instruments::InstrumentSetupState::Idle => {
                ("Waiting for scope".to_owned(), p.secondary)
            }
            native_instruments::InstrumentSetupState::Staged { .. }
            | native_instruments::InstrumentSetupState::Armed { .. } => {
                ("Settings verified".to_owned(), p.success)
            }
            native_instruments::InstrumentSetupState::Unreachable => {
                ("Not found on USB".to_owned(), p.warning)
            }
            native_instruments::InstrumentSetupState::Failed { message, .. } => (
                ui_design::concise_instrument_message("Oscilloscope", &message),
                p.danger,
            ),
        }
    } else {
        ("Not active".to_owned(), p.secondary)
    };
    let piezo_enabled = piezo_reconnect_enabled(camera_running, recording_busy, actions_blocked);
    let piezo_description = if piezo_enabled {
        "Search USB again for the piezo serial device and restart contact sampling."
    } else if !camera_running {
        "Start the camera preview to reconnect the piezo."
    } else {
        "Stop recording or calibration before reconnecting the piezo."
    };
    let bench_description = if bench_enabled {
        "Connect the instrument over USB and apply the saved settings."
    } else {
        "Stop recording or calibration before changing bench settings."
    };
    let status_block = |label: String, detail: String, color: u32| {
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(color))
                    .child(label),
            )
            .child(quiet_caption(detail, p))
    };
    design_controls::titled_pane(
        "bench-piezo-pane",
        "Bench and piezo",
        card_title("Bench and Piezo"),
        p,
    )
    .child(section_label("PIEZO CONTACT", p))
    .child(status_block(piezo_label, piezo_detail, piezo_color))
    .child(
        design_controls::control_button_listener(
            "reconnect-piezo",
            "Reconnect Piezo",
            p,
            ui_design::ButtonTone::Secondary,
            cx.listener(|this, _, _, cx| this.reconnect_piezo(cx)),
            piezo_enabled,
        )
        .w_full()
        .aria_description(piezo_description),
    )
    .child(section_label("WAVEFORM GENERATOR", p))
    .child(status_block(
        wavegen_status.0,
        format!(
            "Keysight 33521A. {}.",
            ensure_sentence_period(&preset.wavegen.summary())
        ),
        wavegen_status.1,
    ))
    .child(
        design_controls::control_button_listener(
            "bench-apply-wavegen",
            "Apply Wavegen Settings",
            p,
            ui_design::ButtonTone::Secondary,
            cx.listener(|this, _, _, cx| {
                this.apply_bench_instrument(
                    native_instruments::BenchInstrumentTargets::WavegenOnly,
                    cx,
                )
            }),
            bench_enabled,
        )
        .w_full()
        .aria_description(bench_description),
    )
    .child(section_label("OSCILLOSCOPE", p))
    .child(status_block(
        scope_status.0,
        format!(
            "Keysight DSO-X 2024A. {}.",
            ensure_sentence_period(&preset.scope.summary())
        ),
        scope_status.1,
    ))
    .child(
        design_controls::control_button_listener(
            "bench-apply-scope",
            "Apply Scope Settings",
            p,
            ui_design::ButtonTone::Secondary,
            cx.listener(|this, _, _, cx| {
                this.apply_bench_instrument(
                    native_instruments::BenchInstrumentTargets::ScopeOnly,
                    cx,
                )
            }),
            bench_enabled,
        )
        .w_full()
        .aria_description(bench_description),
    )
    .child(
        design_controls::control_button_listener(
            "recheck-usb-bench",
            "Recheck USB",
            p,
            ui_design::ButtonTone::Secondary,
            cx.listener(|this, _, _, cx| this.recheck_bench_usb(cx)),
            bench_enabled,
        )
        .w_full()
        .aria_description(
            "Search USB hubs again for bench instruments and retry the active setup.",
        ),
    )
}

pub(crate) fn piezo_reconnect_enabled(
    camera_running: bool,
    recording_busy: bool,
    actions_blocked: bool,
) -> bool {
    camera_running && !recording_busy && !actions_blocked
}
