use capture_protocol_core::{
    configuration::{
        BiasField, DeviceSensorConfiguration, Evk4DeviceCapabilities, NATIVE_DRIVER_PROFILE,
    },
    wire,
};
use rune::{Cx, El, Tx, col, el, row, text, text_input, tok::type_};

use crate::rune_app::device_controls::{
    DeviceControlsError, DeviceControlsState, EditTarget, MaskKind, bias_bounds,
    bias_control_status, default_configuration_from_descriptors, descriptor_control_status,
    descriptor_live_writable, device_model_label, display_preset_label, display_preset_policy_copy,
    format_bias_draft, format_descriptor_default, hot_pixel_assessment_copy,
    hot_pixel_profile_summary, join_mask_words, mask_length, mask_words, native_reopen_descriptor,
    native_reopen_profile_available, raw_threshold_descriptor, readback_mode_label,
};
use crate::rune_app::state::AppState;
use crate::rune_ui::Palette;
use crate::rune_ui::primitives::{action_button, pane};
use crate::rune_ui::tokens::{rem, rem_size_for_width};

fn action<T>(
    app: &mut AppState,
    operation: impl FnOnce(&mut DeviceControlsState) -> Result<T, DeviceControlsError>,
) {
    let result = operation(&mut app.device_controls);
    if let Err(error) = result {
        app.device_controls.message = error.to_string();
    }
}

fn caption(content: impl Into<String>, palette: Palette) -> El {
    let content = content.into();
    text(content).color(Palette::color(palette.secondary))
}

fn body(content: impl Into<String>, palette: Palette) -> El {
    let content = content.into();
    text(content).color(Palette::color(palette.text))
}

fn status(key: &str, content: impl Into<String>, palette: Palette) -> El {
    let value = content.into();
    el().key(key)
        .role("status")
        .label(value.clone())
        .child(text(value).color(Palette::color(palette.secondary)))
}

fn value_box(key: &str, label: &str, value: &str, palette: Palette, rem_size: f32) -> El {
    let value = value.to_owned();
    el().key(key)
        .role("textbox")
        .label(format!("{label} value"))
        .a11y_value(value.clone())
        .read_only(true)
        .w_full()
        .px(rem(0.5, rem_size))
        .py(rem(0.25, rem_size))
        .radius(rem(0.25, rem_size))
        .border(rem(0.0625, rem_size), Palette::color(palette.border))
        .fill(Palette::color(palette.inset))
        .child(text(value).color(Palette::color(palette.text)))
}

fn button(
    key: impl Into<String>,
    label: impl Into<String>,
    accessible: impl Into<String>,
    enabled: bool,
    on_press: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    let accessible = accessible.into();
    action_button::<AppState>(key, label, enabled, on_press).label(accessible)
}

fn toggle_button(
    key: impl Into<String>,
    label: impl Into<String>,
    accessible: impl Into<String>,
    enabled: bool,
    checked: bool,
    role: &'static str,
    on_press: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    button(key, label, accessible, enabled, on_press)
        .role(role)
        .checked(checked)
}

fn text_field(
    key: &str,
    label: &str,
    edit: &rune::TextEdit,
    palette: Palette,
    rem_size: f32,
) -> El {
    text_input(edit, type_::BODY)
        .single_line()
        .key(key)
        .label(label)
        .max_len(512)
        .w_full()
        .px(rem(0.5, rem_size))
        .py(rem(0.25, rem_size))
        .radius(rem(0.25, rem_size))
        .fill(Palette::color(palette.inset))
        .border(rem(0.0625, rem_size), Palette::color(palette.border))
        .color(Palette::color(palette.text))
}

fn config_summary(configuration: &DeviceSensorConfiguration) -> String {
    let (rate, maximum) = match configuration.rate_limiter.as_ref() {
        Some(rate) => (
            rate.reference_period_us.to_string(),
            rate.maximum_events_per_period.to_string(),
        ),
        None => ("disabled".to_owned(), "disabled".to_owned()),
    };
    format!(
        "diff_on={} diff_off={} masks={}/{}/{} trigger={} clock={:?} erc_period={} erc_limit={} output={} intersection={}",
        configuration.biases.diff_on,
        configuration.biases.diff_off,
        configuration.x_mask.len(),
        configuration.y_mask.len(),
        configuration.pixel_mask.len(),
        configuration.enable_external_trigger,
        configuration.clock,
        rate,
        maximum,
        configuration.enable_output,
        configuration.mask_intersection_only
    )
}

fn mask_key(mask: MaskKind) -> &'static str {
    match mask {
        MaskKind::X => "dc-x-mask",
        MaskKind::Y => "dc-y-mask",
        MaskKind::Pixel => "dc-pixel-mask",
    }
}

