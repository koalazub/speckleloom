#[allow(unused_imports)]
pub(super) use native_replay::replay_core::{FilterChange, FilterState};

#[cfg(test)]
mod tests {
    use super::*;
    use native_stream_types::NativeEvent;

    fn event(t_us: u64, on: bool) -> NativeEvent {
        NativeEvent {
            t_us,
            x: 1,
            y: 1,
            on,
        }
    }

    #[test]
    fn set_filters_resets_bypass_and_reports_counts_after_apply() {
        let mut state = FilterState::new(8, 8).expect("replay filter state test operation");
        state
            .set_bypass(true)
            .expect("replay filter state test operation");
        assert!(state.filters_bypassed());
        assert!(state.filters().is_empty());
        let filters = vec![event_filters::FilterSpec::Polarity {
            include_on: true,
            include_off: false,
        }];
        state
            .set_filters(filters.clone())
            .expect("replay filter state test operation");
        assert!(!state.filters_bypassed());
        assert_eq!(state.filters(), filters.as_slice());
        assert!(state.filter_counts().is_none());
        let mut events = vec![event(10, true), event(20, false), event(30, true)];
        state
            .apply(&mut events, 1)
            .expect("replay filter state test operation");
        assert_eq!(events.len(), 2);
        let counts = state.filter_counts().expect("active filter counts");
        assert_eq!(counts.input_count, 3);
        assert_eq!(counts.retained_count, 2);
        state
            .set_bypass(true)
            .expect("replay filter state test operation");
        assert!(state.filters_bypassed());
        assert!(state.filter_counts().is_none());
        assert_eq!(state.filters(), filters.as_slice());
        state
            .set_bypass(false)
            .expect("replay filter state test operation");
        assert!(!state.filters_bypassed());
        assert_eq!(state.filters(), filters.as_slice());
    }

    #[test]
    fn prepare_leaves_existing_state_untouched() {
        let filters = vec![event_filters::FilterSpec::Polarity {
            include_on: true,
            include_off: false,
        }];
        let mut state = FilterState::new(8, 8).expect("replay filter state test operation");
        state
            .set_filters(filters.clone())
            .expect("replay filter state test operation");
        let invalid = vec![
            event_filters::FilterSpec::Polarity {
                include_on: true,
                include_off: false,
            },
            event_filters::FilterSpec::Polarity {
                include_on: false,
                include_off: true,
            },
        ];
        assert!(state.prepare(FilterChange::Set(invalid)).is_err());
        assert_eq!(state.filters(), filters.as_slice());
        let mut events = vec![event(10, true), event(20, false)];
        state
            .apply(&mut events, 1)
            .expect("replay filter state test operation");
        assert_eq!(events.len(), 1);
        let prepared = state
            .prepare(FilterChange::Bypass(true))
            .expect("prepared bypass");
        assert!(prepared.filters_bypassed());
        assert_eq!(state.filters(), filters.as_slice());
        assert!(!state.filters_bypassed());
        assert!(state.filter_counts().is_some());
    }
}
