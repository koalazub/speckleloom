mod batch;
mod device;
mod piezo;
mod recording;

pub mod mcap_contract;
pub mod pixel_profile;
pub mod recording_context;

pub use batch::{NativeBatch, NativeDriverHealth, NativeEvent, NativeTrigger};
pub use device::{NativeDeviceInfo, NativePreviewFrame};
pub use piezo::{
    MonotonicPiezoSamples, PiezoBatch, PiezoCodecError, PiezoSample, decode_piezo_batch,
    encode_piezo_batch,
};
pub use pixel_profile::{
    EVK4_HOT_PIXEL_DETECTION_PROFILE, EVK4_HOT_PIXEL_PROFILE, EVK4_PIXEL_MASK_PROFILE,
    HotPixelDetectionProfile, HotPixelDetectionProfileError, HotPixelProfile, HotPixelProfileError,
    PixelMaskEncoding, PixelMaskProfile, PixelMaskProfileError, PixelMaskSupport,
};
pub use recording::{NativeRecordingConfiguration, NativeRecordingReceipt};

pub const MAX_NATIVE_BATCH_EVENTS: usize = 200_000;
pub const MAX_NATIVE_PREVIEW_EDGE: u32 = 1280;
pub const MAX_NATIVE_RECORDING_BYTES: usize = 32 * 1024 * 1024;
