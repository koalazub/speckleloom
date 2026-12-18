use std::collections::BTreeMap;

use native_stream_types::{NativeEvent, NativeTrigger};

pub const RATE_WINDOW_US: u64 = 10_000;
pub const RATE_MAX_ROWS: usize = 4096;
pub const RATE_ROW_BYTES: usize = 24;
pub const RATE_PAYLOAD_MAX_BYTES: usize = 8 + RATE_MAX_ROWS * RATE_ROW_BYTES;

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

    fn bounded(self) -> Result<Self, RateError> {
        if self.on + self.off > u128::from(u64::MAX) || self.rising > u128::from(u64::MAX) {
            Err(RateError::CountOverflow)
        } else {
            Ok(self)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RateError {
    EventRegression,
    TriggerRegression,
    FinalizedBin,
    CountOverflow,
    Finished,
}

impl RateError {
    fn message(self) -> &'static str {
        match self {
            Self::EventRegression => "event timestamps regressed within or across raw EVT3 blocks",
            Self::TriggerRegression => {
                "trigger timestamps regressed within or across raw EVT3 blocks"
            }
            Self::FinalizedBin => "rate sample arrived in an already finalized bin",
            Self::CountOverflow => "rate-bin count exceeds uint64 range",
            Self::Finished => "rate accumulator is already finished",
        }
    }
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
            events.first().map(|value| value.t_us),
            triggers.first().map(|value| value.t_us),
        ]
        .into_iter()
        .flatten()
        {
            if self
                .pending
                .is_some_and(|pending| first / RATE_WINDOW_US < pending.index)
            {
                return Err(RateError::FinalizedBin);
            }
        }
        let mut checked = *self;
        match checked.visit(events, triggers, &mut |_| {
            Ok::<(), std::convert::Infallible>(())
        }) {
            Ok(()) => Ok(()),
            Err(VisitError::Rate(error)) => Err(error),
            Err(VisitError::Emit(never)) => match never {},
        }
    }

    fn visit<E>(
        &mut self,
        events: &[NativeEvent],
        triggers: &[NativeTrigger],
        emit: &mut impl FnMut(Bin) -> Result<(), E>,
    ) -> Result<(), VisitError<E>> {
        let mut event_index = 0;
        let mut trigger_index = 0;
        while event_index < events.len() || trigger_index < triggers.len() {
            let event_bin = events
                .get(event_index)
                .map(|value| value.t_us / RATE_WINDOW_US);
            let trigger_bin = triggers
                .get(trigger_index)
                .map(|value| value.t_us / RATE_WINDOW_US);
            let index = match (event_bin, trigger_bin) {
                (Some(a), Some(b)) => a.min(b),
                (Some(a), None) | (None, Some(a)) => a,
                (None, None) => break,
            };
            let mut counts = Counts::default();
            while let Some(event) = events.get(event_index)
                && event.t_us / RATE_WINDOW_US == index
            {
                counts.on += u128::from(event.on);
                counts.off += u128::from(!event.on);
                event_index += 1;
            }
            while let Some(trigger) = triggers.get(trigger_index)
                && trigger.t_us / RATE_WINDOW_US == index
            {
                counts.rising += u128::from(trigger.rising);
                trigger_index += 1;
            }
            if let Some(pending) = self.pending {
                if pending.index == index {
                    counts = counts.plus(pending.counts);
                } else {
                    emit(pending).map_err(VisitError::Emit)?;
                    self.empty_windows_omitted += index - pending.index - 1;
                }
            }
            self.pending = Some(Bin {
                index,
                counts: counts.bounded().map_err(VisitError::Rate)?,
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

enum VisitError<E> {
    Rate(RateError),
    Emit(E),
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
        let start = bin.index * RATE_WINDOW_US;
        let width = ((1_u128 << 64) - u128::from(start)).min(u128::from(RATE_WINDOW_US)) as u64;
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

    fn flush<E>(
        &mut self,
        payload: &mut Vec<u8>,
        published: &mut Counts,
        publish: &mut impl FnMut(&[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        if self.rows == 0 {
            return Ok(());
        }
        let count = (self.rows as u32).to_le_bytes();
        for (target, source) in payload.iter_mut().skip(4).take(4).zip(count) {
            *target = source;
        }
        publish(payload)?;
        *published = published.plus(self.counts);
        *self = Self::new(payload);
        Ok(())
    }
}

#[derive(Default)]
pub struct DerivedRates {
    accumulator: Accumulator,
    seen: Counts,
    skipped: Counts,
    published: Counts,
    error: Option<RateError>,
}

impl From<RateError> for String {
    fn from(error: RateError) -> Self {
        error.message().into()
    }
}

impl DerivedRates {
    pub fn add<E>(
        &mut self,
        events: &[NativeEvent],
        triggers: &[NativeTrigger],
        payload: &mut Vec<u8>,
        mut publish: impl FnMut(&[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        let on = events.iter().filter(|value| value.on).count() as u128;
        let counts = Counts {
            on,
            off: events.len() as u128 - on,
            rising: triggers.iter().filter(|value| value.rising).count() as u128,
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
        match self.accumulator.visit(events, triggers, &mut |bin| {
            encoded.append(bin, payload);
            if encoded.rows == RATE_MAX_ROWS {
                encoded.flush(payload, &mut self.published, &mut publish)?;
            }
            Ok(())
        }) {
            Ok(()) => {}
            Err(VisitError::Emit(error)) => return Err(error),
            Err(VisitError::Rate(error)) => {
                self.error = Some(error);
                return Ok(());
            }
        }
        encoded.flush(payload, &mut self.published, &mut publish)
    }

    pub fn finish<E>(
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

    pub fn append_metadata(&self, metadata: &mut BTreeMap<String, String>) {
        metadata.insert("rate_window_us".into(), RATE_WINDOW_US.to_string());
        metadata.insert(
            "empty_rate_windows_omitted".into(),
            self.accumulator.empty_windows_omitted.to_string(),
        );
        metadata.insert(
            "derived_rate_error".into(),
            self.error.map_or("", RateError::message).into(),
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

    pub fn error(&self) -> Option<&'static str> {
        self.error.map(RateError::message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::{Context, Result, anyhow};

    fn event(t_us: u64, on: bool) -> NativeEvent {
        NativeEvent {
            t_us,
            x: 0,
            y: 0,
            on,
        }
    }

    fn trigger(t_us: u64, rising: bool) -> NativeTrigger {
        NativeTrigger {
            t_us,
            id: 1,
            rising,
        }
    }

    #[test]
    fn rate_bins_match_the_established_window_and_row_layout() -> Result<()> {
        let mut rates = DerivedRates::default();
        let mut payload = Vec::new();
        let mut published = Vec::new();
        rates
            .add::<String>(
                &[event(0, true), event(9_999, false)],
                &[trigger(5_000, true)],
                &mut payload,
                |message| {
                    published.push(message.to_vec());
                    Ok(())
                },
            )
            .map_err(anyhow::Error::msg)?;
        rates
            .add::<String>(&[event(10_000, true)], &[], &mut payload, |message| {
                published.push(message.to_vec());
                Ok(())
            })
            .map_err(anyhow::Error::msg)?;
        rates
            .finish::<String>(&mut payload, |message| {
                published.push(message.to_vec());
                Ok(())
            })
            .map_err(anyhow::Error::msg)?;
        assert_eq!(published.len(), 2);
        let first = published.first().context("first published rate payload")?;
        assert_eq!(first.get(..4), Some(&b"RTE1"[..]));
        let count_bytes = first
            .get(4..8)
            .and_then(|bytes| bytes.first_chunk::<4>())
            .context("rate payload count bytes")?;
        assert_eq!(u32::from_le_bytes(*count_bytes), 1);
        let mut metadata = BTreeMap::new();
        rates.append_metadata(&mut metadata);
        assert_eq!(
            metadata.get("rate_window_us").map(String::as_str),
            Some("10000")
        );
        assert_eq!(
            metadata
                .get("empty_rate_windows_omitted")
                .map(String::as_str),
            Some("0")
        );
        assert_eq!(
            metadata.get("derived_rate_error").map(String::as_str),
            Some("")
        );
        assert_eq!(
            metadata.get("derived_rate_seen_events").map(String::as_str),
            Some("3")
        );
        assert_eq!(
            metadata
                .get("derived_rate_published_events")
                .map(String::as_str),
            Some("3")
        );
        assert_eq!(
            metadata
                .get("derived_rate_published_rising_triggers")
                .map(String::as_str),
            Some("1")
        );
        Ok(())
    }

    #[test]
    fn rate_regression_is_visible_and_does_not_block_the_primary_stream() -> Result<()> {
        let mut rates = DerivedRates::default();
        let mut payload = Vec::new();
        rates
            .add::<String>(&[event(10, true)], &[], &mut payload, |_| Ok(()))
            .map_err(anyhow::Error::msg)?;
        rates
            .add::<String>(&[event(5, false)], &[], &mut payload, |_| Ok(()))
            .map_err(anyhow::Error::msg)?;
        let error = rates.error().ok_or_else(|| anyhow!("rate error missing"))?;
        assert!(error.contains("regressed"));
        rates
            .finish::<String>(&mut payload, |_| Ok(()))
            .map_err(anyhow::Error::msg)?;
        let mut metadata = BTreeMap::new();
        rates.append_metadata(&mut metadata);
        let rate_error = metadata
            .get("derived_rate_error")
            .context("derived_rate_error metadata")?;
        assert!(rate_error.contains("regressed"));
        assert_eq!(
            metadata
                .get("derived_rate_skipped_events")
                .map(String::as_str),
            Some("0")
        );
        assert_eq!(
            metadata
                .get("derived_rate_stranded_events")
                .map(String::as_str),
            Some("2")
        );
        Ok(())
    }
}
