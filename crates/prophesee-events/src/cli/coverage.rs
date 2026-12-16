use std::{ffi::OsStr, path::Path};

use crate::importer::{
    DisplayCoverage, OVERVIEW_STRIDE, SpatialRoi, TriggerEdgeFilter, TriggerWindowSpec,
    resolve_trigger_window,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CoverageOption {
    StartUs(u64),
    EndUs(u128),
    Stride(u64),
    Roi(SpatialRoi),
    CompareRoi(SpatialRoi),
    TriggerIndex(usize),
    TriggerEdge(TriggerEdgeFilter),
    PreMs(u64),
    PostMs(u64),
}

enum CoverageCriteria {
    Interval {
        start_us: Option<u64>,
        end_us_exclusive: Option<u128>,
        stride: Option<u64>,
        roi: Option<SpatialRoi>,
        compare_roi: Option<SpatialRoi>,
    },
    Trigger {
        index: usize,
        edge: TriggerEdgeFilter,
        pre_ms: Option<u64>,
        post_ms: Option<u64>,
        stride: Option<u64>,
        roi: Option<SpatialRoi>,
        compare_roi: Option<SpatialRoi>,
    },
}

pub(super) fn is_coverage_option(flag: &str) -> bool {
    matches!(
        flag,
        "--start-us"
            | "--end-us"
            | "--stride"
            | "--roi"
            | "--compare-roi"
            | "--trigger-index"
            | "--trigger-edge"
            | "--pre-ms"
            | "--post-ms"
    )
}

pub(super) fn parse_coverage_option(
    flag: &str,
    value: &OsStr,
) -> Result<Option<CoverageOption>, String> {
    let text = value
        .to_str()
        .ok_or_else(|| format!("{flag} requires valid UTF-8"))?;
    let option = match flag {
        "--start-us" => CoverageOption::StartUs(
            text.parse()
                .map_err(|error| format!("Invalid display start: {error}"))?,
        ),
        "--end-us" => CoverageOption::EndUs(
            text.parse()
                .map_err(|error| format!("Invalid display end: {error}"))?,
        ),
        "--stride" => CoverageOption::Stride(
            text.parse()
                .map_err(|error| format!("Invalid display stride: {error}"))?,
        ),
        "--roi" => CoverageOption::Roi(SpatialRoi::parse(text)?),
        "--compare-roi" => CoverageOption::CompareRoi(SpatialRoi::parse(text)?),
        "--trigger-index" => CoverageOption::TriggerIndex(
            text.parse()
                .map_err(|error| format!("Invalid --trigger-index value {text:?}: {error}"))?,
        ),
        "--trigger-edge" => CoverageOption::TriggerEdge(TriggerEdgeFilter::parse(text)?),
        "--pre-ms" => CoverageOption::PreMs(
            text.parse()
                .map_err(|error| format!("Invalid --pre-ms value {text:?}: {error}"))?,
        ),
        "--post-ms" => CoverageOption::PostMs(
            text.parse()
                .map_err(|error| format!("Invalid --post-ms value {text:?}: {error}"))?,
        ),
        _ => return Ok(None),
    };
    Ok(Some(option))
}

impl CoverageCriteria {
    fn from_options(options: &[CoverageOption]) -> Result<Self, String> {
        let mut start_us = None;
        let mut end_us_exclusive = None;
        let mut trigger_index = None;
        let mut stride = None;
        let mut roi = None;
        let mut compare_roi = None;
        let mut trigger_edge = None;
        let mut pre_ms = None;
        let mut post_ms = None;
        for option in options.iter().copied() {
            match option {
                CoverageOption::StartUs(value) => start_us = Some(value),
                CoverageOption::EndUs(value) => end_us_exclusive = Some(value),
                CoverageOption::Stride(value) => stride = Some(value),
                CoverageOption::Roi(value) => roi = Some(value),
                CoverageOption::CompareRoi(value) => compare_roi = Some(value),
                CoverageOption::TriggerIndex(value) => trigger_index = Some(value),
                CoverageOption::TriggerEdge(value) => trigger_edge = Some(value),
                CoverageOption::PreMs(value) => pre_ms = Some(value),
                CoverageOption::PostMs(value) => post_ms = Some(value),
            }
        }
        match trigger_index {
            Some(index) => {
                if start_us.is_some() || end_us_exclusive.is_some() {
                    return Err(
                        "--trigger-index cannot be combined with explicit --start-us or --end-us."
                            .into(),
                    );
                }
                Ok(Self::Trigger {
                    index,
                    edge: trigger_edge.unwrap_or_default(),
                    pre_ms,
                    post_ms,
                    stride,
                    roi,
                    compare_roi,
                })
            }
            None if trigger_edge.is_some() || pre_ms.is_some() || post_ms.is_some() => {
                Err("--trigger-edge, --pre-ms and --post-ms require --trigger-index N.".into())
            }
            None => Ok(Self::Interval {
                start_us,
                end_us_exclusive,
                stride,
                roi,
                compare_roi,
            }),
        }
    }

    fn resolve(self, input: &Path) -> Result<DisplayCoverage, String> {
        let (mut coverage, explicit_stride) = match self {
            Self::Interval {
                start_us,
                end_us_exclusive,
                stride,
                roi,
                compare_roi,
            } => (
                DisplayCoverage {
                    start_us: start_us.unwrap_or(0),
                    end_us_exclusive: end_us_exclusive.unwrap_or(u128::from(u64::MAX) + 1),
                    stride: stride.unwrap_or(OVERVIEW_STRIDE),
                    roi,
                    compare_roi,
                    anchor_us: None,
                },
                stride.is_some(),
            ),
            Self::Trigger {
                index,
                edge,
                pre_ms,
                post_ms,
                stride,
                roi,
                compare_roi,
            } => {
                let pre_us = pre_ms
                    .unwrap_or(50)
                    .checked_mul(1_000)
                    .ok_or_else(|| "--pre-ms exceeds sensor-time microseconds.".to_owned())?;
                let post_us = post_ms
                    .unwrap_or(450)
                    .checked_mul(1_000)
                    .ok_or_else(|| "--post-ms exceeds sensor-time microseconds.".to_owned())?;
                let resolved = resolve_trigger_window(
                    input,
                    TriggerWindowSpec {
                        index,
                        edge,
                        pre_us,
                        post_us,
                    },
                )?;
                (
                    DisplayCoverage {
                        start_us: resolved.start_us,
                        end_us_exclusive: resolved.end_us_exclusive,
                        stride: stride.unwrap_or(OVERVIEW_STRIDE),
                        roi,
                        compare_roi,
                        anchor_us: Some(resolved.anchor_us),
                    },
                    stride.is_some(),
                )
            }
        };
        if !explicit_stride && coverage.roi.is_some() && coverage.is_bounded() {
            coverage.stride = 1;
        }
        coverage.validate()
    }
}

pub(super) fn resolve_coverage_cli(
    input: &Path,
    options: &[CoverageOption],
) -> Result<DisplayCoverage, String> {
    CoverageCriteria::from_options(options)?.resolve(input)
}

pub(super) fn format_coverage_roi_note(coverage: DisplayCoverage) -> String {
    match (coverage.roi, coverage.compare_roi) {
        (Some(roi), Some(compare)) => format!(
            ", ROI {}, compare ROI {}",
            roi.format_compact(),
            compare.format_compact()
        ),
        (Some(roi), None) => format!(", ROI {}", roi.format_compact()),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coverage_cli_defaults_bounded_roi_to_stride_1_and_rejects_conflicting_trigger_flags() {
        let start = parse_coverage_option("--start-us", OsStr::new("1000"))
            .unwrap()
            .unwrap();
        let end = parse_coverage_option("--end-us", OsStr::new("2000"))
            .unwrap()
            .unwrap();
        let roi = parse_coverage_option("--roi", OsStr::new("10,20,42,52"))
            .unwrap()
            .unwrap();
        let resolved =
            resolve_coverage_cli(Path::new("/nonexistent.mcap"), &[start, end, roi]).unwrap();
        assert_eq!(resolved.stride, 1);
        assert_eq!(resolved.roi, Some(SpatialRoi::new(10, 20, 42, 52).unwrap()));

        let start = parse_coverage_option("--start-us", OsStr::new("1000"))
            .unwrap()
            .unwrap();
        let index = parse_coverage_option("--trigger-index", OsStr::new("0"))
            .unwrap()
            .unwrap();
        assert!(
            resolve_coverage_cli(Path::new("/nonexistent.mcap"), &[start, index])
                .unwrap_err()
                .contains("cannot be combined")
        );

        let pre = parse_coverage_option("--pre-ms", OsStr::new("25"))
            .unwrap()
            .unwrap();
        assert!(
            resolve_coverage_cli(Path::new("/nonexistent.mcap"), &[pre])
                .unwrap_err()
                .contains("require --trigger-index")
        );
    }
}
