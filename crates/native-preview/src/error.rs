use std::fmt::{self, Display, Formatter};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewAllocation {
    ColumnMapping,
    RowMapping,
    OnHistogram,
    OffHistogram,
    FramePixels,
}

impl Display for PreviewAllocation {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::ColumnMapping => formatter.write_str("cannot reserve preview column mapping"),
            Self::RowMapping => formatter.write_str("cannot reserve preview row mapping"),
            Self::OnHistogram => formatter.write_str("cannot reserve ON preview histogram"),
            Self::OffHistogram => formatter.write_str("cannot reserve OFF preview histogram"),
            Self::FramePixels => formatter.write_str("cannot reserve preview frame pixels"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MetalError {
    Unavailable { detail: String },
    MappingLengthMismatch,
    InvalidLayout,
    CellCountOverflow,
    CellCountOutOfRange,
    BucketCountOutOfRange,
    HistogramSizeOverflow,
    HistogramByteSizeOverflow,
    EventBufferSizeOverflow,
    ColumnMappingSizeOverflow,
    RowMappingSizeOverflow,
    BufferByteSizeOverflow,
    MemoryLimitExceeded,
    AllocationFailed,
    AllocationUndersized,
    BufferAlignmentInvalid,
    BufferNotCpuAccessible,
    ClearFailed,
    EventBatchTooLarge,
    EventIndexOutOfRange,
    ParametersOutOfRange,
    AccumulationFailed { status: String },
    FrameSizeMismatch,
    FrameReductionFailed { status: String },
    CountStagingAllocationFailed,
    CountReadbackFailed,
    ContextCachePoisoned,
}

impl Display for MetalError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable { detail } => formatter.write_str(detail),
            Self::MappingLengthMismatch => {
                formatter.write_str("Metal preview coordinate mapping does not match the sensor")
            }
            Self::InvalidLayout => formatter.write_str("Metal preview buffer layout is invalid"),
            Self::CellCountOverflow => formatter.write_str("Metal preview cell count overflow"),
            Self::CellCountOutOfRange => {
                formatter.write_str("Metal preview cell count exceeds the scalar range")
            }
            Self::BucketCountOutOfRange => {
                formatter.write_str("Metal preview bucket count exceeds the scalar range")
            }
            Self::HistogramSizeOverflow => {
                formatter.write_str("Metal preview histogram size overflow")
            }
            Self::HistogramByteSizeOverflow => {
                formatter.write_str("Metal preview histogram byte size overflow")
            }
            Self::EventBufferSizeOverflow => {
                formatter.write_str("Metal preview event buffer size overflow")
            }
            Self::ColumnMappingSizeOverflow => {
                formatter.write_str("Metal preview column mapping size overflow")
            }
            Self::RowMappingSizeOverflow => {
                formatter.write_str("Metal preview row mapping size overflow")
            }
            Self::BufferByteSizeOverflow => {
                formatter.write_str("Metal preview buffer byte size overflow")
            }
            Self::MemoryLimitExceeded => {
                formatter.write_str("Metal preview buffers exceed the memory limit")
            }
            Self::AllocationFailed => formatter.write_str("Metal preview buffer allocation failed"),
            Self::AllocationUndersized => {
                formatter.write_str("Metal preview buffer allocation is undersized")
            }
            Self::BufferAlignmentInvalid => formatter
                .write_str("Metal preview buffer alignment does not match the element layout"),
            Self::BufferNotCpuAccessible => {
                formatter.write_str("Metal preview buffer is not shared with the CPU")
            }
            Self::ClearFailed => {
                formatter.write_str("Metal preview histograms could not be cleared")
            }
            Self::EventBatchTooLarge => {
                formatter.write_str("event batch exceeds the Metal preview limit")
            }
            Self::EventIndexOutOfRange => {
                formatter.write_str("Metal preview event index exceeds the event buffer")
            }
            Self::ParametersOutOfRange => {
                formatter.write_str("Metal preview parameters exceed the buffer layout")
            }
            Self::AccumulationFailed { status } => {
                write!(formatter, "Metal preview accumulation failed: {status}")
            }
            Self::FrameSizeMismatch => {
                formatter.write_str("Metal preview frame size does not match the accumulator")
            }
            Self::FrameReductionFailed { status } => {
                write!(formatter, "Metal preview frame reduction failed: {status}")
            }
            Self::CountStagingAllocationFailed => {
                formatter.write_str("Metal preview count staging allocation failed")
            }
            Self::CountReadbackFailed => formatter.write_str("Metal preview count readback failed"),
            Self::ContextCachePoisoned => {
                formatter.write_str("Metal preview context cache lock was poisoned")
            }
        }
    }
}

