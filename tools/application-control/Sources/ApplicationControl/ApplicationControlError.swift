enum ApplicationControlError: Error, Equatable, CustomStringConvertible {
    case invalidCommandShape
    case invalidIdentifier
    case notRegistered(identifier: String)
    case terminationTimedOut(identifier: String)

    var description: String {
        switch self {
        case .invalidCommandShape:
            "Expected lookup BUNDLE_IDENTIFIER or quit BUNDLE_IDENTIFIER."
        case .invalidIdentifier:
            "The application identifier is invalid."
        case .notRegistered(let identifier):
            "macOS has no registered application for \(identifier)."
        case .terminationTimedOut(let identifier):
            "Timed out waiting for \(identifier) to quit gracefully."
        }
    }
}
