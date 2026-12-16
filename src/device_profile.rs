pub(crate) use capture_protocol_core::configuration::{
    NATIVE_DRIVER_NAME as DRIVER_NAME, NATIVE_DRIVER_VERSION as DRIVER_VERSION,
};
pub(crate) const MIN_BIAS_REGISTER: i16 = 0;
pub(crate) const MAX_BIAS_REGISTER: i16 = u8::MAX as i16;
pub(crate) const MIN_RATE_LIMITER_PERIOD_US: u16 = 1;
pub(crate) const MAX_RATE_LIMITER_PERIOD_US: u16 = 200;
pub(crate) const MAX_RATE_LIMITER_EVENTS: u32 = (1 << 22) - 1;
pub(crate) const X_MASK_WORDS: usize = 20;
pub(crate) const Y_MASK_WORDS: usize = 12;
pub(crate) const PIXEL_MASK_WORDS: usize = 21;
