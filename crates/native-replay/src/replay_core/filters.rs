use event_filters::{EventFilterPipeline, FilterCounts, FilterSpec};
use native_stream_types::{NativeEvent, SensorGeometry};

pub enum FilterChange {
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

pub struct FilterState {
    geometry: SensorGeometry,
    status: FilterStatus,
}

impl FilterState {
    pub fn new(width: u32, height: u32) -> Result<Self, String> {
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

    pub fn prepare(&self, change: FilterChange) -> Result<Self, String> {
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

    pub fn set_filters(&mut self, filters: Vec<FilterSpec>) -> Result<(), String> {
        let prepared = self.prepare(FilterChange::Set(filters))?;
        *self = prepared;
        Ok(())
    }

    pub fn set_bypass(&mut self, bypassed: bool) -> Result<(), String> {
        let prepared = self.prepare(FilterChange::Bypass(bypassed))?;
        *self = prepared;
        Ok(())
    }

    pub fn reset_temporal(&mut self) {
        match &mut self.status {
            FilterStatus::Active { pipeline, .. } | FilterStatus::Bypassed { pipeline, .. } => {
                pipeline.reset();
            }
        }
    }

    pub fn apply(&mut self, events: &mut Vec<NativeEvent>, generation: u64) -> Result<(), String> {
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

    pub fn filters(&self) -> &[FilterSpec] {
        match &self.status {
            FilterStatus::Active { filters, .. } | FilterStatus::Bypassed { filters, .. } => {
                filters
            }
        }
    }

    pub fn filters_bypassed(&self) -> bool {
        matches!(self.status, FilterStatus::Bypassed { .. })
    }

    pub fn filter_counts(&self) -> Option<&FilterCounts> {
        match &self.status {
            FilterStatus::Active { counts, .. } => counts.as_ref(),
            FilterStatus::Bypassed { .. } => None,
        }
    }
}
