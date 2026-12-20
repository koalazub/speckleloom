mod error;
mod math;
mod needle;
mod needle_math;
mod piezo;
mod replay_lvdt;
mod sparkline;
mod style;
mod timeline;

pub use error::*;
pub use math::*;
pub use needle::*;
pub use needle_math::*;
pub use piezo::*;
pub use replay_lvdt::*;
pub use sparkline::*;
pub use style::*;
pub use timeline::*;

#[derive(Default)]
pub struct PlotsState {
    pub piezo: PiezoPlotState,
    pub needle: NeedlePlotState,
    pub replay_lvdt: ReplayLvdtModel,
    pub sparkline: SparklineState,
    pub timeline: TimelinePlotState,
    pub needle_exploded: bool,
    pub selected_channel: u8,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rune_app::state::AppState;
    use rune::{Cx, El, Env, Key, KeyEvent, Runtime, col};

    fn test_view(state: &AppState, cx: &mut Cx<AppState>) -> El {
        col()
            .size(900.0, 1_000.0)
            .gap(8.0)
            .child(piezo_view(state, cx))
            .child(needle_view(state, cx))
            .child(timeline_view(state, cx))
    }

    fn runtime_state() -> AppState {
        let mut state = AppState::default();
        assert!(
            state
                .plots
                .timeline
                .set_bounds(SensorBounds::new(0, 1_000_000).expect("bounds"))
        );
        state
    }

    #[test]
    fn views_expose_stable_keys_roles_and_labels() {
        let mut rt = Runtime::new(
            runtime_state(),
            test_view,
            (900.0, 1_000.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let elements = rt.elements();
        let has = |key: &str, role: &str, label: &str| {
            elements.iter().any(|element| {
                element.key.as_deref() == Some(key)
                    && element.role == role
                    && element.label.as_deref() == Some(label)
            })
        };
        assert!(has("piezo-contact-pane", "group", "Piezo contact"));
        assert!(has(
            "piezo-contact-plot",
            "img",
            "Piezo contact quantiles and onsets"
        ));
        assert!(has("needle-pane", "group", "Needle"));
        assert!(has(
            "needle-mechanism-plot",
            "slider",
            "Needle displacement and target"
        ));
        assert!(has(
            "needle-waveform-plot",
            "img",
            "Drive waveform and LVDT signal"
        ));
        assert!(has(
            "needle-calibration-graph",
            "group",
            "LVDT calibration graph and handles"
        ));
        assert!(has("timeline-pane", "group", "Timeline"));
        assert!(has("replay-timeline-plot", "slider", "Replay timeline"));
    }

    #[test]
    fn focused_views_handle_keys_through_rune_runtime() {
        let mut rt = Runtime::new(
            runtime_state(),
            test_view,
            (900.0, 1_000.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("piezo-contact-plot", false));
        rt.frame(0.0);
        rt.key(KeyEvent::from(Key::Text("+".into())));
        rt.frame(0.0);
        assert!(rt.state.plots.piezo.viewport.zoom() > 1.0);
        rt.key(KeyEvent::from(Key::Text("0".into())));
        rt.frame(0.0);
        assert_eq!(rt.state.plots.piezo.viewport, PiezoViewport::default());
        rt.update(|_, tx| tx.focus("replay-timeline-plot", false));
        rt.frame(0.0);
        rt.key(KeyEvent::from(Key::Right));
        rt.frame(0.0);
        assert!(rt.state.plots.timeline.cursor_us > 0);
        rt.key(KeyEvent::from(Key::Home));
        rt.frame(0.0);
        assert_eq!(rt.state.plots.timeline.cursor_us, 0);
    }
}
