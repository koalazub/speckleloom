use thiserror::Error;

#[derive(Debug, Error)]
pub enum PlotError {
    #[error("{field} must be a finite number")]
    NonFiniteField { field: &'static str },
    #[error("numeric input could not be parsed")]
    ParseNumber {
        #[source]
        source: std::num::ParseFloatError,
    },
    #[error("calibration points must have distinct positions")]
    CalibrationPointsOverlap,
    #[error("calibration slope must be finite and nonzero")]
    CalibrationSlopeInvalid,
    #[error("calibration separation must be finite and greater than zero")]
    InvalidSeparation,
    #[error("soft limits must be finite and bracket zero")]
    InvalidSoftLimits,
    #[error("calibration point A is not set")]
    MissingPointA,
    #[error("calibration point B is not set")]
    MissingPointB,
    #[error("timecode is empty")]
    EmptyTimecode,
    #[error("timecode is outside the timeline bounds")]
    TimecodeOutOfBounds,
    #[error("time range is empty")]
    EmptyRange,
}

pub fn validate_separation_mm(value: f64) -> Result<(), PlotError> {
    if value.is_finite() && value > 0.0 {
        Ok(())
    } else {
        Err(PlotError::InvalidSeparation)
    }
}

pub fn parse_separation_mm(text: &str) -> Result<f64, PlotError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(PlotError::InvalidSeparation);
    }
    let value = trimmed
        .parse::<f64>()
        .map_err(|source| PlotError::ParseNumber { source })?;
    validate_separation_mm(value)?;
    Ok(value)
}

pub fn parse_seconds_us(text: &str, max_us: u64) -> Result<u64, PlotError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(PlotError::EmptyTimecode);
    }
    let seconds = trimmed
        .parse::<f64>()
        .map_err(|source| PlotError::ParseNumber { source })?;
    if !seconds.is_finite() || seconds < 0.0 {
        return Err(PlotError::TimecodeOutOfBounds);
    }
    let micros = (seconds * 1_000_000.0).round();
    if !micros.is_finite() || micros > max_us as f64 {
        return Err(PlotError::TimecodeOutOfBounds);
    }
    Ok(micros as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error as _;

    #[test]
    fn separation_parsing_preserves_parse_source_and_rejects_non_positive_values() {
        assert_eq!(parse_separation_mm(" 1.5 ").expect("valid separation"), 1.5);
        let error = parse_separation_mm("not-a-number").expect_err("invalid parse");
        assert!(matches!(error, PlotError::ParseNumber { .. }));
        assert!(error.source().is_some());
        assert!(matches!(
            parse_separation_mm("0").expect_err("zero separation"),
            PlotError::InvalidSeparation
        ));
        assert!(matches!(
            parse_separation_mm("-2").expect_err("negative separation"),
            PlotError::InvalidSeparation
        ));
        assert!(matches!(
            parse_separation_mm("").expect_err("empty separation"),
            PlotError::InvalidSeparation
        ));
    }

    #[test]
    fn seconds_parsing_clamps_bounds_and_preserves_parse_source() {
        assert_eq!(
            parse_seconds_us("1.5", 2_000_000).expect("seconds"),
            1_500_000
        );
        assert_eq!(
            parse_seconds_us("2", 2_000_000).expect("max bounds"),
            2_000_000
        );
        assert!(matches!(
            parse_seconds_us("", 100).expect_err("empty"),
            PlotError::EmptyTimecode
        ));
        assert!(matches!(
            parse_seconds_us("2.5", 2_000_000).expect_err("out of bounds"),
            PlotError::TimecodeOutOfBounds
        ));
        assert!(matches!(
            parse_seconds_us("-1", 2_000_000).expect_err("negative"),
            PlotError::TimecodeOutOfBounds
        ));
        let error = parse_seconds_us("oops", 2_000_000).expect_err("parse error");
        assert!(matches!(error, PlotError::ParseNumber { .. }));
        assert!(error.source().is_some());
    }
}
