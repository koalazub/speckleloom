use std::error::Error;
use std::path::PathBuf;

use prophesee_capture::rune_app::entry;
use prophesee_capture::rune_app::headless::HeadlessScene;
use prophesee_capture::rune_app::shell::{CentreView, LeftRailTab};
use prophesee_capture::rune_app::state::AppState;
use prophesee_capture::rune_ui::layout::{
    SHELL_MIN_CENTRE_WIDTH_REM, ShellLayoutInput, ShellMode, resolve_shell_layout,
};
use prophesee_capture::rune_ui::tokens::{
    COLLAPSED_RAIL_WIDTH_REM, MIN_SHELL_VIEWPORT_HEIGHT, RAIL_DEFAULT_WIDTH_REM, RAIL_MIN_WIDTH_REM,
};
use rune::{Env, Runtime};
use serde_json::{Value, json};

type TestResult<T> = Result<T, Box<dyn Error>>;

const WIDE: (f32, f32) = (1100.0, 800.0);
const COMPACT: (f32, f32) = (640.0, 480.0);

fn mount(state: AppState, size: (f32, f32), system_dark: bool) -> Runtime<AppState> {
    let mut rt = entry::headless_app(state).headless_runtime(size, Env::new(system_dark, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    rt
}

fn strip_layout_fields(value: &mut Value) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    for key in ["bounds", "scroll", "selection", "shortcut"] {
        object.remove(key);
    }
    if let Some(children) = object.get_mut("children").and_then(Value::as_array_mut) {
        for child in children {
            strip_layout_fields(child);
        }
    }
}

fn normalized_tree(rt: &Runtime<AppState>) -> TestResult<Value> {
    let raw = rune::rune_json::to_string(&rt.accessibility_json())
        .map_err(|error| std::io::Error::other(error))?;
    let mut value: Value = serde_json::from_str(&raw)?;
    strip_layout_fields(&mut value);
    Ok(value)
}

fn golden_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/a11y/golden")
        .join(format!("{name}.json"))
}

fn assert_golden(name: &str, value: &Value) -> TestResult<()> {
    let actual = format!("{}\n", serde_json::to_string_pretty(value)?);
    let path = golden_path(name);
    if std::env::var_os("RUNE_BLESS").is_some_and(|value| value != "0") {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, actual)?;
        return Ok(());
    }
    let expected = std::fs::read_to_string(&path).map_err(|error| {
        std::io::Error::other(format!(
            "missing golden {}; run with RUNE_BLESS=1: {error}",
            path.display()
        ))
    })?;
    let expected = expected.replace("\r\n", "\n");
    if expected != actual {
        let tmp = std::env::var_os("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let fresh = tmp.join(format!("rune-a11y-{name}.json"));
        std::fs::write(&fresh, &actual)?;
        let line = expected
            .lines()
            .zip(actual.lines())
            .position(|(left, right)| left != right)
            .unwrap_or_else(|| expected.lines().count().min(actual.lines().count()));
        return Err(std::io::Error::other(format!(
            "accessibility golden differs: {name} at line {}; fresh copy {}; accept with RUNE_BLESS=1 after review",
            line + 1,
            fresh.display()
        ))
        .into());
    }
    Ok(())
}

