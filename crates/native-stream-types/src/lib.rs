mod batch;
pub mod clock;
mod device;
mod lvdt;
mod piezo;
mod recording;

pub mod geometry;
pub mod mcap_contract;
pub mod pixel_profile;
pub mod recording_context;
pub mod recording_provenance;

pub use batch::{NativeBatch, NativeDriverHealth, NativeEvent, NativeTrigger};
pub use device::{NativeDeviceInfo, NativePreviewFrame};
pub use geometry::{
    EVK4_SENSOR_GEOMETRY, EVK4_SENSOR_HEIGHT_PX, EVK4_SENSOR_WIDTH_PX, EVK4_X_MASK_PROFILE,
    EVK4_X_MASK_WORDS, EVK4_Y_MASK_PROFILE, EVK4_Y_MASK_WORDS, FrameGeometry, FrameGeometryError,
    GeometryAxis, MAX_NATIVE_PREVIEW_EDGE, MAX_SENSOR_EDGE_PX, MAX_SENSOR_PIXELS,
    MAX_UINT16_SENSOR_EDGE_PX, NATIVE_SENSOR_BOUNDS, PREVIEW_SENSOR_BOUNDS, PreviewEdge,
    PreviewEdgeError, RAW_EVT3_MAX_SENSOR_EDGE_PX, RAW_EVT3_MAX_SENSOR_PIXELS,
    RAW_EVT3_SENSOR_BOUNDS, RERUN_PROJECTION_MAX_PIXELS, RERUN_PROJECTION_SENSOR_BOUNDS,
    SensorGeometry, SensorGeometryBounds, SensorGeometryError, SensorMaskError, SensorMaskProfile,
    UINT16_SENSOR_BOUNDS,
};
pub use lvdt::{
    LvdtBatch, LvdtChannel, LvdtCodecError, LvdtReplaySample, LvdtSample, decode_lvdt_batch,
    encode_lvdt_batch,
};
pub use piezo::{
    MonotonicPiezoSamples, PiezoBatch, PiezoCodecError, PiezoSample, decode_piezo_batch,
    encode_piezo_batch,
};
pub use pixel_profile::{
    EVK4_HOT_PIXEL_DETECTION_PROFILE, EVK4_HOT_PIXEL_PROFILE, EVK4_PIXEL_MASK_PROFILE,
    EVK4_PIXEL_MASK_WORDS, HotPixelDetectionProfile, HotPixelDetectionProfileError,
    HotPixelProfile, HotPixelProfileError, PixelMaskEncoding, PixelMaskProfile,
    PixelMaskProfileError, PixelMaskSupport,
};
pub use recording::{NativeRecordingConfiguration, NativeRecordingReceipt};

pub const MAX_NATIVE_BATCH_EVENTS: usize = 200_000;
pub const MAX_NATIVE_RECORDING_BYTES: usize = 32 * 1024 * 1024;
