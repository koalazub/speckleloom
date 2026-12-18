pub mod charts;
pub mod controls;
pub mod feedback;
pub mod format;
pub mod geometry;
pub mod layout;
pub mod palette;
pub mod primitives;
pub mod scroll;
pub mod shapes;
pub mod style;
pub mod surfaces;
pub mod tokens;

pub use charts::{
    QuantileBandBucket, QuantileBandData, QuantileBandFractions, QuantileBandScale,
    StackedSparklineBucket, StackedSparklineData, StackedSparklineScale, quantile_band,
    sparkline_legend, stacked_sparkline,
};
pub use controls::*;
pub use feedback::*;
pub use format::*;
pub use geometry::*;
pub use layout::*;
pub use palette::*;
pub use primitives::{action_button, pane, placeholder_view};
pub use scroll::*;
pub use shapes::*;
pub use surfaces::*;
pub use tokens::*;

#[cfg(test)]
mod tests {
    use super::*;
    use rune::rune_json::Value;
    use rune::{Align, Cx, El, Env, Runtime, Side, Tx, col, el, row, text};
    use std::cell::Cell;
    use std::rc::Rc;

    fn find<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
        if value.get("key").and_then(Value::as_str) == Some(key) {
            return Some(value);
        }
        value
            .get("children")?
            .as_array()?
            .iter()
            .find_map(|child| find(child, key))
    }

    fn role_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
        find(value, key)?.get("role")?.as_str()
    }

    fn name_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
        find(value, key)?.get("name")?.as_str()
    }

    fn has_state(value: &Value, key: &str, state: &str) -> bool {
        find(value, key)
            .and_then(|node| node.get("states"))
            .and_then(Value::as_array)
            .is_some_and(|states| states.iter().any(|entry| entry.as_str() == Some(state)))
    }

    fn has_action(value: &Value, key: &str, action: &str) -> bool {
        find(value, key)
            .and_then(|node| node.get("actions"))
            .and_then(Value::as_array)
            .is_some_and(|actions| actions.iter().any(|entry| entry.as_str() == Some(action)))
    }

    fn noop_state(_: &mut (), _: &mut Tx) {}

    #[test]
    fn theme_tokens_track_viewport_rem_and_dark_light_system() {
        for (width, expected_rem) in [
            (640.0_f32, 14.0_f32),
            (1050.0, 14.0),
            (1125.0, 15.0),
            (1200.0, 16.0),
            (2560.0, 16.0),
        ] {
            assert_eq!(rem_size_for_width(width), expected_rem);
            let dark = ui_style(width, false, UiThemeMode::Dark);
            assert!(dark.dark);
            assert_eq!(dark.palette, Palette::DARK);
            assert_eq!(dark.rem_size, expected_rem);
            let light = ui_style(width, true, UiThemeMode::Light);
            assert!(!light.dark);
            assert_eq!(light.palette, Palette::LIGHT);
            let system_dark = ui_style(width, true, UiThemeMode::System);
            assert!(system_dark.dark);
            assert_eq!(system_dark.palette, Palette::DARK);
            let system_light = ui_style(width, false, UiThemeMode::System);
            assert!(!system_light.dark);
            assert_eq!(system_light.palette, Palette::LIGHT);
            assert_eq!(dark.rem(HAIRLINE_REM), expected_rem * HAIRLINE_REM);
            assert_eq!(dark.scale(BODY_TEXT_REM), expected_rem * BODY_TEXT_REM);
        }
    }

    fn surfaces_view(_: &(), _: &mut Cx<()>) -> El {
        let ui = ui_style(1100.0, true, UiThemeMode::System);
        let control = checkbox_control(&ui, "surface-check", "Enabled", true, true);
        col()
            .key("surfaces-root")
            .w_full()
            .h_full()
            .gap(ui.rem(SPACE_2_REM))
            .child(
                pane_styled(&ui, "pane-main", "group", "Main pane").child(pane_header(
                    &ui,
                    "pane-main",
                    "Controls",
                    "▶",
                    ui.palette.accent,
                )),
            )
            .child(named_pane(&ui, "named-pane", "named-pane", "Named pane"))
            .child(focusable_pane(&ui, "focusable-pane", "Focusable pane"))
            .child(card(&ui, "card-basic", "Basic card"))
            .child(group_card(
                &ui,
                "card-group",
                "Group",
                "◉",
                ui.palette.accent,
            ))
            .child(toolbar(&ui, "toolbar-main", "Capture toolbar"))
            .child(titled_pane(
                &ui,
                "titled-pane",
                "Titled pane",
                card_title(&ui, "Title"),
            ))
            .child(metric_tile(&ui, "metric-tile", "Events", "1.2 k"))
            .child(value_box(&ui, "value-box", "capture.mcap", true))
            .child(status_badge(
                &ui,
                "status-badge",
                "Live",
                ui.palette.success,
            ))
            .child(status_chip(
                &ui,
                "status-chip",
                "Paused",
                "Preview is paused",
                ui.palette.warning,
            ))
            .child(labelled_row(
                &ui,
                "⚙",
                ui.palette.accent,
                "Label Name",
                Some("Detail line".to_owned()),
                control,
            ))
            .child(form_row(
                &ui,
                "form-row",
                "Recording",
                Some("Write raw events".to_owned()),
                el().key("form-control"),
            ))
            .child(toggle_tile(
                &ui,
                "◉",
                ui.palette.success,
                "Toggle tile",
                el(),
            ))
            .child(disclosure_control(
                &ui,
                "disclosure-surface",
                "Advanced",
                true,
            ))
            .child(row_divider(&ui).key("divider-row"))
            .child(action_row(&ui).child(button(
                &ui,
                "action-row-button",
                "Apply",
                ButtonTone::Primary,
                true,
            )))
    }

    #[test]
    fn surfaces_render_keyed_roles_and_labels() -> Result<(), String> {
        let mut rt = Runtime::new((), surfaces_view, (1100.0, 1600.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let tree = rt.accessibility_json();
        for (key, role, name) in [
            ("pane-main", "group", "Main pane"),
            ("named-pane", "group", "Named pane"),
            ("focusable-pane", "group", "Focusable pane"),
            ("card-basic", "group", "Basic card"),
            ("card-group", "group", "Group"),
            ("toolbar-main", "toolbar", "Capture toolbar"),
            ("titled-pane", "group", "Titled pane"),
            ("pane-main-title", "heading", "Controls"),
            ("card-group-title", "heading", "Group"),
            ("metric-tile", "group", "Events"),
            ("value-box", "label", "capture.mcap"),
            ("status-badge", "status", "Live"),
            ("status-chip", "status", "Paused"),
            ("labelled-row-label-Label-Name", "label", "Label Name"),
            ("form-row", "group", "Recording"),
            ("disclosure-surface", "button", "Advanced"),
            ("action-row-button", "button", "Apply"),
        ] {
            assert_eq!(role_of(&tree, key), Some(role), "role for {key}");
            assert_eq!(name_of(&tree, key), Some(name), "name for {key}");
        }
        assert!(has_state(&tree, "disclosure-surface", "expanded"));
        assert!(!has_state(&tree, "action-row-button", "disabled"));
        Ok(())
    }

    fn controls_view(_: &(), _: &mut Cx<()>) -> El {
        let ui = ui_style(1100.0, true, UiThemeMode::System);
        let segments = vec![
            segmented_choice(&ui, "segment-live", "Live", "Live view", true, noop_state),
            segmented_choice(
                &ui,
                "segment-bench",
                "Bench",
                "Bench view",
                false,
                noop_state,
            ),
        ];
        let tabs = vec![
            view_tab(
                &ui,
                "tab-overview",
                "Overview",
                "Overview panel",
                true,
                noop_state,
            ),
            view_tab(
                &ui,
                "tab-details",
                "Details",
                "Details panel",
                false,
                noop_state,
            ),
        ];
        let popup = popup_menu(
            &ui,
            "sort-popup-menu",
            "Sort options",
            vec![
                popup_menu_item(
                    &ui,
                    PopupMenuItemSpec::new("sort-newest", "Newest")
                        .with_detail("Newest first")
                        .with_selected(true),
                    noop_state,
                ),
                popup_menu_item(
                    &ui,
                    PopupMenuItemSpec::new("sort-oldest", "Oldest").with_detail("Oldest first"),
                    noop_state,
                ),
            ],
        );
        col()
            .key("controls-root")
            .w_full()
            .h_full()
            .gap(ui.rem(SPACE_2_REM))
            .child(
                row()
                    .key("button-row")
                    .gap(ui.rem(SPACE_1_REM))
                    .children(vec![
                        button(&ui, "button-primary", "Start", ButtonTone::Primary, true),
                        button(&ui, "button-secondary", "Open", ButtonTone::Secondary, true),
                        button(&ui, "button-danger", "Delete", ButtonTone::Danger, true),
                        button(&ui, "button-ghost", "Dismiss", ButtonTone::Ghost, true),
                        button_with_action(
                            &ui,
                            "button-action",
                            "Run",
                            ButtonTone::Primary,
                            true,
                            noop_state,
                        ),
                        button_with_reason(
                            &ui,
                            "button-disabled",
                            "Unavailable",
                            ButtonTone::Secondary,
                            false,
                            Some("Recording is active"),
                            noop_state,
                        ),
                    ]),
            )
            .child(row().gap(ui.rem(SPACE_2_REM)).children(vec![
                popup_menu_button(
                    &ui,
                    "sort-trigger",
                    "Sort",
                    "Choose a sort order",
                    true,
                    noop_state,
                ),
                anchored_popup(
                    &ui,
                    "sort-popup",
                    "sort-trigger",
                    Side::Bottom,
                    Align::Start,
                    0.5,
                    popup,
                ),
            ]))
            .child(segmented_control(&ui, "segmented-mode", "Mode", segments))
            .child(row().gap(ui.rem(SPACE_2_REM)).children(vec![
                toggle_switch(
                    &ui,
                    "switch-live",
                    "Live events",
                    "Toggle live preview",
                    true,
                    noop_state,
                ),
                checkbox_control(&ui, "checkbox-enabled", "Paused", true, true),
                checkbox_control(&ui, "checkbox-disabled", "Locked", false, false),
                radio_control(&ui, "radio-a", "Option A", "First option", true, true),
                radio_button(
                    &ui,
                    "radio-b",
                    "Option B",
                    "Second option",
                    false,
                    true,
                    noop_state,
                ),
                disclosure_button(&ui, "disclosure-button", "More", false, noop_state),
                view_tab_remove_button(&ui, "tab-remove", "Close tab", "Close details", noop_state),
            ]))
            .child(tab_strip(&ui, "tab-strip", "Views", tabs))
            .child(choice_button(
                &ui,
                "choice-selected",
                "Selected choice",
                true,
                noop_state,
            ))
            .child(disabled_surface(&ui))
    }

    fn disabled_surface(ui: &UiStyle) -> El {
        row().key("compact-row").children(vec![
            button_compact(ui, "compact-primary", "Compact", ButtonTone::Primary, true),
            icon_button(ui, "icon-settings", "Settings", "⚙", true),
            boolean_control(ui, "boolean-on", "Boolean", true, true, noop_state),
            radio_control(
                ui,
                "radio-disabled",
                "Disabled radio",
                "Unavailable",
                false,
                false,
            ),
        ])
    }

    #[test]
    fn controls_render_roles_states_and_labels() -> Result<(), String> {
        let mut rt = Runtime::new((), controls_view, (1100.0, 1400.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let tree = rt.accessibility_json();
        for (key, role, name) in [
            ("button-primary", "button", "Start"),
            ("button-secondary", "button", "Open"),
            ("button-danger", "button", "Delete"),
            ("button-ghost", "button", "Dismiss"),
            ("button-disabled", "button", "Unavailable"),
            ("sort-trigger", "button", "Sort, open choices"),
            ("sort-newest", "menu-item-radio", "Newest"),
            ("sort-popup-menu", "group", "Sort options"),
            ("segmented-mode", "radio-group", "Mode"),
            ("segment-live", "radio-button", "Live"),
            ("switch-live", "switch", "Live events"),
            ("checkbox-enabled", "check-box", "Paused"),
            ("checkbox-disabled", "check-box", "Locked"),
            ("radio-a", "radio-button", "Option A"),
            ("radio-b", "radio-button", "Option B"),
            ("disclosure-button", "button", "More"),
            ("tab-strip", "tab-list", "Views"),
            ("tab-overview", "tab", "Overview"),
            ("tab-remove", "button", "Close tab"),
            ("choice-selected", "button", "Selected choice"),
            ("compact-primary", "button", "Compact"),
            ("icon-settings", "button", "Settings"),
            ("boolean-on", "check-box", "Boolean"),
            ("radio-disabled", "radio-button", "Disabled radio"),
        ] {
            assert_eq!(role_of(&tree, key), Some(role), "role for {key}");
            assert_eq!(name_of(&tree, key), Some(name), "name for {key}");
        }
        assert!(has_state(&tree, "button-disabled", "disabled"));
        assert!(has_state(&tree, "checkbox-disabled", "disabled"));
        assert!(has_state(&tree, "radio-disabled", "disabled"));
        assert!(has_state(&tree, "sort-trigger", "expanded"));
        assert!(has_state(&tree, "switch-live", "checked"));
        assert!(has_state(&tree, "checkbox-enabled", "checked"));
        assert!(has_state(&tree, "checkbox-disabled", "unchecked"));
        assert!(has_state(&tree, "radio-a", "checked"));
        assert!(has_state(&tree, "segment-live", "checked"));
        assert!(has_state(&tree, "sort-newest", "checked"));
        assert!(has_state(&tree, "tab-overview", "selected"));
        assert!(has_state(&tree, "disclosure-button", "collapsed"));
        assert!(find(&tree, "sort-popup").is_some());
        assert_eq!(
            find(&tree, "sort-trigger")
                .and_then(|node| node.get("hasPopup"))
                .and_then(Value::as_str),
            Some("menu")
        );
        assert!(
            find(&tree, "button-disabled")
                .and_then(|node| node.get("description"))
                .and_then(Value::as_str)
                == Some("Recording is active")
        );
        assert!(has_action(&tree, "button-action", "click"));
        assert!(!has_action(&tree, "button-disabled", "click"));
        Ok(())
    }

    fn feedback_view(_: &(), _: &mut Cx<()>) -> El {
        let ui = ui_style(1100.0, true, UiThemeMode::System);
        let dismiss: Rc<Cell<u32>> = Rc::new(Cell::new(0));
        let dismiss_for_view = dismiss.clone();
        let entry = NotificationEntry::new(
            "entry-1",
            "alert-entry-1",
            "dismiss-entry-1",
            "Dismiss",
            AlertState::danger("Recording failed", "Disk full").with_detail("Free space"),
        );
        let droplet = StatusDroplet::new(
            "evk4-droplet",
            "EVK4 preview",
            "EVK4",
            "Previewing",
            StatusTone::Active,
        )
        .with_detail_lines(vec!["EVK4 serial 42".to_owned()])
        .with_error("USB stalled")
        .with_action_hint("Click to pause")
        .with_hovered(true)
        .with_open_left(true);
        col()
            .key("feedback-root")
            .w_full()
            .h_full()
            .gap(ui.rem(SPACE_2_REM))
            .child(alert(
                &ui,
                "warning-alert",
                AlertState::warning("Camera check", "No camera detected")
                    .with_lines(vec!["USB device absent".to_owned(), "Reconnect".to_owned()])
                    .with_detail("Bench setup"),
                vec![row().key("alert-body-row").child(text("Body"))],
                vec![button(
                    &ui,
                    "alert-action",
                    "Retry",
                    ButtonTone::Primary,
                    true,
                )],
            ))
            .child(status_droplet_expanded(
                &ui,
                &droplet,
                true,
                Some("Click to pause"),
                move |_: &mut (), _: &mut Tx| {
                    dismiss_for_view.set(dismiss_for_view.get() + 1);
                },
            ))
            .child(status_droplet(
                &ui,
                &StatusDroplet::new(
                    "piezo-droplet",
                    "Piezo contact",
                    "Piezo",
                    "Streaming",
                    StatusTone::Active,
                ),
                false,
            ))
            .child(notification_tray::<()>(
                &ui,
                vec![entry],
                move |_: &mut (), _key: &str, _tx: &mut Tx| {
                    dismiss.set(dismiss.get() + 1);
                },
            ))
    }

    #[test]
    fn alerts_droplets_and_notification_tray_render_semantics() -> Result<(), String> {
        let mut rt = Runtime::new((), feedback_view, (1100.0, 900.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let tree = rt.accessibility_json();
        for (key, role, name) in [
            ("warning-alert", "alert", "Camera check"),
            ("alert-action", "button", "Retry"),
            ("evk4-droplet", "button", "EVK4 preview: Previewing"),
            ("evk4-droplet-popover", "tooltip", "EVK4 preview details"),
            ("piezo-droplet", "status", "Piezo contact: Streaming"),
            ("notification-tray", "complementary", "Notifications"),
            ("alert-entry-1", "alert", "Recording failed"),
            ("dismiss-entry-1", "button", "Dismiss"),
        ] {
            assert_eq!(role_of(&tree, key), Some(role), "role for {key}");
            assert_eq!(name_of(&tree, key), Some(name), "name for {key}");
        }
        assert!(
            find(&tree, "warning-alert")
                .and_then(|node| node.get("description"))
                .and_then(Value::as_str)
                == Some("USB device absent Reconnect Bench setup")
        );
        assert!(
            find(&tree, "alert-entry-1")
                .and_then(|node| node.get("description"))
                .and_then(Value::as_str)
                == Some("Disk full Free space")
        );
        assert!(find(&tree, "evk4-droplet-popover").is_some());
        Ok(())
    }

    fn rem_scaling_view(_: &(), cx: &mut Cx<()>) -> El {
        let width = cx.window_width();
        let ui = ui_style(width, true, UiThemeMode::System);
        col()
            .key("rem-root")
            .w_full()
            .h_full()
            .child(value_box(&ui, "rem-box", "1.2 k events", false))
            .child(button(
                &ui,
                "rem-button",
                "Scale",
                ButtonTone::Primary,
                true,
            ))
    }

    fn bounds_height(tree: &Value, key: &str) -> Option<f64> {
        find(tree, key)?.get("bounds")?.as_array()?.get(3)?.as_f64()
    }

    #[test]
    fn rendered_metrics_follow_the_viewport_rem() -> Result<(), String> {
        let mut narrow = Runtime::new((), rem_scaling_view, (640.0, 400.0), Env::new(true, 1.0));
        narrow.frame(0.0);
        let narrow_tree = narrow.accessibility_json();
        let mut wide = Runtime::new((), rem_scaling_view, (1600.0, 400.0), Env::new(true, 1.0));
        wide.frame(0.0);
        let wide_tree = wide.accessibility_json();
        let narrow_height = bounds_height(&narrow_tree, "rem-box")
            .ok_or_else(|| "narrow rem-box bounds".to_owned())?;
        let wide_height =
            bounds_height(&wide_tree, "rem-box").ok_or_else(|| "wide rem-box bounds".to_owned())?;
        assert!(
            wide_height > narrow_height,
            "rem must scale with viewport: {narrow_height} -> {wide_height}"
        );
        Ok(())
    }

    fn scaffold_view(_: &(), cx: &mut Cx<()>) -> El {
        let placeholder = placeholder_view("Placeholder", "scaffold-placeholder", cx);
        col()
            .key("scaffold-root")
            .w_full()
            .h_full()
            .child(pane("scaffold-pane", "Scaffold pane", true))
            .child(action_button("scaffold-action", "Run", true, noop_state))
            .child(placeholder)
    }

    #[test]
    fn scaffold_exports_remain_usable() -> Result<(), String> {
        let mut rt = Runtime::new((), scaffold_view, (1100.0, 800.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let tree = rt.accessibility_json();
        assert_eq!(role_of(&tree, "scaffold-pane"), Some("group"));
        assert_eq!(name_of(&tree, "scaffold-pane"), Some("Scaffold pane"));
        assert_eq!(role_of(&tree, "scaffold-action"), Some("button"));
        assert_eq!(name_of(&tree, "scaffold-action"), Some("Run"));
        assert!(find(&tree, "scaffold-placeholder").is_some());
        Ok(())
    }
}
