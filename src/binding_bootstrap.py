import sys
from importlib import import_module
from pathlib import Path
from types import ModuleType

_WIRE_MODULES = (
    "Command",
    "CommandKind",
    "Device",
    "DeviceList",
    "AcquisitionDiagnostics",
    "Diagnostics",
    "Envelope",
    "Payload",
    "PreviewDiagnostics",
    "RecordingDiagnostics",
    "SessionError",
    "SessionFinished",
    "SessionReady",
    "Source",
    "VisualizationDiagnostics",
    "RecordingPhase",
    "VisualizationPhase",
    "Frame",
    "ClipExportMode",
    "ClipExportProgress",
    "ClipExportReceipt",
    "ClipInputIdentity",
    "ReplayAnalysisOutcomeKind",
    "ReplayAnalysisProgressEvent",
    "ReplayAnalysisReady",
    "ReplayAnalysisRequest",
    "ReplayAnalysisResult",
    "ReplayAnalysisSnapshot",
    "ReplayExportCancelRequest",
    "ReplayFilterCounts",
    "ReplayFilterKind",
    "ReplayFilterSpec",
    "ReplayFilterStageCounts",
    "ReplayOperationKind",
    "ReplayTimelineDescriptor",
)


def load_bundled_wire_bindings() -> tuple[ModuleType, ...]:
    generated_root = Path(__file__).with_name("fbgen").resolve()
    if not generated_root.is_dir():
        raise ImportError("bundled FlatBuffers bindings are missing")

    generated_path = str(generated_root)
    if generated_path not in sys.path:
        sys.path.insert(0, generated_path)

    modules = tuple(import_module(f"Capture.Wire.{name}") for name in _WIRE_MODULES)
    for module in modules:
        origin = getattr(module, "__file__", None)
        if origin is None or not Path(origin).resolve().is_relative_to(generated_root):
            raise ImportError(
                f"generated binding escaped bundled directory: {module.__name__}"
            )
    return modules


(
    FbCommand,
    FbCommandKind,
    FbDevice,
    FbDeviceList,
    FbAcquisition,
    FbDiagnostics,
    FbEnvelope,
    FbPayload,
    FbPreview,
    FbRecording,
    FbSessionError,
    FbSessionFinished,
    FbSessionReady,
    FbSource,
    FbVisualization,
    FbRecordingPhase,
    FbVisualizationPhase,
    FbFrame,
    FbClipExportMode,
    FbClipExportProgress,
    FbClipExportReceipt,
    FbClipInputIdentity,
    FbReplayAnalysisOutcomeKind,
    FbReplayAnalysisProgressEvent,
    FbReplayAnalysisReady,
    FbReplayAnalysisRequest,
    FbReplayAnalysisResult,
    FbReplayAnalysisSnapshot,
    FbReplayExportCancelRequest,
    FbReplayFilterCounts,
    FbReplayFilterKind,
    FbReplayFilterSpec,
    FbReplayFilterStageCounts,
    FbReplayOperationKind,
    FbReplayTimelineDescriptor,
) = load_bundled_wire_bindings()
Source = FbSource.Source
