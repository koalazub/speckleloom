pub(crate) mod usb;
pub(crate) mod usbtmc;

use std::time::Duration;

pub const QUERY_TIMEOUT: Duration = Duration::from_secs(5);
pub const MAX_RESPONSE_BYTES: usize = 16384;
pub(crate) const USBTMC_CLASS: u8 = 0xFE;
pub(crate) const USBTMC_SUBCLASS: u8 = 3;
pub(crate) const USBTMC_PROTOCOLS: [u8; 2] = [0, 1];
pub(crate) const USBTMC_MSG_OUT: u8 = 1;
pub(crate) const USBTMC_MSG_IN_REQUEST: u8 = 2;
pub(crate) const USBTMC_MSG_IN: u8 = 2;
pub(crate) const USBTMC_HEADER_BYTES: usize = 12;
pub(crate) const USBTMC_EOM: u8 = 0x01;
pub(crate) const USBTMC_IN_REQUEST_BYTES: usize = 4096;
