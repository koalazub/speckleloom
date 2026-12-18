mod model;
mod signal;
mod viewport;

#[allow(unused_imports)]
pub use model::{
    ADC_RAW_MAX, ADC_REFERENCE_MV, BUCKET_COUNT, BUCKET_US, GRAPH_WINDOW_US, MAX_BUCKET_SAMPLES,
    ONSET_CONFIRM_BUCKETS, ONSET_REARM_SIGMA_MULTIPLE, ONSET_SETTLE_US, ONSET_SIGMA_MULTIPLE,
    PiezoBucket, PiezoSignalFrame, PiezoSignalStats, pin_mv,
};
pub use signal::PiezoSignalBuilder;
pub use viewport::PiezoViewport;

#[cfg(test)]
mod tests {
    use super::*;
    use native_stream_types::PiezoSample;

    fn sample(device_us: u64, mv: f32) -> PiezoSample {
        PiezoSample {
            device_us,
            raw: (mv / ADC_REFERENCE_MV * ADC_RAW_MAX).round() as u16,
            host_mono_ns: device_us * 1_000,
        }
    }

    fn push_ms(builder: &mut PiezoSignalBuilder, start_ms: u64, count: u64, mv: f32) {
        for offset in 0..count {
            builder.push(&sample((start_ms + offset) * 1_000, mv));
        }
    }

    #[test]
    fn buckets_report_exact_quantiles_and_window_stats() {
        let mut builder = PiezoSignalBuilder::default();
        for (index, mv) in [10.0, 20.0, 30.0, 40.0].into_iter().enumerate() {
            builder.push(&sample(index as u64 * 1_000, mv));
        }
        builder.push(&sample(BUCKET_US, 100.0));
        let frame = builder.publish().expect("first publish");
        assert_eq!(frame.buckets.len(), 1);
        let first = *frame.buckets.first().expect("first published bucket");
        assert!((first.min_mv - 10.0).abs() < 1.0);
        assert!((first.q1_mv - 20.0).abs() < 1.0);
        assert!((first.median_mv - 25.0).abs() < 1.0);
        assert!((first.q3_mv - 30.0).abs() < 1.0);
        assert!((first.max_mv - 40.0).abs() < 1.0);
        assert_eq!(first.samples, 4);
        assert_eq!(frame.stats.samples, 4);
        assert!((frame.stats.max_mv - 40.0).abs() < 1.0);
        assert!((frame.stats.duration_s - 0.01).abs() < 1e-9);
        assert_eq!(frame.window_end_us, BUCKET_US);
    }

    #[test]
    fn publish_repeats_only_when_the_latest_bucket_advances() {
        let mut builder = PiezoSignalBuilder::default();
        builder.push(&sample(0, 20.0));
        assert!(builder.publish().is_none());
        builder.push(&sample(BUCKET_US, 22.0));
        let first = builder.publish().expect("first publish");
        assert_eq!(first.sequence, 1);
        assert_eq!(first.buckets.len(), 1);
        assert!(builder.publish().is_none());
        builder.push(&sample(2 * BUCKET_US, 23.0));
        let second = builder.publish().expect("publish after rollover");
        assert_eq!(second.sequence, 2);
        assert_eq!(second.buckets.len(), 2);
    }

    #[test]
    fn old_buckets_leave_the_ten_second_window() {
        let mut builder = PiezoSignalBuilder::default();
        builder.push(&sample(0, 10.0));
        builder.push(&sample(GRAPH_WINDOW_US + BUCKET_US, 30.0));
        builder.push(&sample(GRAPH_WINDOW_US + 2 * BUCKET_US, 30.0));
        let frame = builder.publish().expect("publish after gap");
        assert_eq!(frame.buckets.len(), 1);
        assert_eq!(
            frame
                .buckets
                .first()
                .expect("retained bucket")
                .start_us,
            GRAPH_WINDOW_US + BUCKET_US
        );
        assert_eq!(frame.stats.samples, 1);
    }

