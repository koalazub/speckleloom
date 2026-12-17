mod discovery;
mod phase;
mod reader;
mod sample;

#[cfg(test)]
mod tests;

use std::sync::Arc;

pub use discovery::try_discover_piezo_port;
pub use native_stream_types::PiezoBatch;
pub use phase::PiezoPhase;
pub use reader::{PiezoReader, PiezoRecycler, PiezoStartError};
pub use sample::{TickUnwrapper, parse_sample_line};

pub type PiezoWake = Arc<dyn Fn() + Send + Sync>;

pub use native_acquisition::{
    BATCH_CAPACITY, BATCH_MAX_AGE, CHANNEL_CAPACITY, READ_TIMEOUT, READY_TIMEOUT,
    TICKS_PERIOD_US,
};
pub(crate) use native_acquisition::{READ_BUFFER_BYTES, RECYCLE_CAPACITY};
pub(crate) const PIEZO_USB_VID: u16 = 0x2E8A;
pub(crate) const PIEZO_USB_PID: u16 = 0x101F;
pub(crate) const RP2040_CDC_PID: u16 = 0x0005;
