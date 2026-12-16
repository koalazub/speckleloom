use std::{mem::size_of, time::Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeEvent {
    pub t_us: u64,
    pub x: u16,
    pub y: u16,
    pub on: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeTrigger {
    pub t_us: u64,
    pub id: u8,
    pub rising: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NativeDriverHealth {
    pub backlog_packets: u64,
    pub dropped_packets: Option<u64>,
    pub delivery_latency_ms: f64,
}

#[derive(Debug)]
pub struct NativeBatch {
    pub events: Vec<NativeEvent>,
    pub triggers: Vec<NativeTrigger>,
    pub sensor_clock_us: u64,
    pub received_at: Instant,
    pub health: Option<NativeDriverHealth>,
}

impl NativeBatch {
    pub fn retained_bytes(&self) -> usize {
        size_of::<Self>()
            .saturating_add(
                self.events
                    .capacity()
                    .saturating_mul(size_of::<NativeEvent>()),
            )
            .saturating_add(
                self.triggers
                    .capacity()
                    .saturating_mul(size_of::<NativeTrigger>()),
            )
    }
}
