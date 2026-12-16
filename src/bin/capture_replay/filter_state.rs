use event_filters::{EventFilterPipeline, FilterCounts, FilterSpec};
use native_stream_types::{NativeEvent, SensorGeometry};

pub(super) enum FilterChange {
    Set(Vec<FilterSpec>),
    Bypass(bool),
    Reset,
}

enum FilterStatus {
    Active {
        pipeline: EventFilterPipeline,
        filters: Vec<FilterSpec>,
        counts: Option<FilterCounts>,
    },
    Bypassed {
        pipeline: EventFilterPipeline,
        filters: Vec<FilterSpec>,
    },
}

pub(super) struct FilterState {
    geometry: SensorGeometry,
    status: FilterStatus,
}

impl FilterState {
    pub(super) fn new(width: u32, height: u32) -> Result<Self, String> {
        let geometry = SensorGeometry::new(width, height)
            .map_err(|error| format!("replay filter geometry: {error}"))?;
        let pipeline = EventFilterPipeline::new(geometry.width(), geometry.height(), Vec::new())
            .map_err(|error| format!("replay filter pipeline: {error}"))?;
        Ok(Self {
            geometry,
            status: FilterStatus::Active {
                pipeline,
                filters: Vec::new(),
                counts: None,
            },
        })
    }

    pub(super) fn prepare(&self, change: FilterChange) -> Result<Self, String> {
        let (filters, bypassed) = match change {
            FilterChange::Set(filters) => (filters, false),
            FilterChange::Bypass(bypassed) => (self.filters().to_vec(), bypassed),
            FilterChange::Reset => (Vec::new(), false),
        };
        let configured = if bypassed {
            Vec::new()
        } else {
            filters.clone()
        };
        let pipeline =
            EventFilterPipeline::new(self.geometry.width(), self.geometry.height(), configured)?;
        let status = if bypassed {
            FilterStatus::Bypassed { pipeline, filters }
        } else {
            FilterStatus::Active {
                pipeline,
                filters,
                counts: None,
            }
        };
        Ok(Self {
            geometry: self.geometry,
            status,
        })
    }

    #[cfg(test)]
    pub(super) fn set_filters(&mut self, filters: Vec<FilterSpec>) -> Result<(), String> {
        let prepared = self.prepare(FilterChange::Set(filters))?;
        *self = prepared;
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn set_bypass(&mut self, bypassed: bool) -> Result<(), String> {
        let prepared = self.prepare(FilterChange::Bypass(bypassed))?;
        *self = prepared;
        Ok(())
    }

    pub(super) fn reset_temporal(&mut self) {
        match &mut self.status {
            FilterStatus::Active { pipeline, .. } | FilterStatus::Bypassed { pipeline, .. } => {
                pipeline.reset();
            }
        }
    }

    pub(super) fn apply(
        &mut self,
        events: &mut Vec<NativeEvent>,
        generation: u64,
    ) -> Result<(), String> {
        match &mut self.status {
            FilterStatus::Active {
                pipeline, counts, ..
            } => {
                let next = pipeline.apply(events, generation, false)?;
                *counts = Some(next);
                Ok(())
            }
            FilterStatus::Bypassed { pipeline, .. } => {
                pipeline.apply(events, generation, false)?;
                Ok(())
            }
        }
    }

    pub(super) fn filters(&self) -> &[FilterSpec] {
        match &self.status {
            FilterStatus::Active { filters, .. } | FilterStatus::Bypassed { filters, .. } => {
                filters
            }
        }
    }

    pub(super) fn filters_bypassed(&self) -> bool {
        matches!(self.status, FilterStatus::Bypassed { .. })
    }

    pub(super) fn filter_counts(&self) -> Option<&FilterCounts> {
        match &self.status {
            FilterStatus::Active { counts, .. } => counts.as_ref(),
            FilterStatus::Bypassed { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let mut state = FilterState::new(8, 8).unwrap();
        state.set_bypass(true).unwrap();
        assert!(state.filters_bypassed());
        assert!(state.filters().is_empty());
        let filters = vec![FilterSpec::Polarity {
            include_on: true,
            include_off: false,
        }];
        state.set_filters(filters.clone()).unwrap();
        assert!(!state.filters_bypassed());
        assert_eq!(state.filters(), filters.as_slice());
        assert!(state.filter_counts().is_none());
        let mut events = vec![event(10, true), event(20, false), event(30, true)];
        state.apply(&mut events, 1).unwrap();
        assert_eq!(events.len(), 2);
        let counts = state.filter_counts().expect("active filter counts");
        assert_eq!(counts.input_count, 3);
        assert_eq!(counts.retained_count, 2);
        state.set_bypass(true).unwrap();
        assert!(state.filters_bypassed());
        assert!(state.filter_counts().is_none());
        assert_eq!(state.filters(), filters.as_slice());
        state.set_bypass(false).unwrap();
        assert!(!state.filters_bypassed());
        assert_eq!(state.filters(), filters.as_slice());
    }

    #[test]
    fn prepare_leaves_existing_state_untouched() {
        let filters = vec![FilterSpec::Polarity {
            include_on: true,
            include_off: false,
        }];
        let mut state = FilterState::new(8, 8).unwrap();
        state.set_filters(filters.clone()).unwrap();
        let invalid = vec![
            FilterSpec::Polarity {
                include_on: true,
                include_off: false,
            },
            FilterSpec::Polarity {
                include_on: false,
                include_off: true,
            },
        ];
        assert!(state.prepare(FilterChange::Set(invalid)).is_err());
        assert_eq!(state.filters(), filters.as_slice());
        let mut events = vec![event(10, true), event(20, false)];
        state.apply(&mut events, 1).unwrap();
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
