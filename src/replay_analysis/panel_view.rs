use super::clip::{ClipExportMode, ClipExportProgress};
use super::filter::{ReplayFilterChain, ReplayFilterCounts};
use super::model::{PlaybackIntent, ReplayAnalysisSnapshot, ReplayTimelineDescriptor};
use super::panel_state::{Disclosure, FilterDrawerState, ReplayAnalysisPanel};
use super::timeline::{SensorTimeRange, format_bounds, format_duration_us, format_range};
use crate::native_event_job;
use crate::ui_design::{self, CountUnit, DurationInput};
use prophesee_events::importer::{
    MAX_DISPLAYED_EVENTS_PER_POLARITY, MAX_DISPLAYED_TRIGGER_EDGES, OVERVIEW_STRIDE, SpatialRoi,
};
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplaySectionLayout {
    Standalone,
    Preview,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PanelSectionPlan {
    pub(super) standalone: bool,
    pub(super) preview: bool,
    pub(super) compact_workspace: bool,
    pub(super) filter_drawer_visible: bool,
    pub(super) show_filter_toggle: bool,
    pub(super) secondary_tools_visible: bool,
    pub(super) show_compact_actions: bool,
    pub(super) show_rerun_actions: bool,
}

impl PanelSectionPlan {
    pub(super) fn new(
        layout: ReplaySectionLayout,
        viewport_height: f32,
        filter_drawer: FilterDrawerState,
        secondary_tools: Disclosure,
    ) -> Self {
        let standalone = layout == ReplaySectionLayout::Standalone;
        let preview = layout == ReplaySectionLayout::Preview;
        let compact_workspace =
            standalone && viewport_height < ui_design::REPLAY_COMPACT_VIEWPORT_HEIGHT;
        let filter_drawer_open = filter_drawer.is_open();
        Self {
            standalone,
            preview,
            compact_workspace,
            filter_drawer_visible: standalone && filter_drawer_open,
            show_filter_toggle: standalone && !filter_drawer_open && !compact_workspace,
            secondary_tools_visible: !standalone || secondary_tools.is_open(),
            show_compact_actions: compact_workspace,
            show_rerun_actions: !compact_workspace,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct TimelineCursorView {
    pub(super) cursor_us: Option<u64>,
    pub(super) cursor_marker: Option<f32>,
    pub(super) selection_marker: Option<(f32, f32)>,
    pub(super) position_us: Option<u128>,
    pub(super) duration_us: Option<u128>,
}

impl TimelineCursorView {
    pub(super) fn new(
        snapshot: Option<&ReplayAnalysisSnapshot>,
        displayed_cursor_us: Option<u64>,
        range_drag_range: Option<SensorTimeRange>,
        committed_selection: Option<SensorTimeRange>,
    ) -> Self {
        let Some(timeline) = snapshot.map(|snapshot| &snapshot.timeline) else {
            return Self {
                cursor_us: None,
                cursor_marker: None,
                selection_marker: None,
                position_us: None,
                duration_us: None,
            };
        };
        let bounds = timeline.sensor_time_range;
        let cursor_us = displayed_cursor_us.unwrap_or(timeline.cursor_us);
        let cursor_marker = Some(bounds.fraction_at(u128::from(cursor_us)) as f32);
        let selection = range_drag_range.or(committed_selection).map(|range| {
            (
                bounds.fraction_at(u128::from(range.start_us)) as f32,
                bounds.fraction_at(range.end_us_exclusive) as f32,
            )
        });
        let position_us = Some(bounds.elapsed_us(cursor_us));
        let duration_us = Some(bounds.span_us());
        Self {
            cursor_us: Some(cursor_us),
            cursor_marker,
            selection_marker: selection,
            position_us,
            duration_us,
        }
    }
}

pub(super) struct ReplayPanelView<'a> {
    pub(super) panel: &'a ReplayAnalysisPanel,
    pub(super) plan: PanelSectionPlan,
    pub(super) snapshot: Option<&'a ReplayAnalysisSnapshot>,
    pub(super) timeline: Option<&'a ReplayTimelineDescriptor>,
    pub(super) draft_filters: Option<&'a ReplayFilterChain>,
    pub(super) cursor: TimelineCursorView,
    pub(super) rerun_unavailable: Option<String>,
    pub(super) rerun_short_reason: Option<&'static str>,
    pub(super) rerun_hint: Option<String>,
    pub(super) can_request: bool,
    pub(super) filters_dirty: bool,
    pub(super) filter_validation: Option<String>,
    pub(super) filters_can_apply: bool,
    pub(super) filter_count: usize,
    pub(super) selected_filter_index: Option<usize>,
    pub(super) selected_range: Option<SensorTimeRange>,
    pub(super) export_enabled: bool,
    pub(super) export_pending: bool,
    pub(super) export_progress: Option<&'a ClipExportProgress>,
    pub(super) export_cancel_requested: bool,
    pub(super) selected_rate: f64,
    pub(super) status_text: String,
    pub(super) counts_empty: String,
    pub(super) applied_filters_label: String,
    pub(super) draft_label: String,
    pub(super) bypass_label: Option<&'static str>,
    pub(super) apply_reason: String,
    pub(super) export_mode_hint: Option<&'static str>,
    pub(super) filter_drawer_toggle_label: String,
    pub(super) compact_rerun_description: String,
    pub(super) rerun_details: String,
    pub(super) rerun_error: Option<String>,
    pub(super) rerun_coverage: (&'static str, &'static str, String),
    pub(super) native_job_active: bool,
    pub(super) native_job_is_export: bool,
    pub(super) native_job_enabled: bool,
    pub(super) native_job_status: String,
    pub(super) rerun_link_enabled: bool,
    pub(super) rerun_link_reason: Option<&'static str>,
    pub(super) timeline_summary: String,
    pub(super) cursor_summary: String,
    pub(super) applied_cursor_value: String,
    pub(super) range_summary: String,
    pub(super) in_point_summary: String,
    pub(super) out_point_summary: String,
    pub(super) applied_filters_summary: String,
    pub(super) scrub_latency: Option<String>,
    pub(super) clip_selection_value: String,
    pub(super) export_destination: String,
}

impl<'a> ReplayPanelView<'a> {
    pub(super) fn new(
        panel: &'a ReplayAnalysisPanel,
        layout: ReplaySectionLayout,
        viewport_height: f32,
        now: Instant,
    ) -> Self {
        let plan = PanelSectionPlan::new(
            layout,
            viewport_height,
            panel.filter_drawer,
            panel.secondary_tools,
        );
        let snapshot = panel.controller.snapshot();
        let timeline = snapshot.map(|snapshot| &snapshot.timeline);
        let draft_filters = panel.controller.draft_filters();
        let rerun_unavailable = panel.rerun_unavailable_reason();
        let rerun_short_reason = rerun_unavailable.as_deref().map(rerun_short_reason);
        let rerun_hint = panel.rerun_hint_text_for(rerun_unavailable.is_none());
        let can_request =
            panel.controller.can_interact() && panel.controller.pending_request().is_none();
        let filter_validation = draft_filters.and_then(|filters| {
            snapshot.and_then(|snapshot| {
                filters
                    .validate(
                        snapshot.timeline.sensor_time_range.as_exclusive_range(),
                        snapshot.timeline.geometry,
                    )
                    .err()
                    .map(|error| error.to_string())
            })
        });
        let filters_dirty = panel.controller.filters_dirty();
        let filters_can_apply = can_request && filters_dirty && filter_validation.is_none();
        let filter_count = draft_filters.map_or(0, |filters| filters.filters.len());
        let (selected_range, selection_error) =
            match timeline.map(ReplayTimelineDescriptor::selection) {
                Some(Ok(selection)) => (selection, None),
                Some(Err(error)) => (None, Some(error)),
                None => (None, None),
            };
        let derived_export_ready =
            snapshot.is_some_and(|snapshot| !snapshot.filters.filters.is_empty() && !filters_dirty);
        let export_enabled = can_request
            && selected_range.is_some()
            && !panel
                .controller
                .host
                .export_directory
                .as_os_str()
                .is_empty()
            && (panel.export_mode == ClipExportMode::OriginalEvents || derived_export_ready);
        let export_pending = panel.controller.pending_request().is_some_and(|request| {
            matches!(
                &request.operation,
                super::model::ReplayOperation::ExportClip { .. }
            )
        });
        let selected_rate = timeline.map_or(super::model::DEFAULT_PLAYBACK_RATE, |timeline| {
            timeline.rate
        });
        let displayed_cursor_us = panel.controller.displayed_cursor_us_at(now);
        let range_drag_range = panel
            .timeline_bounds()
            .and_then(|bounds| panel.range_drag.and_then(|drag| drag.range(bounds)));
        let cursor = TimelineCursorView::new(
            snapshot,
            displayed_cursor_us,
            range_drag_range,
            selected_range,
        );
        let gate_text = panel.gate_text();
        let status_text = match (&panel.message, selection_error.as_ref()) {
            (Some(message), _) => message.clone(),
            (None, Some(error)) => error.to_string(),
            (None, None) => gate_text.clone(),
        };
        let counts_empty = snapshot.map_or_else(
            || "Counts appear when replay connects.".to_owned(),
            |snapshot| {
                if snapshot.filters.filters.is_empty() {
                    "No filters applied. Counts match the source.".into()
                } else {
                    "Apply the draft to measure per-filter counts.".into()
                }
            },
        );
        let applied_filters_label = snapshot.map_or_else(
            || "Applied · unavailable".to_owned(),
            |snapshot| {
                if snapshot.filters.filters.is_empty() {
                    "Applied · none".into()
                } else {
                    format!(
                        "Applied · {}",
                        snapshot
                            .filters
                            .kind_order()
                            .iter()
                            .map(|kind| kind.label())
                            .collect::<Vec<_>>()
                            .join(" → ")
                    )
                }
            },
        );
        let draft_label = draft_filters.map_or_else(
            || "Draft · unavailable".to_owned(),
            |filters| {
                if filters.filters.is_empty() {
                    "Draft · none".into()
                } else if filters_dirty {
                    format!(
                        "Draft · changed · {}",
                        filters
                            .kind_order()
                            .iter()
                            .map(|kind| kind.label())
                            .collect::<Vec<_>>()
                            .join(" → ")
                    )
                } else {
                    "Draft · matches applied".into()
                }
            },
        );
        let bypass_label = snapshot
            .filter(|snapshot| snapshot.filters_bypassed)
            .map(|_| "Bypassed · original events pass through");
        let apply_reason = if !can_request {
            if panel.controller.pending_request().is_some() {
                "Waiting for the current replay change…".to_owned()
            } else {
                gate_text.clone()
            }
        } else if filter_validation.is_some() {
            "Fix the filter values before applying.".to_owned()
        } else {
            String::new()
        };
        let export_mode_hint = match panel.export_mode {
            ClipExportMode::OriginalEvents => None,
            ClipExportMode::FilteredDerived if filters_dirty => {
                Some("Apply the filter draft first.")
            }
            ClipExportMode::FilteredDerived if !derived_export_ready => {
                Some("Add and apply at least one filter.")
            }
            ClipExportMode::FilteredDerived => None,
        };
        let native_job_active = panel.native_event_job_snapshot.status.is_active();
        let native_job_enabled = rerun_unavailable.is_none();
        let native_job_status = native_job_status(&panel.native_event_job_snapshot.status);
        let native_job_is_export = panel.native_event_job_snapshot.kind
            == Some(native_event_job::NativeEventJobKind::ExportArrays);
        let rerun_error = if native_job_is_export {
            None
        } else if let native_event_job::NativeEventJobStatus::Failed { message } =
            &panel.native_event_job_snapshot.status
        {
            Some(message.clone())
        } else if let crate::rerun_link::LinkStatus::Waiting(message) = panel.rerun_link.status() {
            Some(message)
        } else {
            None
        };
        let rerun_coverage = rerun_coverage(&panel.native_event_job_snapshot.kind);
        let rerun_source = panel.native_source_path.as_ref().map_or_else(
            || "No recording selected".to_owned(),
            |path| path.display().to_string(),
        );
        let rerun_details = rerun_details_text(panel.native_event_job_snapshot.kind, &rerun_source);
        let timeline_summary = timeline.map_or_else(
            || "Sensor-time range unavailable".to_owned(),
            |timeline| format_bounds(timeline.sensor_time_range),
        );
        let cursor_summary = timeline.map_or_else(
            || "Unavailable".to_owned(),
            |timeline| format_duration_us(u128::from(timeline.cursor_us)),
        );
        let applied_cursor_value = timeline.map_or_else(
            || "Unavailable".to_owned(),
            |timeline| {
                panel
                    .time_unit
                    .format(timeline.sensor_time_range.elapsed_us(timeline.cursor_us))
            },
        );
        let range_summary = selected_range.map_or_else(
            || "Not set".to_owned(),
            |range| {
                let start_us = u128::from(range.start_us);
                let end_us = range.end_us_exclusive;
                let bounds = timeline.map(|timeline| timeline.sensor_time_range);
                format!(
                    "{}–{} · length {}",
                    panel.time_unit.format(
                        bounds.map_or(start_us, |bounds| { bounds.elapsed_boundary_us(start_us) })
                    ),
                    panel
                        .time_unit
                        .format(bounds.map_or(end_us, |bounds| bounds.elapsed_boundary_us(end_us))),
                    panel.time_unit.format(end_us.saturating_sub(start_us))
                )
            },
        );
        let in_point = timeline.and_then(ReplayTimelineDescriptor::in_point_us);
        let out_point = timeline.and_then(ReplayTimelineDescriptor::out_point_us_exclusive);
        let in_point_summary = in_point.map_or_else(
            || "Not set".into(),
            |time| {
                let elapsed = timeline.map_or_else(
                    || u128::from(time),
                    |timeline| timeline.sensor_time_range.elapsed_us(time),
                );
                panel.time_unit.format(elapsed)
            },
        );
        let out_point_summary = out_point.map_or_else(
            || "Not set".into(),
            |time| {
                let elapsed = timeline.map_or(time, |timeline| {
                    timeline.sensor_time_range.elapsed_boundary_us(time)
                });
                format!("{} (exclusive)", panel.time_unit.format(elapsed))
            },
        );
        let applied_filters_summary = snapshot.map_or_else(
            || "Unavailable".into(),
            |snapshot| {
                if snapshot.filters.filters.is_empty() {
                    "None".into()
                } else {
                    snapshot
                        .filters
                        .filters
                        .iter()
                        .map(|filter| format!("{} ({})", filter.kind().label(), filter.summary()))
                        .collect::<Vec<_>>()
                        .join(" → ")
                }
            },
        );
        let scrub_latency = panel
            .developer_mode
            .then(|| panel.controller.last_scrub_paint_latency())
            .flatten()
            .map(|latency| ui_design::format_duration(Some(DurationInput::Time(latency))));
        let clip_selection_value =
            selected_range.map_or_else(|| "Not set".to_owned(), format_range);
        let export_destination = panel
            .controller
            .export_destination(panel.export_mode)
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "Set an in and out point".into());
        let rerun_link_reason = panel.rerun_link_unavailable_reason();
        let rerun_link_enabled =
            panel.native_event_job_snapshot.viewer_endpoint.is_some() && timeline.is_some();
        let filter_rail_label = {
            let mut label = if filter_count == 0 {
                "Filters · 0".to_owned()
            } else if filters_dirty {
                format!("Filters · {filter_count} draft")
            } else {
                format!("Filters · {filter_count} applied")
            };
            if !panel.disabled_filters.is_empty() {
                label.push_str(&format!(" · {} off", panel.disabled_filters.len()));
            }
            label
        };
        let filter_drawer_toggle_label = if plan.filter_drawer_visible {
            "Hide Filters".to_owned()
        } else {
            filter_rail_label.clone()
        };
        let compact_rerun_description = rerun_unavailable
            .clone()
            .unwrap_or_else(|| "Opens the selected MCAP in the packaged Rerun viewer.".into());
        let selected_filter_index = panel.selected_filter_index();
        Self {
            panel,
            plan,
            snapshot,
            timeline,
            draft_filters,
            cursor,
            rerun_unavailable,
            rerun_short_reason,
            rerun_hint,
            can_request,
            filters_dirty,
            filter_validation,
            filters_can_apply,
            filter_count,
            selected_filter_index,
            selected_range,
            export_enabled,
            export_pending,
            export_progress: panel.controller.export_progress(),
            export_cancel_requested: panel.controller.export_cancel_requested(),
            selected_rate,
            status_text,
            counts_empty,
            applied_filters_label,
            draft_label,
            bypass_label,
            apply_reason,
            export_mode_hint,
            filter_drawer_toggle_label,
            compact_rerun_description,
            rerun_details,
            rerun_error,
            rerun_coverage,
            native_job_active,
            native_job_is_export,
            native_job_enabled,
            native_job_status,
            rerun_link_enabled,
            rerun_link_reason,
            timeline_summary,
            cursor_summary,
            applied_cursor_value,
            range_summary,
            in_point_summary,
            out_point_summary,
            applied_filters_summary,
            scrub_latency,
            clip_selection_value,
            export_destination,
        }
    }

    pub(super) fn current_time_label(&self) -> String {
        self.cursor.position_us.map_or_else(
            || "Unavailable".to_owned(),
            |position| self.panel.time_unit.format(position),
        )
    }

    pub(super) fn duration_label(&self) -> String {
        self.cursor.duration_us.map_or_else(
            || "Unavailable".to_owned(),
            |duration| self.panel.time_unit.format(duration),
        )
    }

    pub(super) fn cursor_label(&self) -> String {
        self.timeline.map_or_else(
            || "No replay position".to_owned(),
            |timeline| {
                let bounds = timeline.sensor_time_range;
                let position_us = bounds.elapsed_us(timeline.cursor_us);
                format!(
                    "{} of {}",
                    self.panel.time_unit.format(position_us),
                    self.panel.time_unit.format(bounds.span_us())
                )
            },
        )
    }

    pub(super) fn playback_intent(&self) -> Option<PlaybackIntent> {
        self.timeline.map(|timeline| {
            PlaybackIntent::for_playback(
                timeline.playing,
                timeline.playback_loop,
                self.cursor.cursor_us.unwrap_or(timeline.cursor_us),
                timeline.sensor_time_range.end_us_inclusive,
            )
        })
    }
}

fn native_job_status(status: &native_event_job::NativeEventJobStatus) -> String {
    match status {
        native_event_job::NativeEventJobStatus::Idle => String::new(),
        native_event_job::NativeEventJobStatus::Starting => "Starting event processing…".into(),
        native_event_job::NativeEventJobStatus::Running {
            stage,
            percent,
            completed_bytes,
            total_bytes,
        } => {
            let label = match stage.as_str() {
                "validate" => "Validating MCAP and source identity",
                "export" => "Writing event and trigger arrays",
                "analyze" => "Building Rerun event views",
                "finalize" => "Finalizing and syncing output",
                _ => stage,
            };
            let progress_bytes = format!(
                "{} / {}",
                ui_design::format_binary_bytes(Some(*completed_bytes)),
                ui_design::format_binary_bytes(Some(*total_bytes))
            );
            let progress = percent.map_or_else(
                || progress_bytes.clone(),
                |percent| format!("{percent}% · {progress_bytes}"),
            );
            format!("{label} · {progress}")
        }
        native_event_job::NativeEventJobStatus::CancelRequested => {
            "Cancelling; waiting for cleanup.".into()
        }
        native_event_job::NativeEventJobStatus::Completed { summary } => {
            format!("Completed · {summary}")
        }
        native_event_job::NativeEventJobStatus::Cancelled { message } => {
            format!("Cancelled · {message}")
        }
        native_event_job::NativeEventJobStatus::Failed { message } => {
            format!("Failed · {message}")
        }
    }
}

fn rerun_coverage(
    kind: &Option<native_event_job::NativeEventJobKind>,
) -> (&'static str, &'static str, String) {
    match kind {
        Some(native_event_job::NativeEventJobKind::InspectInterval { .. }) => (
            "Selected interval",
            "Exact event rows",
            format!(
                "{} per polarity",
                ui_design::format_count(Some(MAX_DISPLAYED_EVENTS_PER_POLARITY), CountUnit::None)
            ),
        ),
        Some(native_event_job::NativeEventJobKind::AnalyzeRerun { start_us, .. })
            if *start_us > 0 =>
        {
            (
                "Current position onward",
                "Sampled per polarity",
                "Not downsampled".into(),
            )
        }
        _ => (
            "Whole recording",
            "Sampled per polarity",
            "Not downsampled".into(),
        ),
    }
}

pub(super) fn filter_count_lines(counts: &ReplayFilterCounts) -> (String, Vec<String>) {
    let total = format!(
        "Applied counts · input {} · retained {} · rejected {}",
        ui_design::format_count(Some(counts.input_count), CountUnit::None),
        ui_design::format_count(Some(counts.retained_count), CountUnit::None),
        ui_design::format_count(Some(counts.rejected_count), CountUnit::None)
    );
    let stages = counts
        .stages
        .iter()
        .map(|stage| {
            format!(
                "{} · {} kept · {} rejected",
                stage.filter.label(),
                ui_design::format_count(Some(stage.retained_count), CountUnit::None),
                ui_design::format_count(Some(stage.rejected_count), CountUnit::None)
            )
        })
        .collect();
    (total, stages)
}

pub(super) fn rerun_short_reason(reason: &str) -> &'static str {
    let lower = reason.to_lowercase();
    if lower.contains("stop recording") {
        "stop recording"
    } else if lower.contains("validated replay recording") {
        "no recording"
    } else if lower.contains("switch to replay") {
        "replay only"
    } else if lower.contains("viewer") {
        "check Rerun app"
    } else if lower.contains("source") || lower.contains("mcap") {
        "check source"
    } else if lower.contains("job") {
        "job running"
    } else {
        "unavailable"
    }
}

pub(super) fn format_roi_detail_line(roi: Option<SpatialRoi>) -> String {
    match roi {
        Some(roi) => format!(
            "\nSpatial ROI · X [{}, {}) · Y [{}, {}) px ({}×{} px, lossless stride 1 single-impulse view)",
            roi.x_min,
            roi.x_max_exclusive,
            roi.y_min,
            roi.y_max_exclusive,
            roi.width_px(),
            roi.height_px()
        ),
        None => "\nSpatial ROI · Automatic centered 32×32 px single-impulse ROI (or Shift-drag on preview to pick a custom patch)".into(),
    }
}

pub(super) fn rerun_details_text(
    kind: Option<native_event_job::NativeEventJobKind>,
    source: &str,
) -> String {
    match kind {
        Some(native_event_job::NativeEventJobKind::AnalyzeRerun { start_us: 0, roi }) => format!(
            "Source · {source}\nStart · beginning of the recording{}\nRaw rows · Bounded overview sample per polarity across the whole recording; stride increases above {OVERVIEW_STRIDE} when validated event totals would exceed the display capacity\nCounts and rates · All decoded events in each 50 ms window\nTemporal selection · 50 ms cursor-relative window on sensor_time selecting logged event rows, not summed snapshots\nRerun reads the original file. Display transformations are not physical measurements.",
            format_roi_detail_line(roi)
        ),
        Some(native_event_job::NativeEventJobKind::AnalyzeRerun { start_us, roi }) => format!(
            "Source · {source}\nStart · {} sensor time{}\nRaw rows · Bounded overview sample per polarity from the current position; stride increases above {OVERVIEW_STRIDE} when validated event totals would exceed the display capacity\nCounts and rates · All decoded events in each 50 ms window\nTemporal selection · 50 ms cursor-relative window on sensor_time selecting logged event rows, not summed snapshots\nRerun reads the original file. Display transformations are not physical measurements.",
            format_duration_us(u128::from(start_us)),
            format_roi_detail_line(roi)
        ),
        Some(native_event_job::NativeEventJobKind::InspectInterval {
            start_us,
            end_us_exclusive,
            roi,
        }) => format!(
            "Source · {source}\nSensor interval · [{}, {}) · span {}{}\nRaw rows · Exact events, stride 1, capacity {MAX_DISPLAYED_EVENTS_PER_POLARITY} per polarity and {MAX_DISPLAYED_TRIGGER_EDGES} trigger edges; exceeding capacity fails visibly\nTemporal selection · 50 ms cursor-relative window on sensor_time selecting logged event rows, not summed snapshots\nAxes · x/y sensor pixels, z relative milliseconds\nRerun reads the original file. Display transformations are not physical measurements.",
            format_duration_us(u128::from(start_us)),
            format_duration_us(end_us_exclusive),
            format_duration_us(end_us_exclusive.saturating_sub(u128::from(start_us))),
            format_roi_detail_line(roi)
        ),
        _ => format!(
            "Source · {source}\nRaw rows · Bounded overview sample per polarity across the whole recording; stride increases above {OVERVIEW_STRIDE} when validated event totals would exceed the display capacity\nCounts and rates · All decoded events in each 50 ms window\nTemporal selection · 50 ms cursor-relative window on sensor_time selecting logged event rows, not summed snapshots\nRerun reads the original file. Display transformations are not physical measurements."
        ),
    }
}
