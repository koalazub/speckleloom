use native_stream_types::PiezoSample;
use std::{collections::VecDeque, sync::Arc};

use super::model::{
    BUCKET_COUNT, BUCKET_US, GRAPH_WINDOW_US, MAX_BUCKET_SAMPLES, PiezoBucket, PiezoSignalFrame,
    bucket_from_sorted, bucket_onsets, pin_mv, signal_stats, sort_samples,
};

struct BucketAccum {
    start_us: u64,
    values_mv: Vec<f32>,
}

#[derive(Default)]
pub struct PiezoSignalBuilder {
    current: Option<BucketAccum>,
    ring: VecDeque<PiezoBucket>,
    sequence: u64,
    last_published_bucket_start: Option<u64>,
}

impl PiezoSignalBuilder {
    pub fn push(&mut self, sample: &PiezoSample) {
        let value_mv = pin_mv(sample.raw);
        let start_us = sample.device_us - sample.device_us % BUCKET_US;
        if let Some(current) = self.current.take() {
            if start_us == current.start_us {
                let mut current = current;
                if current.values_mv.len() < MAX_BUCKET_SAMPLES {
                    current.values_mv.push(value_mv);
                }
                self.current = Some(current);
                return;
            }
            if start_us > current.start_us {
                let bucket = finalize(current);
                self.ring.push_back(bucket);
                while self.ring.len() >= BUCKET_COUNT {
                    self.ring.pop_front();
                }
            } else {
                self.ring.clear();
            }
        }
        self.current = Some(BucketAccum {
            start_us,
            values_mv: vec![value_mv],
        });
    }

    pub fn publish(&mut self) -> Option<Arc<PiezoSignalFrame>> {
        let last_finalized = self.ring.back()?.start_us;
        if self.last_published_bucket_start == Some(last_finalized) {
            return None;
        }
        let window_end = last_finalized + BUCKET_US;
        let window_start = window_end.saturating_sub(GRAPH_WINDOW_US);
        let buckets: Vec<PiezoBucket> = self
            .ring
            .iter()
            .copied()
            .filter(|bucket| bucket.start_us >= window_start)
            .collect();
        self.last_published_bucket_start = Some(last_finalized);
        self.sequence = self.sequence.wrapping_add(1);
        let stats = signal_stats(&buckets);
        let onsets = bucket_onsets(&buckets);
        Some(Arc::new(PiezoSignalFrame {
            sequence: self.sequence,
            window_start_us: window_start,
            window_end_us: window_end,
            buckets,
            stats,
            onsets,
        }))
    }
}

fn finalize(current: BucketAccum) -> PiezoBucket {
    let mut values = current.values_mv;
    sort_samples(&mut values);
    let start_us = current.start_us;
    bucket_from_sorted(start_us, &values)
}