impl std::error::Error for MetalError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewError {
    AccumulationOutOfRange {
        accumulation_ms: u32,
    },
    MemoryLimitOutOfRange {
        limit_bytes: usize,
    },
    SensorDimensionsNotPositive,
    SensorDimensionsOutOfRange,
    SensorPixelLimitExceeded,
    PreviewEdgeNotPositive,
    PreviewEdgeOutOfRange {
        edge: u32,
        max_edge_px: u32,
    },
    PreviewMemoryFitExceeded,
    AllocationFailed {
        resource: PreviewAllocation,
        detail: String,
    },
    CoordinateMappingOutOfRange,
    DimensionOverflow,
    HistogramSizeOverflow,
    HistogramByteSizeOverflow,
    CpuFallbackMemoryExceeded,
    BatchTooLarge,
    SensorClockRegressed,
    EventCoordinateOutOfRange,
    EventTimestampRegressed,
    EventTimestampExceedsBatchClock,
    NoBatch,
    FrameSequenceExhausted,
    FrameMemoryExceeded,
    BucketCountChanged,
    FrameContract(native_acquisition::PreviewFailure),
    Metal(MetalError),
}

impl Display for PreviewError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::AccumulationOutOfRange { .. } => {
                formatter.write_str("accumulation-ms must be between 1 and 10000")
            }
            Self::MemoryLimitOutOfRange { .. } => {
                formatter.write_str("preview memory limit is outside the process bound")
            }
            Self::SensorDimensionsNotPositive => {
                formatter.write_str("sensor dimensions must be positive")
            }
            Self::SensorDimensionsOutOfRange => {
                formatter.write_str("sensor dimensions exceed the event coordinate range")
            }
            Self::SensorPixelLimitExceeded => {
                formatter.write_str("sensor dimensions exceed the preview safety limit")
            }
            Self::PreviewEdgeNotPositive => {
                formatter.write_str("preview longest edge must be positive")
            }
            Self::PreviewEdgeOutOfRange { edge, max_edge_px } => write!(
                formatter,
                "preview longest edge {edge} exceeds the {max_edge_px}-pixel maximum"
            ),
            Self::PreviewMemoryFitExceeded => {
                formatter.write_str("preview buffers cannot fit the memory limit")
            }
            Self::AllocationFailed { resource, detail } => {
                write!(formatter, "{resource}: {detail}")
            }
            Self::CoordinateMappingOutOfRange => {
                formatter.write_str("preview coordinate mapping exceeds the scalar range")
            }
            Self::DimensionOverflow => {
                formatter.write_str("preview dimensions overflow addressable memory")
            }
            Self::HistogramSizeOverflow => formatter.write_str("preview histogram size overflow"),
            Self::HistogramByteSizeOverflow => {
                formatter.write_str("preview histogram byte size overflow")
            }
            Self::CpuFallbackMemoryExceeded => {
                formatter.write_str("preview CPU fallback exceeds the memory limit")
            }
            Self::BatchTooLarge => {
                formatter.write_str("event batch exceeds the native preview limit")
            }
            Self::SensorClockRegressed => {
                formatter.write_str("sensor clock regressed; reset the preview before reuse")
            }
            Self::EventCoordinateOutOfRange => {
                formatter.write_str("event coordinates are outside sensor geometry")
            }
            Self::EventTimestampRegressed => {
                formatter.write_str("event timestamps regressed; reset the preview before reuse")
            }
            Self::EventTimestampExceedsBatchClock => {
                formatter.write_str("event timestamp exceeds the batch sensor clock")
            }
            Self::NoBatch => formatter.write_str("preview has not received a native batch"),
            Self::FrameSequenceExhausted => formatter.write_str("preview frame sequence exhausted"),
            Self::FrameMemoryExceeded => {
                formatter.write_str("preview frame exceeds the memory limit")
            }
            Self::BucketCountChanged => {
                formatter.write_str("preview bucket count changed unexpectedly")
            }
            Self::FrameContract(failure) => Display::fmt(failure, formatter),
            Self::Metal(error) => Display::fmt(error, formatter),
        }
    }
}

impl std::error::Error for PreviewError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::FrameContract(failure) => Some(failure),
            Self::Metal(error) => Some(error),
            _ => None,
        }
    }
}

impl From<MetalError> for PreviewError {
    fn from(error: MetalError) -> Self {
        Self::Metal(error)
    }
}

impl From<PreviewError> for String {
    fn from(error: PreviewError) -> Self {
        error.to_string()
    }
}
