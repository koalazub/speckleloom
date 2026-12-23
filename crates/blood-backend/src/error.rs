use native_preview::{PreviewAccumulatorState, PreviewError};
use native_replay::bench::ReplayBenchError;

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BloodErrorCode {
    InvalidArgument = -1,
    InvalidUtf8 = -2,
    NullPointer = -3,
    Replay = -4,
    Output = -5,
    Preview = -6,
    TruthMismatch = -7,
    SessionNotFound = -8,
    BufferTooSmall = -9,
    ArithmeticOverflow = -10,
    PanicContained = -11,
    Internal = -12,
    AllocationFailed = -13,
}

impl BloodErrorCode {
    pub const fn as_i32(self) -> i32 {
        self as i32
    }
}

#[derive(Debug, thiserror::Error)]
pub enum BloodError {
    #[error("input path pointer is null")]
    NullInputPath,
    #[error("input path is not valid UTF-8: {source}")]
    InvalidInputPathUtf8 {
        #[source]
        source: std::str::Utf8Error,
    },
    #[error("input path is empty")]
    EmptyInputPath,
    #[error("input path does not exist")]
    InputPathMissing,
    #[error("output path pointer is null")]
    NullOutputPath,
    #[error("output path is not valid UTF-8: {source}")]
    InvalidOutputPathUtf8 {
        #[source]
        source: std::str::Utf8Error,
    },
    #[error("output path is empty")]
    EmptyOutputPath,
    #[error("output buffer pointer is null")]
    NullOutputBuffer,
    #[error("output buffer needs {required} bytes, received {available}")]
    OutputBufferTooSmall { required: usize, available: usize },
    #[error("statistics buffer needs {required} entries, received {available}")]
    StatBufferTooSmall { required: usize, available: usize },
    #[error(transparent)]
    Replay(#[from] ReplayBenchError),
    #[error("cannot write replay benchmark output: {source}")]
    ReplayOutput {
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Preview(#[from] PreviewError),
    #[error("Metal preview accumulator is not active: {state:?}")]
    MetalInactive { state: PreviewAccumulatorState },
    #[error("truth fixture expected {expected} pixels, received {actual}")]
    TruthPixelCountMismatch { expected: usize, actual: usize },
    #[error("truth fixture pixel mapping mismatch")]
    TruthPixelMismatch,
    #[error("truth fixture palette conversion mismatch")]
    TruthPaletteMismatch,
    #[error("unsupported truth frame dimensions: {width}x{height}")]
    UnsupportedTruthDimensions { width: u32, height: u32 },
    #[error("truth pixel index {index} is out of range")]
    PixelIndexOutOfRange { index: usize },
    #[error(
        "preview frame dimensions {actual_width}x{actual_height} do not match {expected_width}x{expected_height}"
    )]
    PreviewDimensionsMismatch {
        expected_width: u32,
        expected_height: u32,
        actual_width: u32,
        actual_height: u32,
    },
    #[error("preview frame has {actual} pixels, expected {expected}")]
    PreviewFrameSizeMismatch { expected: usize, actual: usize },
    #[error("preview session {handle} does not exist")]
    SessionNotFound { handle: u64 },
    #[error("preview session registry lock is poisoned")]
    SessionRegistryPoisoned,
    #[error("preview session handle space is exhausted")]
    SessionHandleExhausted,
    #[error("preview session handle {handle} already exists")]
    SessionHandleCollision { handle: u64 },
    #[error("events per frame must be positive")]
    EventsPerFrameZero,
    #[error("events per frame exceeds the native batch limit")]
    EventsPerFrameExceedsBatchLimit,
    #[error("frame interval must be positive")]
    FrameIntervalZero,
    #[error("arithmetic overflow while computing {context}")]
    ArithmeticOverflow { context: &'static str },
    #[error("integer conversion failed while computing {context}: {source}")]
    IntegerConversion {
        context: &'static str,
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("native buffer allocation failed: {source}")]
    AllocationFailed {
        #[source]
        source: std::collections::TryReserveError,
    },
    #[error("native FFI boundary panicked")]
    PanicContained,
}

impl BloodError {
    pub fn code(&self) -> i32 {
        let code = match self {
            Self::NullInputPath | Self::NullOutputPath | Self::NullOutputBuffer => {
                BloodErrorCode::NullPointer
            }
            Self::InvalidInputPathUtf8 { .. } | Self::InvalidOutputPathUtf8 { .. } => {
                BloodErrorCode::InvalidUtf8
            }
            Self::EmptyInputPath
            | Self::EmptyOutputPath
            | Self::EventsPerFrameZero
            | Self::EventsPerFrameExceedsBatchLimit
            | Self::FrameIntervalZero
            | Self::UnsupportedTruthDimensions { .. } => BloodErrorCode::InvalidArgument,
            Self::InputPathMissing | Self::Replay(_) => BloodErrorCode::Replay,
            Self::ReplayOutput { .. } => BloodErrorCode::Output,
            Self::OutputBufferTooSmall { .. } | Self::StatBufferTooSmall { .. } => {
                BloodErrorCode::BufferTooSmall
            }
            Self::Preview(_)
            | Self::MetalInactive { .. }
            | Self::PreviewDimensionsMismatch { .. }
            | Self::PreviewFrameSizeMismatch { .. } => BloodErrorCode::Preview,
            Self::TruthPixelCountMismatch { .. }
            | Self::TruthPixelMismatch
            | Self::TruthPaletteMismatch
            | Self::PixelIndexOutOfRange { .. } => BloodErrorCode::TruthMismatch,
            Self::SessionNotFound { .. } => BloodErrorCode::SessionNotFound,
            Self::ArithmeticOverflow { .. } | Self::IntegerConversion { .. } => {
                BloodErrorCode::ArithmeticOverflow
            }
            Self::AllocationFailed { .. } => BloodErrorCode::AllocationFailed,
            Self::SessionRegistryPoisoned
            | Self::SessionHandleExhausted
            | Self::SessionHandleCollision { .. } => BloodErrorCode::Internal,
            Self::PanicContained => BloodErrorCode::PanicContained,
        };
        code.as_i32()
    }
}

pub(crate) type BloodResult<T> = Result<T, BloodError>;

pub(crate) fn contain_panic<T>(operation: impl FnOnce() -> T) -> Result<T, BloodError> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(operation)) {
        Ok(value) => Ok(value),
        Err(_) => Err(BloodError::PanicContained),
    }
}

pub(crate) fn ffi_status(operation: impl FnOnce() -> BloodResult<()>) -> i32 {
    match contain_panic(operation) {
        Ok(Ok(())) => 0,
        Ok(Err(error)) | Err(error) => error.code(),
    }
}

pub(crate) fn ffi_i64(operation: impl FnOnce() -> BloodResult<i64>) -> i64 {
    match contain_panic(operation) {
        Ok(Ok(value)) => value,
        Ok(Err(error)) | Err(error) => i64::from(error.code()),
    }
}

pub(crate) fn ffi_u64(operation: impl FnOnce() -> BloodResult<u64>) -> u64 {
    match contain_panic(operation) {
        Ok(Ok(value)) => value,
        Ok(Err(_)) | Err(_) => 0,
    }
}
