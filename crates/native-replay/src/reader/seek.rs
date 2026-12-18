use std::collections::BTreeSet;

use crate::{NativeReplayError, NativeReplayResult, SeekStrategy, catalog::ReplayEntry};

use super::NativeReplayReader;

#[derive(Clone, Copy)]
pub(super) struct SeekSelection {
    pub(super) start_index: usize,
    pub(super) start_entry: ReplayEntry,
    pub(super) report_entry: ReplayEntry,
}

impl NativeReplayReader {
    pub(super) fn seek_indexed(&self, position_us: u64) -> NativeReplayResult<SeekSelection> {
        let event = self.entry_candidate(&self.catalog.event_start_order, position_us);
        let trigger = self.entry_candidate(&self.catalog.trigger_start_order, position_us);
        let selection = choose_selection(event, trigger, position_us).ok_or_else(|| {
            NativeReplayError::InvalidSource(
                "replay index contains no seekable sensor messages".to_owned(),
            )
        })?;
        if self.catalog.seek_strategy == SeekStrategy::ChunkMessageIndex
            && selection.start_entry.message_offset.is_none()
        {
            return Err(NativeReplayError::InvalidSource(
                "message index is missing for a seek target".to_owned(),
            ));
        }
        Ok(selection)
    }

    fn entry_candidate(&self, order: &[u32], position_us: u64) -> Option<(usize, ReplayEntry)> {
        let cover_start = order.partition_point(|&index| {
            self.catalog
                .entries
                .get(index as usize)
                .is_some_and(|entry| entry.sensor_end_us < position_us)
        });
        if let Some(&index) = order.get(cover_start) {
            let entry = *self.catalog.entries.get(index as usize)?;
            if entry.sensor_start_us <= position_us {
                return Some((index as usize, entry));
            }
            return cover_start.checked_sub(1).and_then(|previous| {
                let index = *order.get(previous)? as usize;
                let entry = *self.catalog.entries.get(index)?;
                Some((index, entry))
            });
        }
        let index = *order.last()? as usize;
        let entry = *self.catalog.entries.get(index)?;
        Some((index, entry))
    }

    pub(super) fn seek_partial(&self, position_us: u64) -> NativeReplayResult<SeekSelection> {
        let mut event_candidate: Option<(usize, ReplayEntry)> = None;
        let mut trigger_candidate: Option<(usize, ReplayEntry)> = None;
        if let Some((event_chunk, trigger_chunk)) = self.index.seek_chunk_hints(position_us)? {
            let mut ordinals = BTreeSet::new();
            if let Some(ordinal) = event_chunk {
                self.collect_hint_chain(
                    ordinal,
                    self.catalog.event_channel_id,
                    position_us,
                    &mut ordinals,
                )?;
            }
            if let Some(ordinal) = trigger_chunk {
                self.collect_hint_chain(
                    ordinal,
                    self.catalog.trigger_channel_id,
                    position_us,
                    &mut ordinals,
                )?;
            }
            for ordinal in ordinals {
                let decoded = self.decode_chunk(ordinal)?;
                for (span_ordinal, span) in decoded.spans.iter().enumerate() {
                    let index = ordinal
                        .saturating_mul(1_usize << 32)
                        .saturating_add(span_ordinal);
                    if span.channel_id == self.catalog.event_channel_id {
                        consider_candidate(&mut event_candidate, (index, *span), position_us);
                    } else if span.channel_id == self.catalog.trigger_channel_id {
                        consider_candidate(&mut trigger_candidate, (index, *span), position_us);
                    }
                }
            }
            if let Some(selection) =
                choose_selection(event_candidate, trigger_candidate, position_us)
            {
                return Ok(selection);
            }
        }
        let mut event_passed = self.info.declared_event_count == Some(0);
        let mut trigger_passed = self.info.declared_trigger_count == Some(0);
        let mut span_ordinal = 0_usize;
        for (ordinal, chunk) in self.catalog.chunks.iter().enumerate() {
            if chunk
                .counts
                .is_some_and(|counts| counts.event_count == 0 && counts.trigger_count == 0)
            {
                continue;
            }
            let decoded = self.decode_chunk(ordinal)?;
            for span in &decoded.spans {
                let is_event = span.channel_id == self.catalog.event_channel_id;
                let is_trigger = span.channel_id == self.catalog.trigger_channel_id;
                if is_event && span.sensor_start_us > position_us {
                    event_passed = true;
                }
                if is_trigger && span.sensor_start_us > position_us {
                    trigger_passed = true;
                }
                if span.sensor_start_us <= position_us {
                    let index = span_ordinal;
                    if is_event {
                        consider_candidate(&mut event_candidate, (index, *span), position_us);
                    } else if is_trigger {
                        consider_candidate(&mut trigger_candidate, (index, *span), position_us);
                    }
                }
                span_ordinal += 1;
            }
            if event_passed && trigger_passed {
                break;
            }
        }
        choose_selection(event_candidate, trigger_candidate, position_us).ok_or_else(|| {
            NativeReplayError::InvalidSource(
                "replay contains no seekable sensor messages".to_owned(),
            )
        })
    }

