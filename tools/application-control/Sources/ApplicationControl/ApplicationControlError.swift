enum ApplicationControlError: Error, Equatable, CustomStringConvertible, Sendable {
    case invalidCommandShape
    case invalidIdentifier
    case notRegistered(identifier: String)
    case terminationTimedOut(identifier: String)
    case invalidTimeout
    case invalidProcessIdentifier(Int32)
    case processInspectionFailed(pid: Int32, code: Int32)
    case processPermissionDenied(pid: Int32)
    case processWaitTimedOut(pids: [Int32])
    indirect case terminationFailed(identifier: String, cause: ApplicationControlError)

    var description: String {
        switch self {
        case .invalidCommandShape:
            "Expected lookup BUNDLE_IDENTIFIER, quit BUNDLE_IDENTIFIER, or wait-exit PID..."
        case .invalidIdentifier:
            "The application identifier is invalid."
        case .notRegistered(let identifier):
            "macOS has no registered application for \(identifier)."
        case .terminationTimedOut(let identifier):
            "Timed out waiting for \(identifier) to quit gracefully."
        case .invalidTimeout:
            "The wait timeout must be positive and finite."
        case .invalidProcessIdentifier(let pid):
            "The process identifier \(pid) is invalid."
        case .processInspectionFailed(let pid, let code):
            "Could not inspect process \(pid): errno \(code)."
        case .processPermissionDenied(let pid):
            "Insufficient permission to monitor process \(pid)."
        case .processWaitTimedOut(let pids):
            "Timed out waiting for processes to exit: \(pids)."
        case .terminationFailed(let identifier, let cause):
            "Failed to terminate \(identifier): \(cause.description)"
        }
    }
}
