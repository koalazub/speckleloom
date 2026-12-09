import Foundation

struct BundleIdentifier: Equatable, Sendable {
    let value: String

    init(validating value: String) throws(ApplicationControlError) {
        guard !value.isEmpty,
              !value.hasPrefix("-"),
              !value.contains("/"),
              value.rangeOfCharacter(from: .controlCharacters) == nil,
              value.rangeOfCharacter(from: .whitespacesAndNewlines) == nil else {
            throw .invalidIdentifier
        }
        self.value = value
    }
}
