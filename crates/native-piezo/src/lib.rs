mod discovery;
mod phase;
mod reader;
mod sample;

#[cfg(test)]
mod tests;

use std::{sync::Arc, time::Duration};

pub use discovery::{discover_piezo_port, try_discover_piezo_port};
pub use native_stream_types::PiezoBatch;
pub use phase::PiezoPhase;
pub use reader::{PiezoReader, PiezoRecycler, PiezoStartError};
pub use sample::{TickUnwrapper, parse_sample_line};

pub type PiezoWake = Arc<dyn Fn() + Send + Sync>;

pub const TICKS_PERIOD_US: u64 = 1 << 30;
pub const BATCH_CAPACITY: usize = 1024;
pub const BATCH_MAX_AGE: Duration = Duration::from_millis(50);
pub const CHANNEL_CAPACITY: usize = 128;
pub const READY_TIMEOUT: Duration = Duration::from_secs(3);
pub const READ_TIMEOUT: Duration = Duration::from_millis(100);
pub(crate) const RECYCLE_CAPACITY: usize = 4;
pub(crate) const READ_BUFFER_BYTES: usize = 8192;
pub(crate) const PIEZO_USB_VID: u16 = 0x2E8A;
pub(crate) const PIEZO_USB_PID: u16 = 0x101F;
pub(crate) const RP2040_CDC_PID: u16 = 0x0005;
