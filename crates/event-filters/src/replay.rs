use std::{
    error::Error,
    fmt::{Display, Formatter},
};

pub const SENSOR_TIME_END_EXCLUSIVE_MAX: u128 = 1_u128 << 64;
pub const DEFAULT_PLAYBACK_RATE: f64 = 1.0;
pub const MIN_PLAYBACK_RATE: f64 = 0.1;
pub const MAX_PLAYBACK_RATE: f64 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlaybackRateError;

impl Display for PlaybackRateError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "Playback speed must be between {MIN_PLAYBACK_RATE}x and {MAX_PLAYBACK_RATE}x."
        )
    }
}

impl Error for PlaybackRateError {}

pub fn validate_playback_rate(rate: f64) -> Result<f64, PlaybackRateError> {
    if !rate.is_finite() || !(MIN_PLAYBACK_RATE..=MAX_PLAYBACK_RATE).contains(&rate) {
        return Err(PlaybackRateError);
    }
    Ok(rate)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackSelectionError {
    EmptyRange {
        start_us: u64,
        end_us_exclusive: u128,
    },
    EndExceedsSensorBoundary {
        end_us_exclusive: u128,
    },
    UnorderedBounds {
        start_us: u64,
        end_us_inclusive: u64,
    },
    SelectionOutsideBounds,
    NonFiniteFraction,
}

impl Display for PlaybackSelectionError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyRange { .. } => formatter
                .write_str("The playback in point must come before the exclusive out point."),
            Self::EndExceedsSensorBoundary { .. } => formatter.write_str(
                "The replay exclusive end must not exceed the 2^64 sensor-time boundary.",
            ),
            Self::UnorderedBounds { .. } => {
                formatter.write_str("Inclusive replay time bounds must be ordered.")
            }
            Self::SelectionOutsideBounds => {
                formatter.write_str("The playback selection is outside the recording.")
            }
            Self::NonFiniteFraction => {
                formatter.write_str("The replay timeline position must be finite.")
            }
        }
    }
}

impl Error for PlaybackSelectionError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SensorTimeRange {
    pub start_us: u64,
    pub end_us_exclusive: u128,
}

impl SensorTimeRange {
    pub fn new(start_us: u64, end_us_exclusive: u128) -> Result<Self, PlaybackSelectionError> {
        if end_us_exclusive > SENSOR_TIME_END_EXCLUSIVE_MAX {
            return Err(PlaybackSelectionError::EndExceedsSensorBoundary { end_us_exclusive });
        }
        if end_us_exclusive <= u128::from(start_us) {
            return Err(PlaybackSelectionError::EmptyRange {
                start_us,
                end_us_exclusive,
            });
        }
        Ok(Self {
            start_us,
            end_us_exclusive,
        })
    }

    pub fn contains(self, sensor_time_us: u64) -> bool {
        sensor_time_us >= self.start_us && u128::from(sensor_time_us) < self.end_us_exclusive
    }

    pub fn contains_boundary(self, sensor_time_us: u128) -> bool {
        sensor_time_us >= u128::from(self.start_us) && sensor_time_us <= self.end_us_exclusive
    }

    pub fn includes(self, other: Self) -> bool {
        u128::from(other.start_us) >= u128::from(self.start_us)
            && other.end_us_exclusive <= self.end_us_exclusive
    }

