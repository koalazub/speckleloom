use crate::*;
use gpui::prelude::FluentBuilder;

pub(crate) struct SetupCardContext {
    pub output_folder_name: SharedString,
    pub hardware_state: ui_design::CameraHardwareState,
    pub hardware_label: SharedString,
    pub hardware_detail: SharedString,
}

pub(crate) fn setup_card(
    capture: &CaptureWindow,
    s: &Snapshot,
    p: ui_design::Palette,
    context: SetupCardContext,
    cx: &mut Context<'_, CaptureWindow>,
) -> Stateful<Div> {
    let SetupCardContext {
        output_folder_name,
        hardware_state,
        hardware_label,
        hardware_detail,
    } = context;
    let active = matches!(s.phase, Phase::Starting | Phase::Running | Phase::Stopping);
    let connection = ui_design::CameraConnectionState::from_snapshot(s);
    let connection_color = connection.color(p);
    let hardware_color = hardware_state.color(p);
    let camera_controls = observe_layout(
        design_controls::control_button_listener(
            "camera-controls",
            "Camera Controls",
            p,
            ui_design::ButtonTone::Secondary,
            cx.listener(|this, _, _, cx| this.show_camera_controls(cx)),
            true,
        )
        .w_full()
        .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
        .track_focus(&capture.connection_focus_handle.clone())
        .aria_description("Open camera, hot-pixel and display controls."),
        "camera-controls",
        capture.layout_observations.clone(),
    );
    design_controls::titled_pane("setup-pane", "Setup", card_title("Setup"), p)
        .child(section_label("CAMERA HARDWARE", p))
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(hardware_color))
                        .child(hardware_label),
                )
                .child(
                    div()
                        .text_size(rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .text_color(rgb(p.secondary))
                        .child(hardware_detail),
                ),
        )
        .child(section_label("PREVIEW", p))
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(connection_color))
                        .child(connection.label()),
                )
                .child(
                    div()
                        .text_size(rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .text_color(rgb(p.secondary))
                        .child(
                            if connection == ui_design::CameraConnectionState::Connected {
                                "Native camera connected".to_owned()
                            } else {
                                connection.description().to_owned()
                            },
                        ),
                ),
        )
        .child(observe_layout(
            design_controls::control_button_listener(
                "refresh-devices",
                "Recheck Camera",
                p,
                ui_design::ButtonTone::Secondary,
                cx.listener(|this, _, _, cx| this.refresh(cx)),
                !active,
            )
            .w_full()
            .aria_description(if active {
                "Stop the preview to check the camera again."
            } else {
                "Check USB for a supported camera."
            }),
            "refresh-devices",
            capture.layout_observations.clone(),
        ))
        .child(camera_controls)
        .child(section_label("DESTINATION", p))
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .overflow_hidden()
                        .child(output_folder_name.clone()),
                )
                .child(
                    div()
                        .text_size(rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .text_color(rgb(p.secondary))
                        .child("New recordings save here."),
                ),
        )
        .child(section_label("RECORDING DETAILS", p))
        .child(quiet_caption(recording_context_summary(s), p))
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .child("Next recording"),
                        )
                        .child(quiet_caption("Attached to next MCAP", p)),
                )
                .child(observe_layout(
                    design_controls::control_button_listener(
                        "recording-context",
                        "Edit Recording Context",
                        p,
                        ui_design::ButtonTone::Secondary,
                        cx.listener(|this, _, _, cx| this.open_recording_context(cx)),
                        !capture.close_state.borrow().blocks_actions(),
                    )
                    .w_full(),
                    "recording-context",
                    capture.layout_observations.clone(),
                )),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .child("Existing recording"),
                        )
                        .child(quiet_caption("Read-only MCAP replay", p)),
                )
                .child(observe_layout(
                    design_controls::control_button_listener(
                        "recording-provenance",
                        "Inspect Recording File",
                        p,
                        ui_design::ButtonTone::Secondary,
                        cx.listener(|this, _, _, cx| this.choose_recording_provenance(cx)),
                        !capture.close_state.borrow().blocks_actions(),
                    )
                    .w_full(),
                    "recording-provenance",
                    capture.layout_observations.clone(),
                )),
        )
        .when(capture.provenance.is_inspecting(), |setup| {
            setup.child(
                design_controls::control_button_listener(
                    "cancel-provenance-inspection",
                    "Cancel Inspection",
                    p,
                    ui_design::ButtonTone::Secondary,
                    cx.listener(|this, _, _, cx| this.cancel_provenance_inspection(cx)),
                    true,
                )
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        cx.stop_propagation();
                        this.cancel_provenance_inspection(cx);
                    }
                })),
            )
        })
        .child(
            div()
                .text_size(rems(ui_design::CAPTION_TEXT_REM))
                .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                .text_color(rgb(p.secondary))
                .child("Replay never writes a capture file."),
        )
}