    #[test]
    fn onset_requires_three_consecutive_excursions_after_settling() {
        let mut builder = PiezoSignalBuilder::default();
        for bucket in 0..50u64 {
            let mv = if bucket % 2 == 0 { 19.0 } else { 21.0 };
            push_ms(&mut builder, bucket * 10, 10, mv);
        }
        for bucket in 50..53u64 {
            push_ms(&mut builder, bucket * 10, 10, 300.0);
        }
        push_ms(&mut builder, 530, 10, 20.0);
        let frame = builder.publish().expect("publish with onset");
        assert_eq!(frame.onsets, vec![50]);
    }

    #[test]
    fn viewport_zoom_anchors_the_focused_fraction() {
        let mut viewport = PiezoViewport::default();
        viewport.zoom_at(0, GRAPH_WINDOW_US, 0.5, 2.0);
        assert_eq!(
            viewport.visible_window(0, GRAPH_WINDOW_US),
            (2_500_000, 7_500_000)
        );
        let mut edge = PiezoViewport::default();
        edge.zoom_at(0, GRAPH_WINDOW_US, 0.0, 2.0);
        assert_eq!(edge.visible_window(0, GRAPH_WINDOW_US), (0, 5_000_000));
    }

    #[test]
    fn viewport_pan_clamps_to_the_frame() {
        let mut viewport = PiezoViewport::default();
        viewport.zoom_at(0, GRAPH_WINDOW_US, 0.5, 2.0);
        viewport.pan_by(0, GRAPH_WINDOW_US, -10_000_000);
        assert_eq!(viewport.visible_window(0, GRAPH_WINDOW_US), (0, 5_000_000));
        viewport.pan_by(0, GRAPH_WINDOW_US, 10_000_000);
        assert_eq!(
            viewport.visible_window(0, GRAPH_WINDOW_US),
            (5_000_000, GRAPH_WINDOW_US)
        );
    }

    #[test]
    fn viewport_show_range_zooms_exactly_to_the_range() {
        let mut viewport = PiezoViewport::default();
        viewport.show_range(2_000_000, 4_000_000);
        assert_eq!(
            viewport.visible_window(0, GRAPH_WINDOW_US),
            (2_000_000, 4_000_000)
        );
        viewport.show_range(9_900_000, GRAPH_WINDOW_US);
        assert_eq!(viewport.zoom(), PiezoViewport::MAX_ZOOM);
        assert_eq!(
            viewport.visible_window(0, GRAPH_WINDOW_US).1,
            GRAPH_WINDOW_US
        );
    }

    #[test]
    fn viewport_pan_is_safe_on_a_partial_frame() {
        let mut viewport = PiezoViewport::default();
        viewport.zoom_at(0, 3_000_000, 0.5, 2.0);
        viewport.pan_by(0, 3_000_000, -1_000_000);
        assert_eq!(viewport.visible_window(0, 3_000_000), (0, 3_000_000));
    }

    #[test]
    fn bucket_samples_are_capped() {
        let mut builder = PiezoSignalBuilder::default();
        for index in 0..(MAX_BUCKET_SAMPLES as u64 + 100) {
            builder.push(&sample(index, 20.0));
        }
        builder.push(&sample(BUCKET_US, 20.0));
        let frame = builder.publish().expect("publish capped bucket");
        assert_eq!(
            frame
                .buckets
                .first()
                .expect("capped bucket")
                .samples,
            MAX_BUCKET_SAMPLES
        );
        assert_eq!(frame.stats.samples, MAX_BUCKET_SAMPLES);
    }

    #[test]
    fn onset_detects_a_spike_from_a_flat_baseline() {
        let mut builder = PiezoSignalBuilder::default();
        for bucket in 0..50u64 {
            push_ms(&mut builder, bucket * 10, 10, 20.0);
        }
        for bucket in 50..53u64 {
            push_ms(&mut builder, bucket * 10, 10, 300.0);
        }
        push_ms(&mut builder, 530, 10, 20.0);
        let frame = builder.publish().expect("publish flat-baseline spike");
        assert_eq!(frame.onsets, vec![50]);
    }
}