pub fn view(app: &AppState, cx: &mut Cx<AppState>) -> El {
    let state = &app.device_controls;
    let rem_size = rem_size_for_width(cx.window_width());
    let palette = Palette::DARK;
    let observation = &state.observation;
    let capabilities: Option<&Evk4DeviceCapabilities> = observation.device_capabilities.as_ref();
    let configuration = state.configuration.configuration();
    let writable = state.write_access().is_writable();
    let lock_reason = observation.sensor_write_lock_reason();

    let header = col()
        .key("dc-header")
        .role("group")
        .label("Camera controls")
        .gap(rem(0.25, rem_size))
        .child(body("Camera Controls", palette))
        .child(caption("Sensor, display and hot-pixel controls.", palette))
        .child(status(
            "dc-write-state",
            match state.write_access() {
                super::WriteAccess::Writable => {
                    "Sensor writes available. Recording must be stopped to change them.".to_owned()
                }
                super::WriteAccess::Locked(reason) => {
                    format!("Sensor writes locked: {reason}")
                }
            },
            palette,
        ));

    let status_card = pane("dc-status-card", "Apply status", true)
        .gap(rem(0.25, rem_size))
        .py(rem(0.5, rem_size))
        .px(rem(0.75, rem_size))
        .child(status("dc-status", state.status_copy(), palette))
        .child(status("dc-footer-state", state.footer_state(), palette));

    let mut root = pane("device-controls-root", "Camera Controls", true)
        .w_full()
        .gap(rem(0.5, rem_size))
        .py(rem(0.75, rem_size))
        .px(rem(0.75, rem_size))
        .child(header)
        .child(status_card);

    if state.editor.is_open() {
        let target_label = state
            .editor
            .target
            .map(EditTarget::label)
            .unwrap_or("Draft value");
        let editor_section = pane("dc-editor-section", "Draft editor", true)
            .gap(rem(0.25, rem_size))
            .py(rem(0.5, rem_size))
            .px(rem(0.75, rem_size))
            .child(body(format!("Editing {target_label}"), palette))
            .child(
                text_field(
                    "dc-editor",
                    &format!("Editing {target_label}"),
                    &state.editor.text,
                    palette,
                    rem_size,
                )
                .on_edit(|app: &mut AppState| &mut app.device_controls.editor.text)
                .on_submit(|app: &mut AppState, _tx: &mut Tx| {
                    action(app, |state| state.commit_edit());
                }),
            )
            .child(
                row()
                    .gap(rem(0.5, rem_size))
                    .child(button(
                        "dc-editor-submit",
                        "Commit Edit",
                        "Commit Draft Edit",
                        true,
                        |app: &mut AppState, _tx: &mut Tx| {
                            action(app, |state| state.commit_edit());
                        },
                    ))
                    .child(button(
                        "dc-editor-cancel",
                        "Cancel Edit",
                        "Cancel Draft Edit",
                        true,
                        |app: &mut AppState, _tx: &mut Tx| {
                            app.device_controls.cancel_edit();
                        },
                    )),
            );
        root = root.child(editor_section);
    }

    let mut bias_rows = col().key("dc-bias-rows").gap(rem(0.25, rem_size));
    for field in BiasField::ALL {
        let id = field.id().raw_value();
        let descriptor = capabilities.and_then(|caps| {
            caps.attributes
                .iter()
                .find(|attribute| attribute.id == field.id())
        });
        let bounds = capabilities.and_then(|caps| bias_bounds(caps, field));
        let raw_available =
            capabilities.is_some_and(|caps| raw_threshold_descriptor(caps, field).is_some());
        let raw_edit = state.expert_raw_thresholds && raw_available && bounds.is_none();
        let current = configuration.map(|value| field.value(&value.biases));
        let shown = format_bias_draft(current);
        let can_edit = field.writability().is_writable()
            && writable
            && (bounds.is_some() || raw_edit)
            && configuration.is_some();
        let control_status = if raw_edit {
            "Expert raw code 0–255. Not a sensor-safe range.".to_owned()
        } else {
            bias_control_status(field, descriptor, bounds, writable)
        };
        let editing = state.editor.editing(EditTarget::Bias(field));
        let row = col()
            .key(format!("dc-bias-{id}"))
            .role("group")
            .label(field.label())
            .gap(rem(0.125, rem_size))
            .child(body(field.label(), palette))
            .child(caption(field.semantics(), palette))
            .child(value_box(
                &format!("dc-bias-value-{id}"),
                field.label(),
                &shown,
                palette,
                rem_size,
            ))
            .child(status(
                &format!("dc-bias-status-{id}"),
                control_status,
                palette,
            ))
            .child(button(
                format!("dc-bias-edit-{id}"),
                if raw_edit { "Edit Raw Code" } else { "Edit" },
                format!(
                    "Edit {} {}",
                    field.label(),
                    if raw_edit {
                        "expert raw register code"
                    } else {
                        "raw bias register"
                    }
                ),
                can_edit && !editing,
                move |app: &mut AppState, _tx: &mut Tx| {
                    action(app, |state| state.begin_edit(EditTarget::Bias(field)));
                },
            ));
        bias_rows = bias_rows.child(row);
    }

    let live_group = pane("dc-group-live", "Live sensor settings", true)
        .gap(rem(0.25, rem_size))
        .py(rem(0.5, rem_size))
        .px(rem(0.75, rem_size))
        .child(body("Live sensor settings", palette))
        .child(caption(
            "Raw register codes. diff_on and diff_off are the normal edit path. A driver-call return is submitted, not verified applied or read back.",
            palette,
        ))
        .child(button(
            "dc-expert-raw-thresholds",
            if state.expert_raw_thresholds {
                "Disable Expert Raw Entry"
            } else {
                "Enable Expert Raw Entry"
            },
            "Toggle Expert Raw Threshold Entry",
            true,
            |app: &mut AppState, _tx: &mut Tx| {
                let next = !app.device_controls.expert_raw_thresholds;
                app.device_controls.set_expert_raw_thresholds(next);
            },
        ))
        .child(bias_rows)
        .child(
            row()
                .gap(rem(0.5, rem_size))
                .child(toggle_button(
                    "dc-flag-17",
                    "Mask intersection only",
                    "Mask intersection only",
                    writable
                        && configuration.is_some()
                        && capabilities.is_some_and(|caps| {
                            caps.attributes.iter().any(|attribute| {
                                attribute.id == wire::AttributeId::MaskIntersectionOnly
                                    && descriptor_live_writable(attribute)
                            })
                        }),
                    configuration.is_some_and(|value| value.mask_intersection_only),
                    "switch",
                    |app: &mut AppState, _tx: &mut Tx| {
                        action(app, |state| state.toggle_mask_intersection_only());
                    },
                ))
                .child(toggle_button(
                    "dc-flag-21",
                    "Sensor event output enabled",
                    "Sensor event output enabled",
                    writable
                        && configuration.is_some()
                        && capabilities.is_some_and(|caps| {
                            caps.attributes.iter().any(|attribute| {
                                attribute.id == wire::AttributeId::EnableOutput
                                    && descriptor_live_writable(attribute)
                            })
                        }),
                    configuration.is_some_and(|value| value.enable_output),
                    "switch",
                    |app: &mut AppState, _tx: &mut Tx| {
                        action(app, |state| state.toggle_enable_output());
                    },
                )),
        );

    let mut mask_rows = col().key("dc-mask-rows").gap(rem(0.25, rem_size));
    for mask in MaskKind::ALL {
        let base = mask_key(mask);
        let target = mask.edit_target();
        let descriptor = capabilities.and_then(|caps| {
            caps.attributes
                .iter()
                .find(|attribute| attribute.id == mask.attribute_id())
        });
        let words = configuration.and_then(|value| mask_words(value, target));
        let editing = state.editor.editing(target);
        let text_value = match state.editor.buffer() {
            Some(buffer) if editing => buffer.to_owned(),
            _ => words
                .map(|values| join_mask_words(values))
                .unwrap_or_else(|| "Unavailable".into()),
        };
        let can_edit =
            writable && descriptor.is_some_and(descriptor_live_writable) && words.is_some();
        let control_status = if words.is_some() {
            descriptor_control_status(descriptor, writable)
        } else {
            "Camera configuration is unavailable".into()
        };
        let row = col()
            .key(format!("{base}-row"))
            .role("group")
            .label(mask.label())
            .gap(rem(0.125, rem_size))
            .child(body(
                format!("{}: {} words", mask.label(), mask_length(target)),
                palette,
            ))
            .child(value_box(
                base,
                &format!("Edit {}", mask.label()),
                &text_value,
                palette,
                rem_size,
            ))
            .child(status(&format!("{base}-status"), control_status, palette))
            .child(
                row()
                    .gap(rem(0.5, rem_size))
                    .child(button(
                        format!("{base}-edit"),
                        "Edit",
                        format!("Edit {}", mask.label()),
                        can_edit && !editing,
                        move |app: &mut AppState, _tx: &mut Tx| {
                            action(app, |state| state.begin_edit(target));
                        },
                    ))
                    .child(button(
                        format!("{base}-copy"),
                        "Copy Words",
                        format!("Copy {} words", mask.label()),
                        words.is_some() || editing,
                        move |app: &mut AppState, _tx: &mut Tx| {
                            action(app, |state| state.copy_mask(mask));
                        },
                    )),
            );
        mask_rows = mask_rows.child(row);
    }
    let masks_group = pane("dc-group-masks", "Sensor masks", true)
        .gap(rem(0.25, rem_size))
        .py(rem(0.5, rem_size))
        .px(rem(0.75, rem_size))
        .child(body("Sensor masks", palette))
        .child(caption(
            "Bit-word vectors, not a rectangle ROI. Scroll, copy or edit comma-separated u64 words.",
            palette,
        ))
        .child(mask_rows);

    let pending = state.configuration.pending_for_ui(observation);
    let can_edit_open_time = writable
        && pending.is_none()
        && !observation.pending_camera_reopen
        && state.configuration.may_submit_after_result(observation)
        && capabilities.is_some_and(native_reopen_profile_available);
    let reopen_availability: Option<String> = if !capabilities
        .is_some_and(native_reopen_profile_available)
    {
        Some(format!(
            "Open-time editors require the native EVK4 driver {} descriptor set.",
            NATIVE_DRIVER_PROFILE.version
        ))
    } else if pending.is_some() || observation.pending_camera_reopen {
        Some("Wait for the pending camera configuration or reconnect.".into())
    } else if !writable {
        Some(
            lock_reason
                .map(|reason| reason.to_string())
                .unwrap_or_else(|| "Open-time edits need a live camera and idle recording.".into()),
        )
    } else {
        None
    };

    let mut open_time = pane(
        "dc-group-open-time",
        "Open-time settings and reconnect",
        true,
    )
    .gap(rem(0.25, rem_size))
    .py(rem(0.5, rem_size))
    .px(rem(0.75, rem_size))
    .child(body("Open-time settings and reconnect", palette))
    .child(caption(
        "Reconnect applies these settings to the same camera. Recording must be stopped.",
        palette,
    ));
    if let Some(message) = reopen_availability.as_ref() {
        open_time = open_time.child(status(
            "dc-open-time-reason",
            format!("Open-time edits unavailable: {message}"),
            palette,
        ));
    }
    if let Some(value) = configuration {
        let trigger_supported = capabilities.is_some_and(|caps| {
            native_reopen_descriptor(caps, wire::AttributeId::EnableExternalTrigger).is_some()
        });
        let clock_supported = capabilities
            .is_some_and(|caps| native_reopen_descriptor(caps, wire::AttributeId::Clock).is_some());
        let rate_supported = capabilities.is_some_and(|caps| {
            native_reopen_descriptor(caps, wire::AttributeId::RateLimiter).is_some()
        });
        open_time = open_time
            .child(caption("External trigger input", palette))
            .child(toggle_button(
                "dc-open-trigger",
                "Enable external trigger input",
                "Enable external trigger input",
                can_edit_open_time && trigger_supported,
                value.enable_external_trigger,
                "switch",
                |app: &mut AppState, _tx: &mut Tx| {
                    action(app, |state| state.toggle_external_trigger());
                },
            ))
            .child(caption("Clock source", palette));
        for (clock, key, label, accessible) in [
            (
                wire::ClockValue::Internal,
                "dc-clock-internal",
                "Internal clock",
                "Internal clock",
            ),
            (
                wire::ClockValue::InternalWithOutputEnabled,
                "dc-clock-sync-output",
                "Internal + 1 MHz sync output",
                "Internal + 1 MHz sync output",
            ),
            (
                wire::ClockValue::External,
                "dc-clock-external",
                "External clock",
                "External clock",
            ),
        ] {
            let selected = value.clock == clock;
            open_time = open_time.child(toggle_button(
                key,
                format!("{} {label}", if selected { "✓" } else { "○" }),
                accessible,
                can_edit_open_time && clock_supported,
                selected,
                "radio",
                move |app: &mut AppState, _tx: &mut Tx| {
                    action(app, |state| state.set_clock(clock));
                },
            ));
        }
        open_time = open_time.child(caption(
            "The 1 MHz sync output is not a programmable Trigger Out.",
            palette,
        ));
        let period_text = value.rate_limiter.as_ref().map_or_else(
            || "Not set".to_owned(),
            |rate| format!("{} µs", rate.reference_period_us),
        );
        let maximum_text = value.rate_limiter.as_ref().map_or_else(
            || "Not set".to_owned(),
            |rate| rate.maximum_events_per_period.to_string(),
        );
        let editing_period = state.editor.editing(EditTarget::RatePeriod);
        let editing_maximum = state.editor.editing(EditTarget::RateMaximum);
        open_time = open_time
            .child(caption("Event rate control", palette))
            .child(value_box(
                "dc-erc-period",
                "Reference period",
                &period_text,
                palette,
                rem_size,
            ))
            .child(button(
                "dc-erc-period-edit",
                "Edit Period",
                "Edit Reference Period",
                can_edit_open_time && rate_supported && !editing_period,
                |app: &mut AppState, _tx: &mut Tx| {
                    action(app, |state| state.begin_edit(EditTarget::RatePeriod));
                },
            ))
            .child(value_box(
                "dc-erc-maximum",
                "Event limit",
                &maximum_text,
                palette,
                rem_size,
            ))
            .child(button(
                "dc-erc-maximum-edit",
                "Edit Limit",
                "Edit Event Limit",
                can_edit_open_time && rate_supported && !editing_maximum,
                |app: &mut AppState, _tx: &mut Tx| {
                    action(app, |state| state.begin_edit(EditTarget::RateMaximum));
                },
            ))
            .child(button(
                "dc-erc-disable",
                "Disable ERC",
                "Disable Event Rate Control",
                can_edit_open_time && rate_supported && value.rate_limiter.is_some(),
                |app: &mut AppState, _tx: &mut Tx| {
                    action(app, |state| state.disable_rate_limiter());
                },
            ))
            .child(status(
                "dc-erc-note",
                if !rate_supported {
                    "Event rate control is unavailable for this descriptor set."
                } else if !can_edit_open_time {
                    "Event rate control is unavailable."
                } else if value.rate_limiter.is_none() {
                    "No event rate limit is set. Edit a period or limit to enable it."
                } else {
                    "Period 1–200 µs. The event limit fits a 22-bit register."
                },
                palette,
            ));
    } else {
        open_time = open_time.child(caption(
            "Open-time settings load with a live camera descriptor set.",
            palette,
        ));
    }
    let reconnect = state.reconnect_availability();
    open_time = open_time
        .child(button(
            "dc-apply-and-reconnect",
            "Reconnect Camera",
            "Reconnect Camera",
            reconnect.is_ready(),
            |app: &mut AppState, _tx: &mut Tx| {
                action(app, |state| state.apply_reopen());
            },
        ))
        .child(status(
            "dc-reconnect-reason",
            match reconnect.reason() {
                Some(reason) => format!("Reconnect unavailable: {reason}"),
                None => "Reconnect ready.".into(),
            },
            palette,
        ));

    let preset_availability = state.preset_availability();
    let defaults_summary = capabilities.map_or_else(
        || "No suggested defaults are available for this camera.".to_owned(),
        |caps| {
            let defaults = default_configuration_from_descriptors(caps);
            format!(
                "Masks X/Y/pixel {} / {} / {} words. Output {}. Biases unchanged.",
                defaults.x_mask.len(),
                defaults.y_mask.len(),
                defaults.pixel_mask.len(),
                defaults.enable_output
            )
        },
    );
    let defaults_enabled = writable && pending.is_none() && capabilities.is_some();
    let presets = pane("dc-group-presets", "Presets and defaults", true)
        .gap(rem(0.25, rem_size))
        .py(rem(0.5, rem_size))
        .px(rem(0.75, rem_size))
        .child(body("Presets and defaults", palette))
        .child(caption(
            "Save, load or stage a draft. Nothing reaches the camera until you apply.",
            palette,
        ))
        .child(
            text_field(
                "dc-preset-path",
                "Preset file path",
                &state.preset_path,
                palette,
                rem_size,
            )
            .on_edit(|app: &mut AppState| &mut app.device_controls.preset_path),
        )
        .child(
            row()
                .gap(rem(0.5, rem_size))
                .child(button(
                    "dc-preset-save",
                    "Save Preset",
                    "Save Preset",
                    preset_availability.is_ok(),
                    |app: &mut AppState, _tx: &mut Tx| {
                        action(app, |state| state.save_preset_from_path_text());
                    },
                ))
                .child(button(
                    "dc-preset-load",
                    "Load Preset",
                    "Load Preset Into Draft",
                    preset_availability.is_ok(),
                    |app: &mut AppState, _tx: &mut Tx| {
                        action(app, |state| state.load_preset_from_path_text());
                    },
                )),
        )
        .child(status(
            "dc-preset-status",
            match preset_availability {
                Ok(()) => {
                    if state.preset_status.is_empty() {
                        "No preset file selected.".to_owned()
                    } else {
                        state.preset_status.clone()
                    }
                }
                Err(error) => format!("Preset actions unavailable: {error}"),
            },
            palette,
        ))
        .child(caption("Suggested defaults", palette))
        .child(status("dc-defaults-summary", defaults_summary, palette))
        .child(button(
            "dc-stage-driver-defaults",
            "Load Suggested Defaults",
            "Load Suggested Defaults",
            defaults_enabled,
            |app: &mut AppState, _tx: &mut Tx| {
                action(app, |state| state.stage_driver_defaults());
            },
        ));

    let display_settings = state.display.configuration();
    let display_available = state.display_available();
    let display_pending = state.display.pending_for_ui(observation);
    let display_apply_reason = state.display_apply_reason();
    let display_revert_reason = state.display_revert_reason();
    let mut display_group = pane("dc-group-display", "Preview display", true)
        .gap(rem(0.25, rem_size))
        .py(rem(0.5, rem_size))
        .px(rem(0.75, rem_size))
        .child(body("Preview display", palette))
        .child(caption(
            "Preview display settings. Sensor readings and recordings stay unchanged.",
            palette,
        ));
    if let Some(settings) = display_settings {
        for (mode, label, key) in [
            (wire::DisplayMode::Manual, "Manual", "display-mode-manual"),
            (
                wire::DisplayMode::Automatic,
                "Automatic",
                "display-mode-automatic",
            ),
        ] {
            let selected = settings.display_mode == mode;
            display_group = display_group.child(toggle_button(
                key,
                format!("{} {label}", if selected { "✓" } else { "○" }),
                format!("{label} display mode"),
                display_available && display_pending.is_none(),
                selected,
                "radio",
                move |app: &mut AppState, _tx: &mut Tx| {
                    action(app, |state| state.stage_display_mode(mode));
                },
            ));
        }
        for (preset, key) in [
            (wire::DisplayPreset::Balanced, "display-preset-balanced"),
            (wire::DisplayPreset::Detail, "display-preset-detail"),
            (wire::DisplayPreset::Context, "display-preset-context"),
        ] {
            let selected = settings.display_preset == preset;
            let label = display_preset_label(preset);
            let policy = display_preset_policy_copy(preset);
            display_group = display_group.child(toggle_button(
                key,
                format!("{} {label} ({policy})", if selected { "✓" } else { "○" }),
                format!("{label} display policy"),
                display_available && display_pending.is_none(),
                selected,
                "radio",
                move |app: &mut AppState, _tx: &mut Tx| {
                    action(app, |state| state.stage_display_preset(preset));
                },
            ));
        }
        display_group = display_group
            .child(button(
                "display-apply",
                "Apply Display",
                "Apply Display Settings",
                display_apply_reason.is_none(),
                |app: &mut AppState, _tx: &mut Tx| {
                    action(app, |state| state.apply_display());
                },
            ))
            .child(button(
                "display-revert",
                "Revert Display Changes",
                "Revert Display Changes",
                display_revert_reason.is_none(),
                |app: &mut AppState, _tx: &mut Tx| {
                    action(app, |state| state.revert_display());
                },
            ))
            .child(status(
                "display-status",
                if display_pending.is_some() {
                    "Waiting for the camera to confirm display settings…".to_owned()
                } else if state.display.submitted_request().is_some() {
                    "Display settings submitted. Device values are not verified.".to_owned()
                } else {
                    "Display settings are confirmed for this session. Device values are not verified."
                        .to_owned()
                },
                palette,
            ));
        if let Some(reason) = display_apply_reason {
            display_group = display_group.child(status(
                "dc-display-apply-reason",
                format!("Apply Display unavailable: {reason}"),
                palette,
            ));
        }
        if let Some(reason) = display_revert_reason {
            display_group = display_group.child(status(
                "dc-display-revert-reason",
                format!("Revert Display unavailable: {reason}"),
                palette,
            ));
        }
    } else {
        display_group = display_group.child(caption(
            "Start a camera preview to change display settings.",
            palette,
        ));
    }
    if let Some(error) = state.display.error() {
        display_group = display_group.child(status("dc-display-error", error.to_owned(), palette));
    }

    let provenance = state.configuration.provenance();
    let mut diagnostics = pane("dc-group-diagnostics", "Diagnostics", true)
        .gap(rem(0.25, rem_size))
        .py(rem(0.5, rem_size))
        .px(rem(0.75, rem_size))
        .child(body("Diagnostics", palette))
        .child(caption(
            "Descriptor and host-shadow values, not device readback.",
            palette,
        ));
    if let Some(caps) = capabilities {
        diagnostics = diagnostics
            .child(value_box(
                "dc-diagnostic-driver",
                "Driver",
                &format!("{} {}", caps.driver_name, caps.driver_version),
                palette,
                rem_size,
            ))
            .child(value_box(
                "dc-diagnostic-model",
                "Model",
                device_model_label(caps.model),
                palette,
                rem_size,
            ))
            .child(value_box(
                "dc-diagnostic-sensor",
                "Sensor",
                &format!(
                    "{}×{} schema {}",
                    caps.width, caps.height, caps.configuration_schema_version
                ),
                palette,
                rem_size,
            ))
            .child(value_box(
                "dc-diagnostic-readback",
                "Readback",
                readback_mode_label(caps.readback_mode),
                palette,
                rem_size,
            ));
        let mut attributes = col().key("dc-attributes").gap(rem(0.125, rem_size));
        for attribute in &caps.attributes {
            let id = attribute.id.raw_value();
            attributes = attributes.child(value_box(
                &format!("dc-attribute-{id}"),
                &format!("Attribute {} {}", id, attribute.field_path),
                &format!(
                    "{} id={} path={} type={:?} unit={:?} readable={} writable={} change={:?} readback={:?} default={}",
                    attribute.id.name(),
                    id,
                    attribute.field_path,
                    attribute.value_kind(),
                    attribute.unit,
                    attribute.readable,
                    attribute.writable,
                    attribute.change_mode,
                    attribute.readback_mode,
                    format_descriptor_default(attribute)
                ),
                palette,
                rem_size,
            ));
        }
        diagnostics = diagnostics.child(attributes);
    }
    diagnostics = diagnostics
        .child(value_box(
            "dc-provenance-requested",
            "Requested configuration",
            &provenance
                .requested
                .as_ref()
                .map(config_summary)
                .unwrap_or_else(|| "Unavailable".into()),
            palette,
            rem_size,
        ))
        .child(value_box(
            "dc-provenance-shadow",
            "Application shadow",
            &provenance
                .shadow
                .as_ref()
                .map(config_summary)
                .unwrap_or_else(|| "Unavailable".into()),
            palette,
            rem_size,
        ))
        .child(value_box(
            "dc-provenance-driver-returned",
            "Driver returned",
            &provenance
                .driver_returned
                .as_ref()
                .map(config_summary)
                .unwrap_or_else(|| "Unavailable".into()),
            palette,
            rem_size,
        ))
        .child(value_box(
            "dc-provenance-readback",
            "Device readback",
            &provenance
                .readback
                .as_ref()
                .map(config_summary)
                .unwrap_or_else(|| "Unavailable".into()),
            palette,
            rem_size,
        ))
        .child(status(
            "dc-provenance-mode",
            format!(
                "Provenance: {}. Readback mode: {}. Apply status: {:?}.",
                provenance.provenance().label(),
                provenance.readback_label(),
                provenance.apply_status
            ),
            palette,
        ))
        .child(button(
            "dc-diagnostics-copy",
            "Copy Diagnostics",
            "Copy Diagnostics",
            capabilities.is_some(),
            |app: &mut AppState, _tx: &mut Tx| {
                action(app, |state| state.copy_diagnostics());
            },
        ));

    let report = observation.hot_pixel.latest_report.as_ref();
    let profile = match state.hot_pixel.profile {
        Some(profile) => Some(profile),
        None => match super::hot_pixel_profile_for_observation(observation) {
            Ok(profile) => Some(profile),
            Err(_) => None,
        },
    };
    let assessment = state.hot_pixel.assessment(observation);
    let assessment_copy = hot_pixel_assessment_copy(&assessment, profile);
    let awaiting = state.hot_pixel.is_awaiting(observation);
    let calibrated_active = state.calibrated_recording.is_active();
    let start_blocker = state.hot_pixel_start_blocker();
    let apply_blocker = state.hot_pixel_apply_blocker();
    let calibrate_reason = if calibrated_active {
        Some("Calibrate and Record is already running.".to_owned())
    } else if awaiting {
        Some("Stop the active hot-pixel baseline before starting Calibrate and Record.".to_owned())
    } else {
        start_blocker.as_ref().map(|blocker| blocker.to_string())
    };
    let mut hot_pixel_card = pane("dc-hot-pixel-card", "Hot-pixel check", true)
        .gap(rem(0.25, rem_size))
        .py(rem(0.5, rem_size))
        .px(rem(0.75, rem_size))
        .child(body("Hot-pixel check", palette))
        .child(caption(
            "Counts events per pixel over a bounded idle window and ranks candidates. It never changes the sensor or auto-fills the mask. Preview, recording and Rerun stay independent.",
            palette,
        ))
        .child(value_box(
            "dc-hot-pixel-profile",
            "Mask profile",
            &profile.map_or_else(
                || "Unavailable".to_owned(),
                |profile| hot_pixel_profile_summary(profile),
            ),
            palette,
            rem_size,
        ))
        .child(
            row()
                .gap(rem(0.5, rem_size))
                .child(button(
                    "dc-hot-pixel-start",
                    "Check Hot Pixels",
                    "Check Hot Pixels over a bounded idle baseline",
                    !awaiting
                        && !calibrated_active
                        && start_blocker.is_none(),
                    |app: &mut AppState, _tx: &mut Tx| {
                        action(app, |state| state.check_hot_pixels());
                    },
                ))
                .child(button(
                    "dc-hot-pixel-stop",
                    "Stop Check",
                    "Stop Hot Pixel Check",
                    awaiting && !state.hot_pixel.stop_requested,
                    |app: &mut AppState, _tx: &mut Tx| {
                        action(app, |state| state.stop_hot_pixel_check());
                    },
                ))
                .child(button(
                    "dc-hot-pixel-clear",
                    "Clear Selection",
                    "Clear Hot Pixel Selection",
                    !state.hot_pixel.selection.is_empty(),
                    |app: &mut AppState, _tx: &mut Tx| {
                        app.device_controls.clear_hot_pixel_selection();
                    },
                ))
                .child(button(
                    "dc-hot-pixel-copy",
                    "Copy Detection Summary",
                    "Copy Detection Summary",
                    report.is_some(),
                    |app: &mut AppState, _tx: &mut Tx| {
                        action(app, |state| state.copy_hot_pixel_summary());
                    },
                )),
        )
        .child(status("dc-hot-pixel-status", assessment_copy, palette))
        .child(status(
            "dc-hot-pixel-workflow-message",
            state.hot_pixel.message.clone(),
            palette,
        ));
    if let Some(reason) = start_blocker.as_ref()
        && !awaiting
    {
        hot_pixel_card = hot_pixel_card.child(status(
            "dc-hot-pixel-start-reason",
            format!("Check Hot Pixels unavailable: {reason}"),
            palette,
        ));
    }
    if let Some(report) = report {
        let mut candidates = col()
            .key("dc-hot-pixel-candidates")
            .gap(rem(0.125, rem_size));
        for (index, candidate) in report.candidates.iter().enumerate() {
            let selected = state
                .hot_pixel
                .selection
                .contains(&(candidate.x, candidate.y));
            let multiple = if report.median_rate_hz > 0.0 {
                candidate.rate_hz / report.median_rate_hz
            } else {
                0.0
            };
            let share = if report.sampled_event_count == 0 {
                0.0
            } else {
                candidate.event_count as f64 / report.sampled_event_count as f64 * 100.0
            };
            let label = format!(
                "#{} ({}, {}), {}, {}, {:.1} × median, {:.3}% share",
                index + 1,
                candidate.x,
                candidate.y,
                crate::rune_ui::format_count(
                    Some(candidate.event_count),
                    crate::rune_ui::CountUnit::Events
                ),
                crate::rune_ui::format_rate_hz(Some(candidate.rate_hz)),
                multiple,
                share
            );
            let x = candidate.x;
            let y = candidate.y;
            candidates = candidates.child(toggle_button(
                format!("dc-hot-pixel-candidate-{index}"),
                label.clone(),
                label,
                assessment.is_selectable(),
                selected,
                "switch",
                move |app: &mut AppState, _tx: &mut Tx| {
                    action(app, |state| state.toggle_hot_pixel_candidate(x, y));
                },
            ));
        }
        hot_pixel_card = hot_pixel_card
            .child(caption("Ranked candidates", palette))
            .child(candidates);
    }
    let selected_count = state.hot_pixel.selection.len();
    hot_pixel_card = hot_pixel_card
        .child(toggle_button(
            "dc-hot-pixel-review",
            format!(
                "I verified the active slot convention with a known pixel and reviewed the {selected_count} selected slot(s)."
            ),
            "Confirm Hot Pixel Review",
            assessment.is_selectable() && selected_count > 0,
            state.hot_pixel.review.is_confirmed(),
            "checkbox",
            |app: &mut AppState, _tx: &mut Tx| {
                action(app, |state| state.toggle_hot_pixel_review());
            },
        ))
        .child(button(
            "dc-hot-pixel-apply",
            "Apply Selected Mask",
            "Apply the reviewed selected hot-pixel slots",
            apply_blocker.is_none(),
            |app: &mut AppState, _tx: &mut Tx| {
                action(app, |state| state.apply_hot_pixel_mask());
            },
        ));
    if let Some(blocker) = apply_blocker {
        hot_pixel_card = hot_pixel_card.child(status(
            "dc-hot-pixel-apply-reason",
            format!("Apply Selected Mask unavailable: {blocker}"),
            palette,
        ));
    }
    hot_pixel_card = hot_pixel_card
        .child(caption("Calibrate before recording", palette))
        .child(caption(
            "Runs a bounded baseline, applies the reviewed or full ranked mask, reopens the camera, verifies the fresh session, then starts recording. Destination and context survive the reopen. Any failure stops before recording.",
            palette,
        ))
        .child(
            text_field(
                "dc-calibration-destination",
                "Recording destination",
                &state.calibration_destination,
                palette,
                rem_size,
            )
            .on_edit(|app: &mut AppState| &mut app.device_controls.calibration_destination),
        )
        .child(
            row()
                .gap(rem(0.5, rem_size))
                .child(button(
                    "dc-hot-pixel-calibrate-record",
                    "Calibrate and Record",
                    "Calibrate the active mask, reopen, verify and start recording",
                    calibrate_reason.is_none(),
                    |app: &mut AppState, _tx: &mut Tx| {
                        action(app, |state| {
                            state.calibrate_and_record_from_editor()
                        });
                    },
                ))
                .child(button(
                    "dc-hot-pixel-calibrate-cancel",
                    "Cancel Calibration Flow",
                    "Cancel Calibration Flow",
                    calibrated_active,
                    |app: &mut AppState, _tx: &mut Tx| {
                        action(app, |state| state.cancel_calibrated_recording());
                    },
                )),
        );
    if let Some(reason) = calibrate_reason {
        hot_pixel_card = hot_pixel_card.child(status(
            "dc-hot-pixel-calibrate-reason",
            format!("Calibrate and Record unavailable: {reason}"),
            palette,
        ));
    }
    hot_pixel_card = hot_pixel_card.child(status(
        "dc-hot-pixel-calibrate-status",
        state.calibrated_recording.message.clone(),
        palette,
    ));

    let (apply_availability, revert_availability) = state.sensor_action_availability();
    let footer = pane("dc-footer", "Apply status", true)
        .gap(rem(0.25, rem_size))
        .py(rem(0.5, rem_size))
        .px(rem(0.75, rem_size))
        .child(
            row()
                .gap(rem(0.5, rem_size))
                .child(button(
                    "dc-apply",
                    "Apply",
                    "Apply sensor changes",
                    apply_availability.is_ready(),
                    |app: &mut AppState, _tx: &mut Tx| {
                        action(app, |state| state.apply());
                    },
                ))
                .child(button(
                    "dc-revert",
                    "Revert",
                    "Revert to Last Acknowledgement",
                    revert_availability.is_ready(),
                    |app: &mut AppState, _tx: &mut Tx| {
                        action(app, |state| state.revert());
                    },
                )),
        );
    let footer = if let (Some(apply_reason), Some(revert_reason)) =
        (apply_availability.reason(), revert_availability.reason())
        && apply_reason == revert_reason
    {
        footer.child(status(
            "dc-actions-reason",
            format!("Apply and Revert unavailable: {apply_reason}"),
            palette,
        ))
    } else {
        let mut footer = footer;
        if let Some(reason) = apply_availability.reason() {
            footer = footer.child(status(
                "dc-apply-reason",
                format!("Apply unavailable: {reason}"),
                palette,
            ));
        }
        if let Some(reason) = revert_availability.reason() {
            footer = footer.child(status(
                "dc-revert-reason",
                format!("Revert unavailable: {reason}"),
                palette,
            ));
        }
        footer
    };

    root.child(live_group)
        .child(masks_group)
        .child(open_time)
        .child(presets)
        .child(display_group)
        .child(hot_pixel_card)
        .child(diagnostics)
        .child(footer)
}