#[test]
fn shell_layout_decision_golden_covers_breakpoints_themes_and_clamped_widths() -> TestResult<()> {
    let cases = [
        ("compact_640x480", 640.0, 480.0, 17.5, false, 19.0, false),
        ("below_min_height", 1100.0, 640.0, 17.5, false, 19.0, false),
        ("narrow_740x480", 740.0, 480.0, 17.5, false, 19.0, false),
        ("stacked_900x700", 900.0, 700.0, 17.5, false, 19.0, false),
        ("rails_1100x800", 1100.0, 800.0, 17.5, false, 19.0, false),
        ("rails_1280x800", 1280.0, 800.0, 17.5, false, 19.0, false),
        ("rails_1440x900", 1440.0, 900.0, 17.5, false, 19.0, false),
        ("rails_1920x1080", 1920.0, 1080.0, 17.5, false, 19.0, false),
        (
            "both_collapsed_900x700",
            900.0,
            700.0,
            17.5,
            true,
            19.0,
            true,
        ),
        (
            "left_collapsed_1100x800",
            1100.0,
            800.0,
            17.5,
            true,
            19.0,
            false,
        ),
        (
            "oversized_left_1440x900",
            1440.0,
            900.0,
            42.0,
            false,
            19.0,
            false,
        ),
        (
            "invalid_widths_1280x800",
            1280.0,
            800.0,
            -5.0,
            false,
            f32::NAN,
            false,
        ),
    ];
    let mut decisions = Vec::new();
    for (name, width, height, left_rem, left_collapsed, right_rem, right_collapsed) in cases {
        let decision = resolve_shell_layout(ShellLayoutInput {
            viewport_width: width,
            viewport_height: height,
            left_width_rem: left_rem,
            left_collapsed,
            right_width_rem: right_rem,
            right_collapsed,
        });
        let mode = match decision.mode {
            ShellMode::Rails => "rails",
            ShellMode::Stacked => "stacked",
        };
        let minimum_centre = SHELL_MIN_CENTRE_WIDTH_REM * decision.rem_size;
        if decision.mode == ShellMode::Rails && decision.centre_width_pts + 0.001 < minimum_centre {
            return Err(std::io::Error::other(format!(
                "{name} docked rails with centre {} below {minimum_centre}",
                decision.centre_width_pts
            ))
            .into());
        }
        decisions.push(json!({
            "name": name,
            "input": {
                "viewport_width": if width.is_finite() { width } else { 0.0 },
                "viewport_height": if height.is_finite() { height } else { 0.0 },
                "left_width_rem": format!("{left_rem:?}"),
                "left_collapsed": left_collapsed,
                "right_width_rem": format!("{right_rem:?}"),
                "right_collapsed": right_collapsed,
            },
            "decision": {
                "mode": mode,
                "rem_size": decision.rem_size,
                "left_width_pts": round_3(decision.left_width_pts),
                "right_width_pts": round_3(decision.right_width_pts),
                "centre_width_pts": round_3(decision.centre_width_pts),
            },
        }));
    }
    let golden = json!({
        "contract": {
            "min_centre_width_rem": SHELL_MIN_CENTRE_WIDTH_REM,
            "min_viewport_height": MIN_SHELL_VIEWPORT_HEIGHT,
            "min_rail_width_rem": RAIL_MIN_WIDTH_REM,
            "default_rail_width_rem": RAIL_DEFAULT_WIDTH_REM,
            "collapsed_rail_width_rem": COLLAPSED_RAIL_WIDTH_REM,
        },
        "decisions": decisions,
    });
    assert_golden("layout-decisions", &golden)
}

fn round_3(value: f32) -> f64 {
    (f64::from(value) * 1000.0).round() / 1000.0
}

#[test]
fn capture_idle_dark_wide_accessibility_golden() -> TestResult<()> {
    let rt = mount(AppState::default(), WIDE, true);
    assert_golden("capture-idle-dark-wide", &normalized_tree(&rt)?)
}

#[test]
fn capture_idle_light_wide_accessibility_golden() -> TestResult<()> {
    let rt = mount(AppState::default(), WIDE, false);
    assert_golden("capture-idle-light-wide", &normalized_tree(&rt)?)
}

#[test]
fn capture_compact_stacked_accessibility_golden() -> TestResult<()> {
    let rt = mount(AppState::default(), COMPACT, true);
    assert_golden("capture-compact-stacked", &normalized_tree(&rt)?)
}

#[test]
fn capture_running_synthetic_scan_view_golden() -> TestResult<()> {
    let mut state = AppState::default();
    HeadlessScene::Capture.apply(&mut state);
    let rt = mount(state, WIDE, true);
    assert_golden("capture-running-synthetic", &normalized_tree(&rt)?)
}

#[test]
fn capture_needle_page_accessibility_golden() -> TestResult<()> {
    let mut state = AppState::default();
    state.shell.set_centre_view(CentreView::Needle);
    let rt = mount(state, WIDE, true);
    assert_golden("capture-needle-page", &normalized_tree(&rt)?)
}

#[test]
fn capture_bench_tab_accessibility_golden() -> TestResult<()> {
    let mut state = AppState::default();
    state.shell.select_left_tab(LeftRailTab::Bench);
    let rt = mount(state, WIDE, true);
    assert_golden("capture-bench-tab", &normalized_tree(&rt)?)
}