    pub fn last_sensor_time_us(self) -> u64 {
        (self.end_us_exclusive - 1) as u64
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlaybackSelection {
    #[default]
    Empty,
    InPoint {
        in_point_us: u64,
    },
    OutPointExclusive {
        out_point_us_exclusive: u128,
    },
    Committed(SensorTimeRange),
}

impl PlaybackSelection {
    pub fn from_endpoints(
        in_point_us: Option<u64>,
        out_point_us_exclusive: Option<u128>,
    ) -> Result<Self, PlaybackSelectionError> {
        match (in_point_us, out_point_us_exclusive) {
            (Some(in_point_us), Some(out_point_us_exclusive)) => Ok(Self::Committed(
                SensorTimeRange::new(in_point_us, out_point_us_exclusive)?,
            )),
            (Some(in_point_us), None) => Ok(Self::InPoint { in_point_us }),
            (None, Some(out_point_us_exclusive)) => Ok(Self::OutPointExclusive {
                out_point_us_exclusive,
            }),
            (None, None) => Ok(Self::Empty),
        }
    }

    pub fn in_point_us(self) -> Option<u64> {
        match self {
            Self::InPoint { in_point_us } => Some(in_point_us),
            Self::Committed(range) => Some(range.start_us),
            Self::Empty | Self::OutPointExclusive { .. } => None,
        }
    }

    pub fn out_point_us_exclusive(self) -> Option<u128> {
        match self {
            Self::OutPointExclusive {
                out_point_us_exclusive,
            } => Some(out_point_us_exclusive),
            Self::Committed(range) => Some(range.end_us_exclusive),
            Self::Empty | Self::InPoint { .. } => None,
        }
    }

    pub fn committed(self) -> Option<SensorTimeRange> {
        match self {
            Self::Committed(range) => Some(range),
            _ => None,
        }
    }

    pub fn with_in_point(self, in_point_us: u64) -> Result<Self, PlaybackSelectionError> {
        match self {
            Self::OutPointExclusive {
                out_point_us_exclusive,
            } => Ok(Self::Committed(SensorTimeRange::new(
                in_point_us,
                out_point_us_exclusive,
            )?)),
            Self::Committed(range) => Ok(Self::Committed(SensorTimeRange::new(
                in_point_us,
                range.end_us_exclusive,
            )?)),
            Self::Empty | Self::InPoint { .. } => Ok(Self::InPoint { in_point_us }),
        }
    }

    pub fn with_out_point_exclusive(
        self,
        out_point_us_exclusive: u128,
    ) -> Result<Self, PlaybackSelectionError> {
        match self {
            Self::InPoint { in_point_us } => Ok(Self::Committed(SensorTimeRange::new(
                in_point_us,
                out_point_us_exclusive,
            )?)),
            Self::Committed(range) => Ok(Self::Committed(SensorTimeRange::new(
                range.start_us,
                out_point_us_exclusive,
            )?)),
            Self::Empty | Self::OutPointExclusive { .. } => Ok(Self::OutPointExclusive {
                out_point_us_exclusive,
            }),
        }
    }

    pub fn validate(self, bounds: SensorTimeBounds) -> Result<(), PlaybackSelectionError> {
        let valid = match self {
            Self::Empty => true,
            Self::InPoint { in_point_us } => bounds.contains(in_point_us),
            Self::OutPointExclusive {
                out_point_us_exclusive,
            } => bounds.contains_boundary(out_point_us_exclusive),
            Self::Committed(range) => bounds.includes(range),
        };
        if valid {
            Ok(())
        } else {
            Err(PlaybackSelectionError::SelectionOutsideBounds)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SensorTimeBounds {
    pub start_us: u64,
    pub end_us_inclusive: u64,
}

impl SensorTimeBounds {
    pub fn new(start_us: u64, end_us_inclusive: u64) -> Result<Self, PlaybackSelectionError> {
        if end_us_inclusive < start_us {
            return Err(PlaybackSelectionError::UnorderedBounds {
                start_us,
                end_us_inclusive,
            });
        }
        Ok(Self {
            start_us,
            end_us_inclusive,
        })
    }

    pub fn contains(self, sensor_time_us: u64) -> bool {
        sensor_time_us >= self.start_us && sensor_time_us <= self.end_us_inclusive
    }

    pub fn contains_boundary(self, sensor_time_us: u128) -> bool {
        sensor_time_us >= u128::from(self.start_us) && sensor_time_us <= self.end_us_exclusive()
    }

    pub fn end_us_exclusive(self) -> u128 {
        u128::from(self.end_us_inclusive) + 1
    }

    pub fn span_us(self) -> u128 {
        u128::from(self.end_us_inclusive) - u128::from(self.start_us)
    }

    pub fn elapsed_us(self, sensor_time_us: u64) -> u128 {
        self.elapsed_boundary_us(u128::from(sensor_time_us))
    }

    pub fn elapsed_boundary_us(self, sensor_time_us: u128) -> u128 {
        sensor_time_us.saturating_sub(u128::from(self.start_us))
    }

    pub fn fraction_at(self, sensor_time_us: u128) -> f64 {
        let start_us = u128::from(self.start_us);
        let span_us = self.span_us();
        if span_us == 0 {
            return if sensor_time_us > start_us { 1.0 } else { 0.0 };
        }
        sensor_time_us.saturating_sub(start_us).min(span_us) as f64 / span_us as f64
    }

    pub fn sensor_time_at_fraction(self, fraction: f32) -> Result<u64, PlaybackSelectionError> {
        if !fraction.is_finite() {
            return Err(PlaybackSelectionError::NonFiniteFraction);
        }
        let fraction = f64::from(fraction.clamp(0.0, 1.0));
        let offset_us = (self.span_us() as f64 * fraction).round() as u128;
        Ok((u128::from(self.start_us) + offset_us).min(u128::from(self.end_us_inclusive)) as u64)
    }

    pub fn as_exclusive_range(self) -> SensorTimeRange {
        SensorTimeRange {
            start_us: self.start_us,
            end_us_exclusive: self.end_us_exclusive(),
        }
    }

    pub fn includes(self, range: SensorTimeRange) -> bool {
        u128::from(range.start_us) >= u128::from(self.start_us)
            && range.end_us_exclusive <= self.end_us_exclusive()
    }

    pub fn last_sensor_time_us(self) -> u64 {
        self.end_us_inclusive
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        FilterError, FilterSpec, MAX_FILTER_STATE_BYTES, MAX_STATE_SENSOR_PIXELS,
        validate_filter_chain,
    };
    use native_stream_types::SensorGeometry;

    #[test]
    fn shared_time_domain_preserves_half_open_bounds_and_selection_transitions(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let range = SensorTimeRange::new(u64::MAX - 1, SENSOR_TIME_END_EXCLUSIVE_MAX)?;
        assert!(range.contains(u64::MAX));
        assert!(range.contains_boundary(SENSOR_TIME_END_EXCLUSIVE_MAX));
        assert_eq!(range.last_sensor_time_us(), u64::MAX);
        assert_eq!(
            SensorTimeRange::new(250, (1_u128 << 64) + 1),
            Err(PlaybackSelectionError::EndExceedsSensorBoundary {
                end_us_exclusive: (1_u128 << 64) + 1,
            })
        );
        assert_eq!(
            PlaybackSelection::from_endpoints(Some(750), Some(250)),
            Err(PlaybackSelectionError::EmptyRange {
                start_us: 750,
                end_us_exclusive: 250,
            })
        );
        let selection = PlaybackSelection::from_endpoints(Some(250), Some(750))?;
        assert_eq!(
            selection.with_in_point(300)?.committed(),
            Some(SensorTimeRange::new(300, 750)?)
        );
        assert_eq!(
            selection.with_out_point_exclusive(800)?.committed(),
            Some(SensorTimeRange::new(250, 800)?)
        );
        let bounds = SensorTimeBounds::new(100, 1_000)?;
        assert!(selection.validate(bounds).is_ok());
        assert_eq!(
            PlaybackSelection::InPoint { in_point_us: 99 }.validate(bounds),
            Err(PlaybackSelectionError::SelectionOutsideBounds)
        );
        assert_eq!(
            bounds.sensor_time_at_fraction(f32::NAN),
            Err(PlaybackSelectionError::NonFiniteFraction)
        );
        Ok(())
    }

    #[test]
    fn shared_filter_validation_enforces_replay_bounds_identity_and_byte_budget(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let geometry = SensorGeometry::new(1280, 720)?;
        let bounds = SensorTimeRange::new(100, 301)?;
        let temporal = FilterSpec::TemporalRange {
            start_us: 120,
            end_us_exclusive: 300,
        };
        assert!(validate_filter_chain(&[temporal], geometry, Some(bounds)).is_ok());
        assert_eq!(
            validate_filter_chain(
                &[FilterSpec::TemporalRange {
                    start_us: 100,
                    end_us_exclusive: 302,
                }],
                geometry,
                Some(bounds),
            ),
            Err(FilterError::TemporalRangeOutsideReplay)
        );
        assert_eq!(
            validate_filter_chain(
                &[
                    FilterSpec::Polarity {
                        include_on: true,
                        include_off: false,
                    },
                    FilterSpec::Polarity {
                        include_on: false,
                        include_off: true,
                    },
                ],
                geometry,
                None,
            ),
            Err(FilterError::DuplicateFilterKind(
                crate::FilterKind::Polarity
            ))
        );
        let large = SensorGeometry::new(2048, 1024)?;
        assert_eq!(
            validate_filter_chain(
                &[
                    FilterSpec::PerPixelRefractory { refractory_us: 25 },
                    FilterSpec::SpatiotemporalNeighbor {
                        time_window_us: 30,
                        radius_px: 1,
                        min_neighbors: 1,
                    },
                ],
                large,
                None,
            ),
            Err(FilterError::FilterStateByteBudgetExceeded)
        );
        assert_eq!(
            validate_filter_chain(
                &[FilterSpec::PerPixelRefractory { refractory_us: 25 }],
                SensorGeometry::new(2049, 1024)?,
                None,
            ),
            Err(FilterError::SensorStateLimitExceeded)
        );
        assert_eq!(MAX_STATE_SENSOR_PIXELS, 2_097_152);
        assert_eq!(MAX_FILTER_STATE_BYTES, 48 * 1024 * 1024);
        Ok(())
    }
}
