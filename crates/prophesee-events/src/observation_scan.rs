use std::sync::Mutex;

use super::{FileIdentity, ScanContext, SensorRecord, TimeStats};

const MAX_CACHED_BATCHES: usize = 16_384;

static VALIDATED_SOURCE: Mutex<Option<ValidatedSource>> = Mutex::new(None);

#[derive(Clone, Copy)]
pub(crate) struct SensorInterval {
    pub start_us: u64,
    pub end_us_exclusive: u128,
}

impl SensorInterval {
    fn intersects(self, first_us: u64, last_us: u64) -> bool {
        last_us >= self.start_us && u128::from(first_us) < self.end_us_exclusive
    }
}

pub(crate) trait ScanVisitor {
    fn record(&mut self, record: SensorRecord, context: ScanContext) -> Result<(), String>;

    fn interval(&self) -> Option<SensorInterval> {
        None
    }

    fn retain_configuration_packets(&self) -> bool {
        false
    }

    fn skipped(&mut self, _summary: &BatchSummary) -> Result<(), String> {
        Err("sequential MCAP visitor cannot skip sensor records".into())
    }

    fn checkpoint(&mut self) -> Result<(), String> {
        self.check_cancelled()
    }

    fn check_cancelled(&self) -> Result<(), String> {
        super::check_interrupted()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BatchKind {
    Events,
    Triggers,
}

#[derive(Clone, Debug)]
pub(crate) struct BatchSummary {
    pub kind: BatchKind,
    pub times: TimeStats,
    pub polarity_counts: [u64; 2],
}

impl BatchSummary {
    pub fn new(kind: BatchKind) -> Self {
        Self {
            kind,
            times: TimeStats::default(),
            polarity_counts: [0; 2],
        }
    }

    fn intersects(&self, interval: SensorInterval) -> bool {
        self.times
            .first_us
            .zip(self.times.last_us)
            .is_some_and(|(first, last)| interval.intersects(first, last))
    }

    pub fn apply(&self, stats: &mut TimeStats, last_us: &mut Option<u64>) -> Result<(), String> {
        if last_us
            .zip(self.times.first_us)
            .is_some_and(|(previous, first)| first < previous)
        {
            return Err("sensor timestamps regress across cached MCAP messages".into());
        }
        stats.count = stats
            .count
            .checked_add(self.times.count)
            .ok_or_else(|| "record count exceeds uint64".to_owned())?;
        if self.times.count != 0 {
            stats.first_us = stats.first_us.or(self.times.first_us);
            stats.last_us = self.times.last_us;
            *last_us = self.times.last_us;
        }
        Ok(())
    }
}

struct ValidatedBatch {
    payload_bytes: usize,
    context: ScanContext,
    summary: BatchSummary,
}

struct ValidatedSource {
    identity: FileIdentity,
    sha256: Option<[u8; 32]>,
    batches: Vec<ValidatedBatch>,
}

pub(crate) struct BatchCache {
    source: ValidatedSource,
    cursor: usize,
    confirmed: bool,
    pub reused_batches: u64,
    pub decoded_batches: u64,
}

impl BatchCache {
    pub fn open(identity: FileIdentity) -> Self {
        let cached = VALIDATED_SOURCE
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        let source = cached
            .filter(|source| source.identity == identity)
            .unwrap_or_else(|| ValidatedSource {
                identity,
                sha256: None,
                batches: Vec::new(),
            });
        Self {
            source,
            cursor: 0,
            confirmed: false,
            reused_batches: 0,
            decoded_batches: 0,
        }
    }

    pub fn skipped_batch(
        &mut self,
        payload_bytes: usize,
        context: ScanContext,
        kind: BatchKind,
        interval: SensorInterval,
    ) -> Option<BatchSummary> {
        self.source.sha256?;
        let batch = self.source.batches.get(self.cursor)?;
        if batch.payload_bytes != payload_bytes
            || batch.context != context
            || batch.summary.kind != kind
            || batch.summary.intersects(interval)
        {
            return None;
        }
        self.cursor += 1;
        self.reused_batches += 1;
        Some(batch.summary.clone())
    }

    pub fn decoded(&mut self, payload_bytes: usize, context: ScanContext, summary: BatchSummary) {
        if self.cursor < MAX_CACHED_BATCHES {
            let batch = ValidatedBatch {
                payload_bytes,
                context,
                summary,
            };
            if self.cursor < self.source.batches.len() {
                self.source.batches[self.cursor] = batch;
            } else {
                self.source.batches.push(batch);
            }
        }
        self.cursor = self.cursor.saturating_add(1);
        self.decoded_batches += 1;
    }

    pub fn confirm_source_fingerprint(&mut self, sha256: [u8; 32]) -> Result<(), String> {
        self.confirmed = false;
        if self
            .source
            .sha256
            .is_some_and(|expected| expected != sha256)
        {
            return Err("MCAP source fingerprint changed while reusing validated batches".into());
        }
        self.source.sha256 = Some(sha256);
        self.confirmed = true;
        Ok(())
    }

    pub fn commit(mut self) {
        if !self.confirmed {
            return;
        }
        self.source.batches.truncate(self.cursor);
        if let Ok(mut slot) = VALIDATED_SOURCE.lock() {
            *slot = Some(self.source);
        }
    }
}

pub(crate) fn payload_may_intersect(
    kind: BatchKind,
    data: &[u8],
    interval: SensorInterval,
) -> bool {
    let bounds = || -> Option<(u64, u64)> {
        let header = match kind {
            BatchKind::Events => 16,
            BatchKind::Triggers => 8,
        };
        if data.len() < header + 10 {
            return None;
        }
        let count = u32::from_le_bytes(data.get(4..8)?.try_into().ok()?) as usize;
        if count.checked_mul(10)?.checked_add(header)? != data.len() {
            return None;
        }
        match kind {
            BatchKind::Events => {
                let base = u64::from_le_bytes(data[8..16].try_into().ok()?);
                let first = u32::from_le_bytes(data[16..20].try_into().ok()?);
                let last =
                    u32::from_le_bytes(data[data.len() - 10..data.len() - 6].try_into().ok()?);
                Some((
                    base.checked_add(first.into())?,
                    base.checked_add(last.into())?,
                ))
            }
            BatchKind::Triggers => Some((
                u64::from_le_bytes(data[8..16].try_into().ok()?),
                u64::from_le_bytes(data[data.len() - 10..data.len() - 2].try_into().ok()?),
            )),
        }
    };
    bounds().is_none_or(|(first, last)| first > last || interval.intersects(first, last))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> ScanContext {
        ScanContext {
            geometry: Some(super::super::DeviceGeometry {
                width: 4,
                height: 3,
            }),
            event_channel_declared: true,
            trigger_channel_declared: true,
        }
    }

    fn cache() -> BatchCache {
        let file = tempfile::tempfile().unwrap();
        BatchCache {
            source: ValidatedSource {
                identity: super::super::file_identity(&file.metadata().unwrap()),
                sha256: None,
                batches: Vec::new(),
            },
            cursor: 0,
            confirmed: false,
            reused_batches: 0,
            decoded_batches: 0,
        }
    }

    fn summary() -> BatchSummary {
        BatchSummary {
            kind: BatchKind::Events,
            times: TimeStats {
                count: 2,
                first_us: Some(u64::MAX - 1),
                last_us: Some(u64::MAX),
            },
            polarity_counts: [1, 1],
        }
    }

    #[test]
    fn batch_cache_requires_matching_size_context_kind_interval_and_complete_source_hash() {
        let mut cache = cache();
        cache.decoded(36, context(), summary());
        cache.confirm_source_fingerprint([1; 32]).unwrap();
        cache.cursor = 0;
        let before = SensorInterval {
            start_us: 0,
            end_us_exclusive: u128::from(u64::MAX - 1),
        };
        let mut wrong_geometry = context();
        wrong_geometry.geometry.as_mut().unwrap().width = 2;
        for (size, context, kind, interval) in [
            (37, context(), BatchKind::Events, before),
            (36, wrong_geometry, BatchKind::Events, before),
            (36, context(), BatchKind::Triggers, before),
            (
                36,
                context(),
                BatchKind::Events,
                SensorInterval {
                    start_us: u64::MAX,
                    end_us_exclusive: u128::from(u64::MAX) + 1,
                },
            ),
        ] {
            assert!(cache.skipped_batch(size, context, kind, interval).is_none());
            assert_eq!(cache.cursor, 0);
        }
        let reused = cache
            .skipped_batch(36, context(), BatchKind::Events, before)
            .unwrap();
        let mut stats = TimeStats::default();
        let mut last = None;
        reused.apply(&mut stats, &mut last).unwrap();
        assert_eq!(stats, summary().times);
        assert_eq!(last, Some(u64::MAX));
        assert!(
            reused
                .apply(&mut stats, &mut last)
                .unwrap_err()
                .contains("regress")
        );
        assert_eq!(cache.reused_batches, 1);
        cache.confirmed = false;
        assert!(
            cache
                .confirm_source_fingerprint([2; 32])
                .unwrap_err()
                .contains("fingerprint changed")
        );
        assert!(!cache.confirmed);
        cache.confirm_source_fingerprint([1; 32]).unwrap();
        assert!(cache.confirmed);
    }

    #[test]
    fn cached_scan_cannot_return_validated_results_when_complete_source_hash_differs() {
        use native_stream_types::{NativeBatch, NativeDeviceInfo, NativeEvent};
        use std::{fs::File, sync::Arc, time::Instant};

        struct ExcludedInterval;

        impl ScanVisitor for ExcludedInterval {
            fn record(&mut self, _: SensorRecord, _: ScanContext) -> Result<(), String> {
                Err("fixture event should be outside the interval".into())
            }

            fn interval(&self) -> Option<SensorInterval> {
                Some(SensorInterval {
                    start_us: 100,
                    end_us_exclusive: 200,
                })
            }

            fn skipped(&mut self, _: &BatchSummary) -> Result<(), String> {
                Ok(())
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("synthetic-hash-veto.mcap");
        let mut recorder = native_recording::NativeRecorder::start(
            &source,
            &NativeDeviceInfo {
                name: "synthetic-hash-veto".into(),
                serial: "synthetic".into(),
                width: 1,
                height: 1,
            },
            None,
        )
        .unwrap();
        recorder
            .submit(Arc::new(NativeBatch {
                events: vec![NativeEvent {
                    t_us: 1,
                    x: 0,
                    y: 0,
                    on: true,
                }],
                triggers: Vec::new(),
                sensor_clock_us: 1,
                received_at: Instant::now(),
                health: None,
            }))
            .unwrap();
        recorder.finish().unwrap();
        let mut file = File::open(source).unwrap();
        let mut cache = BatchCache::open(super::super::file_identity(&file.metadata().unwrap()));
        super::super::scan_mcap_visiting(
            &mut file,
            &mut ExcludedInterval,
            "test",
            Some(&mut cache),
        )
        .unwrap();
        assert!(cache.confirmed);
        cache.cursor = 0;
        cache.confirmed = false;
        cache.source.sha256 = Some([0; 32]);
        let error = super::super::scan_mcap_visiting(
            &mut file,
            &mut ExcludedInterval,
            "test",
            Some(&mut cache),
        )
        .unwrap_err();
        assert!(error.contains("source fingerprint changed"), "{error}");
        assert_eq!(cache.reused_batches, 1);
        assert!(!cache.confirmed);
    }

    #[test]
    fn batch_cache_has_a_fixed_allocation_limit_and_continues_sequentially() {
        let mut cache = cache();
        for _ in 0..MAX_CACHED_BATCHES + 10 {
            cache.decoded(36, context(), summary());
        }
        assert_eq!(cache.source.batches.len(), MAX_CACHED_BATCHES);
        assert!(
            cache.source.batches.capacity() * std::mem::size_of::<ValidatedBatch>()
                <= 4 * 1024 * 1024
        );
        assert!(
            cache
                .skipped_batch(
                    36,
                    context(),
                    BatchKind::Events,
                    SensorInterval {
                        start_us: 0,
                        end_us_exclusive: 1,
                    }
                )
                .is_none()
        );
        assert_eq!(cache.decoded_batches, (MAX_CACHED_BATCHES + 10) as u64);
    }
}
