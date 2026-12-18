use std::{collections::BTreeMap, mem::size_of};

use native_stream_types::{NativeEvent, NativeTrigger};

pub(crate) const WINDOW_US: u64 = 10_000;
pub(crate) const MAX_ROWS: usize = 4096;
pub(crate) const RATE_HEADER_BYTES: usize = 8;
pub(crate) const ROW_BYTES: usize = native_stream_types::mcap_contract::RATE_RECORD_BYTES;
pub(crate) const MAX_PAYLOAD_BYTES: usize = RATE_HEADER_BYTES + MAX_ROWS * ROW_BYTES;
pub(crate) const STATE_RESERVE_BYTES: usize =
    4 * size_of::<DerivedRates>() + size_of::<EncodedRates>();

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counts {
    on: u128,
    off: u128,
    rising: u128,
}

impl Counts {
    fn plus(self, other: Self) -> Self {
        Self {
            on: self.on + other.on,
            off: self.off + other.off,
            rising: self.rising + other.rising,
        }
    }

    fn minus(self, other: Self) -> Self {
        Self {
            on: self.on - other.on,
            off: self.off - other.off,
            rising: self.rising - other.rising,
        }
    }

    fn within_bin(self) -> Result<Self, RateError> {
        if self.on + self.off > u128::from(u64::MAX) || self.rising > u128::from(u64::MAX) {
            Err(RateError::CountOverflow)
        } else {
            Ok(self)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RateError {
    #[error("event timestamps regressed within or across batches")]
    EventRegression,
    #[error("trigger timestamps regressed within or across batches")]
    TriggerRegression,
    #[error("rate sample arrived in an already finalized bin")]
    FinalizedBin,
    #[error("rate-bin count exceeds uint64 range")]
    CountOverflow,
    #[error("rate accumulator is already finished")]
    Finished,
    #[error("rate payload header is truncated")]
    PayloadHeaderTruncated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bin {
    index: u64,
    counts: Counts,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Accumulator {
    pending: Option<Bin>,
    last_event_us: Option<u64>,
    last_trigger_us: Option<u64>,
    empty_windows_omitted: u64,
    finished: bool,
}

impl Accumulator {
    fn validate(
        &self,
        events: &[NativeEvent],
        triggers: &[NativeTrigger],
    ) -> Result<(), RateError> {
        if self.finished {
            return Err(RateError::Finished);
        }
        let mut previous = self.last_event_us;
        for event in events {
            if previous.is_some_and(|last| event.t_us < last) {
                return Err(RateError::EventRegression);
            }
            previous = Some(event.t_us);
        }
        previous = self.last_trigger_us;
        for trigger in triggers {
            if previous.is_some_and(|last| trigger.t_us < last) {
                return Err(RateError::TriggerRegression);
            }
            previous = Some(trigger.t_us);
        }
        for first in [
            events.first().map(|v| v.t_us),
            triggers.first().map(|v| v.t_us),
        ]
        .into_iter()
        .flatten()
        {
            if self
                .pending
                .is_some_and(|pending| first / WINDOW_US < pending.index)
            {
                return Err(RateError::FinalizedBin);
            }
        }
        let mut checked = *self;
        checked.visit(events, triggers, &mut |_| Ok::<(), RateError>(()))
    }

    fn visit<E: From<RateError>>(
        &mut self,
        events: &[NativeEvent],
        triggers: &[NativeTrigger],
        emit: &mut impl FnMut(Bin) -> Result<(), E>,
    ) -> Result<(), E> {
        let mut event_index = 0;
        let mut trigger_index = 0;
        while event_index < events.len() || trigger_index < triggers.len() {
            let event_bin = events.get(event_index).map(|v| v.t_us / WINDOW_US);
            let trigger_bin = triggers.get(trigger_index).map(|v| v.t_us / WINDOW_US);
            let index = match (event_bin, trigger_bin) {
                (Some(a), Some(b)) => a.min(b),
                (Some(a), None) | (None, Some(a)) => a,
                (None, None) => break,
            };
            let mut counts = Counts::default();
            while let Some(event) = events.get(event_index)
                && event.t_us / WINDOW_US == index
            {
                counts.on += u128::from(event.on);
                counts.off += u128::from(!event.on);
                event_index += 1;
            }
            while let Some(trigger) = triggers.get(trigger_index)
                && trigger.t_us / WINDOW_US == index
            {
                counts.rising += u128::from(trigger.rising);
                trigger_index += 1;
            }
            if let Some(pending) = self.pending {
                if pending.index == index {
                    counts = counts.plus(pending.counts);
                } else {
                    emit(pending)?;
                    self.empty_windows_omitted += index - pending.index - 1;
                }
            }
            self.pending = Some(Bin {
                index,
                counts: counts.within_bin()?,
            });
        }
        if let Some(last) = events.last() {
            self.last_event_us = Some(last.t_us);
        }
        if let Some(last) = triggers.last() {
            self.last_trigger_us = Some(last.t_us);
        }
        Ok(())
    }
}

struct EncodedRates {
    rows: usize,
    counts: Counts,
}

impl EncodedRates {
    fn new(payload: &mut Vec<u8>) -> Self {
        payload.clear();
        payload.extend_from_slice(b"RTE1\0\0\0\0");
        Self {
            rows: 0,
            counts: Counts::default(),
        }
    }

    fn append(&mut self, bin: Bin, payload: &mut Vec<u8>) {
        let start = bin.index * WINDOW_US;
        let width = ((1u128 << 64) - u128::from(start)).min(u128::from(WINDOW_US)) as u64;
        let center = start + width / 2;
        let scale = 1_000_000.0 / width as f64;
        let on = bin.counts.on as f64 * scale;
        let off = bin.counts.off as f64 * scale;
        payload.extend_from_slice(&center.to_le_bytes());
        for value in [on + off, on, off, bin.counts.rising as f64 * scale] {
            payload.extend_from_slice(&(value as f32).to_le_bytes());
        }
        self.rows += 1;
        self.counts = self.counts.plus(bin.counts);
    }

    fn flush<E: From<RateError>>(
        &mut self,
        payload: &mut Vec<u8>,
        published: &mut Counts,
        publish: &mut impl FnMut(&[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        if self.rows == 0 {
            return Ok(());
        }
        let Some(row_count) = payload.get_mut(4..8) else {
            return Err(RateError::PayloadHeaderTruncated.into());
        };
        row_count.copy_from_slice(&(self.rows as u32).to_le_bytes());
        publish(payload)?;
        *published = published.plus(self.counts);
        *self = Self::new(payload);
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct DerivedRates {
    accumulator: Accumulator,
    seen: Counts,
    skipped: Counts,
    published: Counts,
    error: Option<RateError>,
}

impl DerivedRates {
    pub(crate) fn add<E: From<RateError>>(
        &mut self,
        events: &[NativeEvent],
        triggers: &[NativeTrigger],
        payload: &mut Vec<u8>,
        mut publish: impl FnMut(&[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        let on = events.iter().filter(|v| v.on).count() as u128;
        let counts = Counts {
            on,
            off: events.len() as u128 - on,
            rising: triggers.iter().filter(|v| v.rising).count() as u128,
        };
        self.seen = self.seen.plus(counts);
        if self.error.is_some() {
            self.skipped = self.skipped.plus(counts);
            return Ok(());
        }
        if let Err(error) = self.accumulator.validate(events, triggers) {
            self.error = Some(error);
            return Ok(());
        }
        let mut encoded = EncodedRates::new(payload);
        self.accumulator.visit(events, triggers, &mut |bin| {
            encoded.append(bin, payload);
            if encoded.rows == MAX_ROWS {
                encoded.flush(payload, &mut self.published, &mut publish)?;
            }
            Ok::<(), E>(())
        })?;
        encoded.flush(payload, &mut self.published, &mut publish)
    }

    pub(crate) fn finish<E: From<RateError>>(
        &mut self,
        payload: &mut Vec<u8>,
        mut publish: impl FnMut(&[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        if self.error.is_some() || self.accumulator.finished {
            return Ok(());
        }
        self.accumulator.finished = true;
        let mut encoded = EncodedRates::new(payload);
        if let Some(bin) = self.accumulator.pending.take() {
            encoded.append(bin, payload);
        }
        encoded.flush(payload, &mut self.published, &mut publish)
    }

    pub(crate) fn append_metadata(&self, metadata: &mut BTreeMap<String, String>) {
        metadata.insert("rate_window_us".into(), WINDOW_US.to_string());
        metadata.insert(
            "empty_rate_windows_omitted".into(),
            self.accumulator.empty_windows_omitted.to_string(),
        );
        metadata.insert(
            "derived_rate_error".into(),
            match self.error {
                Some(error) => error.to_string(),
                None => String::new(),
            },
        );
        for (name, counts) in [
            ("seen", self.seen),
            ("published", self.published),
            ("skipped", self.skipped),
            (
                "stranded",
                self.seen.minus(self.skipped).minus(self.published),
            ),
        ] {
            for (field, count) in [
                ("events", counts.on + counts.off),
                ("on_events", counts.on),
                ("off_events", counts.off),
                ("rising_triggers", counts.rising),
            ] {
                metadata.insert(format!("derived_rate_{name}_{field}"), count.to_string());
            }
        }
    }
}

#[cfg(test)]
#[path = "rates_tests.rs"]
mod tests;
