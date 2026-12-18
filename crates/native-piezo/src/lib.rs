mod discovery;
mod phase;
mod reader;
mod sample;
mod spool;

#[cfg(test)]
mod tests;

use std::sync::Arc;

pub use discovery::{PiezoDiscoveryError, try_discover_piezo_port};
pub use native_stream_types::PiezoBatch;
pub use phase::{PiezoPhase, PiezoTransitionError};
pub use reader::{PiezoReader, PiezoRecycler, PiezoShutdownError, PiezoStartError};
pub use sample::{TickUnwrapper, parse_sample_line};
pub use spool::{
    MAX_PIEZO_SPOOL_RECORD_BYTES, PIEZO_SPOOL_SUFFIX, PiezoSpoolError, PiezoSpoolReceipt,
    PiezoSpoolSummary, PiezoSpoolWriter, encode_spool_record, read_spool, spool_path,
};

pub type PiezoWake = Arc<dyn Fn() + Send + Sync>;

pub(crate) use native_acquisition::RECYCLE_CAPACITY;
pub use native_acquisition::{
    BATCH_CAPACITY, BATCH_MAX_AGE, CHANNEL_CAPACITY, READ_TIMEOUT, READY_TIMEOUT, TICKS_PERIOD_US,
};
pub(crate) const PIEZO_USB_VID: u16 = 0x2E8A;
pub(crate) const PIEZO_USB_PID: u16 = 0x101F;
pub(crate) const RP2040_CDC_PID: u16 = 0x0005;
