pub(super) const EVENT_RATE_BUCKET_US: u64 = 200_000;
pub(super) const EVENT_RATE_BUCKET_COUNT: usize = 50;
pub(super) const EVENT_RATE_WINDOW_US: u64 = EVENT_RATE_BUCKET_US * EVENT_RATE_BUCKET_COUNT as u64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct EventRateBucket {
    events: u64,
    positive: u64,
    negative: u64,
    first_us: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct EventRates {
    pub(super) total_hz: f64,
    pub(super) positive_hz: f64,
    pub(super) negative_hz: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct EventWindowBucket {
    pub(super) start_us: u64,
    pub(super) events: u64,
    pub(super) positive: u64,
    pub(super) negative: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct EventWindowSnapshot {
    pub(super) bucket_duration_us: u64,
    pub(super) window_duration_us: u64,
    pub(super) total_events: u64,
    pub(super) positive_events: u64,
    pub(super) negative_events: u64,
    pub(super) total_rate_hz: f64,
    pub(super) positive_rate_hz: f64,
    pub(super) negative_rate_hz: f64,
    pub(super) buckets: Vec<EventWindowBucket>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct EventRateWindow {
    latest_bucket: Option<u64>,
    latest_us: u64,
    buckets: [EventRateBucket; EVENT_RATE_BUCKET_COUNT],
}

impl Default for EventRateWindow {
    fn default() -> Self {
        Self {
            latest_bucket: None,
            latest_us: 0,
            buckets: [EventRateBucket::default(); EVENT_RATE_BUCKET_COUNT],
        }
    }
}

impl EventRateWindow {
    #[allow(dead_code)]
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    fn clear_buckets(&mut self, latest_bucket: u64) {
        self.buckets = [EventRateBucket::default(); EVENT_RATE_BUCKET_COUNT];
        self.latest_bucket = Some(latest_bucket);
    }

    fn advance_to_bucket(&mut self, bucket: u64) {
        let Some(previous) = self.latest_bucket else {
            self.clear_buckets(bucket);
            return;
        };
        if bucket <= previous {
            return;
        }
        let distance = bucket - previous;
        if distance >= EVENT_RATE_BUCKET_COUNT as u64 {
            self.clear_buckets(bucket);
            return;
        }
        for next in (previous + 1)..=bucket {
            let slot = (next % EVENT_RATE_BUCKET_COUNT as u64) as usize;
            if let Some(bucket) = self.buckets.get_mut(slot) {
                *bucket = EventRateBucket::default();
            }
        }
        self.latest_bucket = Some(bucket);
    }

    pub(super) fn advance_to(&mut self, latest_us: u64) {
        if self.latest_bucket.is_some() {
            if latest_us.saturating_sub(self.latest_us) > EVENT_RATE_WINDOW_US {
                self.clear_buckets(latest_us / EVENT_RATE_BUCKET_US);
                self.latest_us = latest_us;
                return;
            }
            if latest_us < self.latest_us {
                return;
            }
        }
        self.latest_us = latest_us;
        self.advance_to_bucket(latest_us / EVENT_RATE_BUCKET_US);
    }

    pub(super) fn observe_event(&mut self, t_us: u64, on: bool) {
        let bucket = t_us / EVENT_RATE_BUCKET_US;
        self.advance_to_bucket(bucket);
        let Some(latest) = self.latest_bucket else {
            return;
        };
        if bucket > latest {
            return;
        }
        let oldest = latest.saturating_sub(EVENT_RATE_BUCKET_COUNT as u64 - 1);
        if bucket < oldest {
            return;
        }
        self.latest_us = self.latest_us.max(t_us);
        let slot_index = (bucket % EVENT_RATE_BUCKET_COUNT as u64) as usize;
        let Some(slot) = self.buckets.get_mut(slot_index) else {
            return;
        };
        slot.events = slot.events.saturating_add(1);
        slot.first_us = Some(slot.first_us.map_or(t_us, |first| first.min(t_us)));
        if on {
            slot.positive = slot.positive.saturating_add(1);
        } else {
            slot.negative = slot.negative.saturating_add(1);
        }
    }

    fn totals_and_span(&self) -> Option<(u64, u64, u64, u64)> {
        let latest = self.latest_bucket?;
        let oldest = latest.saturating_sub(EVENT_RATE_BUCKET_COUNT as u64 - 1);
        let mut total_events = 0u64;
        let mut positive_events = 0u64;
        let mut negative_events = 0u64;
        let mut oldest_event_us: Option<u64> = None;
        for bucket in oldest..=latest {
            let slot_index = (bucket % EVENT_RATE_BUCKET_COUNT as u64) as usize;
            let Some(counts) = self.buckets.get(slot_index).copied() else {
                continue;
            };
            if counts.events == 0 {
                continue;
            }
            let first_event_us = match counts.first_us {
                Some(first) => first,
                None => bucket.saturating_mul(EVENT_RATE_BUCKET_US),
            };
            oldest_event_us =
                Some(oldest_event_us.map_or(first_event_us, |first| first.min(first_event_us)));
            total_events = total_events.saturating_add(counts.events);
            positive_events = positive_events.saturating_add(counts.positive);
            negative_events = negative_events.saturating_add(counts.negative);
        }
        let oldest_event_us = oldest_event_us?;
        let span_us = self.latest_us.saturating_sub(oldest_event_us);
        Some((total_events, positive_events, negative_events, span_us))
    }

    pub(super) fn rates(&self) -> EventRates {
        let Some((total_events, positive_events, negative_events, span_us)) =
            self.totals_and_span()
        else {
            return EventRates::default();
        };
        if span_us == 0 {
            return EventRates::default();
        }
        let scale = 1_000_000.0 / span_us as f64;
        EventRates {
            total_hz: total_events as f64 * scale,
            positive_hz: positive_events as f64 * scale,
            negative_hz: negative_events as f64 * scale,
        }
    }

    pub(super) fn snapshot(&self) -> Option<EventWindowSnapshot> {
        let latest = self.latest_bucket?;
        let oldest = latest.saturating_sub(EVENT_RATE_BUCKET_COUNT as u64 - 1);
        let (total_events, positive_events, negative_events, span_us) =
            match self.totals_and_span() {
                Some(totals) => totals,
                None => (0, 0, 0, 0),
            };
        let rates = self.rates();
        let buckets = (oldest..=latest)
            .map(|bucket| {
                let slot_index = (bucket % EVENT_RATE_BUCKET_COUNT as u64) as usize;
                let counts = match self.buckets.get(slot_index) {
                    Some(counts) => *counts,
                    None => EventRateBucket::default(),
                };
                EventWindowBucket {
                    start_us: bucket.saturating_mul(EVENT_RATE_BUCKET_US),
                    events: counts.events,
                    positive: counts.positive,
                    negative: counts.negative,
                }
            })
            .collect();
        Some(EventWindowSnapshot {
            bucket_duration_us: EVENT_RATE_BUCKET_US,
            window_duration_us: span_us,
            total_events,
            positive_events,
            negative_events,
            total_rate_hz: rates.total_hz,
            positive_rate_hz: rates.positive_hz,
            negative_rate_hz: rates.negative_hz,
            buckets,
        })
    }
}

pub(super) fn representative_window_report(
    window: &EventRateWindow,
) -> Option<capture_protocol_core::RepresentativeEventWindowReport> {
    window.snapshot().map(
        |window| capture_protocol_core::RepresentativeEventWindowReport {
            bucket_duration_us: window.bucket_duration_us,
            window_duration_us: window.window_duration_us,
            total_events: window.total_events,
            positive_events: window.positive_events,
            negative_events: window.negative_events,
            total_rate_hz: window.total_rate_hz,
            positive_rate_hz: window.positive_rate_hz,
            negative_rate_hz: window.negative_rate_hz,
            buckets: window
                .buckets
                .into_iter()
                .map(
                    |bucket| capture_protocol_core::RepresentativeEventWindowBucketReport {
                        start_us: bucket.start_us,
                        total_events: bucket.events,
                        positive_events: bucket.positive,
                        negative_events: bucket.negative,
                    },
                )
                .collect(),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use native_stream_types::{NativeBatch, NativeEvent};
    use std::time::Instant;

    fn rate_test_batch(start_us: u64, span_us: u64, count: u64) -> NativeBatch {
        let events = (0..count)
            .map(|index| {
                let offset = if count <= 1 {
                    0
                } else {
                    index * span_us.saturating_sub(1) / (count - 1)
                };
                NativeEvent {
                    t_us: start_us + offset,
                    x: 1,
                    y: 1,
                    on: index % 2 == 0,
                }
            })
            .collect();
        NativeBatch {
            events,
            triggers: Vec::new(),
            sensor_clock_us: start_us + span_us,
            received_at: Instant::now(),
            health: None,
        }
    }

    fn observe_rate_batch(window: &mut EventRateWindow, batch: &NativeBatch) {
        let mut newest_event_us = None;
        for event in &batch.events {
            newest_event_us =
                Some(newest_event_us.map_or(event.t_us, |current: u64| current.max(event.t_us)));
            window.observe_event(event.t_us, event.on);
        }
        let latest_sensor_clock_us = newest_event_us.map_or(batch.sensor_clock_us, |newest| {
            batch.sensor_clock_us.max(newest)
        });
        window.advance_to(latest_sensor_clock_us);
    }

    #[test]
    fn seek_reset_discards_previous_window_and_keeps_constant_rate() {
        let mut window = EventRateWindow::default();
        for batch_index in 0..40u64 {
            observe_rate_batch(
                &mut window,
                &rate_test_batch(batch_index * 10_000, 10_000, 250),
            );
        }
        let before = window.rates();
        assert!((before.total_hz - 25_000.0).abs() < 1.0);
        assert!((before.positive_hz - 12_500.0).abs() < 1.0);
        assert!((before.negative_hz - 12_500.0).abs() < 1.0);
        let before_snapshot = window.snapshot().expect("representative window");
        assert!(!before_snapshot.buckets.is_empty());
        assert!(before_snapshot.buckets.len() <= EVENT_RATE_BUCKET_COUNT);
        assert!(
            before_snapshot.buckets.len()
                <= capture_protocol_core::MAX_REPRESENTATIVE_WINDOW_BUCKETS
        );
        assert!(before_snapshot.window_duration_us <= EVENT_RATE_WINDOW_US);
        assert_eq!(
            before_snapshot.total_events,
            before_snapshot.positive_events + before_snapshot.negative_events
        );
        assert_eq!(
            before_snapshot.total_events,
            before_snapshot
                .buckets
                .iter()
                .map(|bucket| bucket.events)
                .sum::<u64>()
        );
        let report = representative_window_report(&window).expect("representative report");
        assert_eq!(report.bucket_duration_us, EVENT_RATE_BUCKET_US);
        assert_eq!(report.total_events, before_snapshot.total_events);
        assert_eq!(report.buckets.len(), before_snapshot.buckets.len());

        window.reset();
        assert_eq!(window.rates(), EventRates::default());
        assert!(window.snapshot().is_none());
        assert!(representative_window_report(&window).is_none());

        let seek_base_us = 8_000_000_000_000u64;
        for batch_index in 0..40u64 {
            observe_rate_batch(
                &mut window,
                &rate_test_batch(seek_base_us + batch_index * 10_000, 10_000, 250),
            );
        }
        let after = window.rates();
        assert!((after.total_hz - 25_000.0).abs() < 1.0);
        assert!((after.positive_hz - 12_500.0).abs() < 1.0);
        assert!((after.negative_hz - 12_500.0).abs() < 1.0);
        assert!(window.snapshot().is_some());
    }
}