    fn collect_hint_chain(
        &self,
        ordinal: usize,
        channel_id: u16,
        position_us: u64,
        ordinals: &mut BTreeSet<usize>,
    ) -> NativeReplayResult<()> {
        let mut current = ordinal;
        ordinals.insert(current);
        while current > 0 {
            let previous = current - 1;
            let decoded = self.decode_chunk(previous)?;
            let covers = decoded.spans.iter().any(|span| {
                span.channel_id == channel_id
                    && span.sensor_start_us <= position_us
                    && span.sensor_end_us >= position_us
            });
            if !covers {
                break;
            }
            ordinals.insert(previous);
            current = previous;
        }
        Ok(())
    }
}

fn consider_candidate(
    current: &mut Option<(usize, ReplayEntry)>,
    candidate: (usize, ReplayEntry),
    position_us: u64,
) {
    if candidate.1.sensor_start_us > position_us {
        return;
    }
    let covers = candidate.1.sensor_end_us >= position_us;
    let replace = match current {
        None => true,
        Some(existing) => {
            let existing_covers = existing.1.sensor_end_us >= position_us;
            match (covers, existing_covers) {
                (true, false) => true,
                (false, true) => false,
                (true, true) => candidate.0 < existing.0,
                (false, false) => candidate.0 > existing.0,
            }
        }
    };
    if replace {
        *current = Some(candidate);
    }
}

fn choose_selection(
    event: Option<(usize, ReplayEntry)>,
    trigger: Option<(usize, ReplayEntry)>,
    position_us: u64,
) -> Option<SeekSelection> {
    let covering = [event, trigger]
        .into_iter()
        .flatten()
        .filter(|candidate| candidate.1.sensor_end_us >= position_us)
        .min_by_key(|candidate| candidate.0);
    let start = covering.or_else(|| {
        [event, trigger]
            .into_iter()
            .flatten()
            .max_by_key(|candidate| candidate.0)
    })?;
    let mut report: Option<(usize, ReplayEntry)> = None;
    for candidate in [event, trigger].into_iter().flatten() {
        if candidate.1.sensor_start_us <= position_us && position_us <= candidate.1.sensor_end_us {
            report = Some(match report {
                None => candidate,
                Some(current) => {
                    if entry_key(candidate) > entry_key(current) {
                        candidate
                    } else {
                        current
                    }
                }
            });
        }
    }
    Some(SeekSelection {
        start_index: start.0,
        start_entry: start.1,
        report_entry: report.map_or(start.1, |candidate| candidate.1),
    })
}

fn entry_key(candidate: (usize, ReplayEntry)) -> (u64, u64, usize) {
    (
        candidate.1.sensor_start_us,
        candidate.1.sensor_end_us,
        candidate.0,
    )
}
