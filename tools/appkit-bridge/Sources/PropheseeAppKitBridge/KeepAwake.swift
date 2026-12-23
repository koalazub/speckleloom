import Foundation
import IOKit.pwr_mgt

enum KeepAwakeReason {
    static let maximumUTF8Count = 256

    static func validated(_ raw: String) -> String? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty,
              trimmed.utf8.count <= maximumUTF8Count,
              trimmed.rangeOfCharacter(from: .controlCharacters) == nil else {
            return nil
        }
        return trimmed
    }
}

@MainActor
final class KeepAwakeController {
    private struct HeldAssertion {
        let identifier: IOPMAssertionID
    }

    private var held: HeldAssertion?

    var isHeld: Bool {
        held != nil
    }

    func acquire(reason: String, preventsDisplaySleep: Bool) -> KeepAwakeAcquireStatus {
        guard held == nil else {
            return .alreadyHeld
        }
        guard let validatedReason = KeepAwakeReason.validated(reason) else {
            return .invalidReason
        }
        let assertionType: CFString = preventsDisplaySleep
            ? kIOPMAssertionTypeNoDisplaySleep as CFString
            : kIOPMAssertionTypePreventUserIdleSystemSleep as CFString
        var assertionIdentifier: IOPMAssertionID = 0
        let result = IOPMAssertionCreateWithName(
            assertionType,
            IOPMAssertionLevel(kIOPMAssertionLevelOn),
            validatedReason as CFString,
            &assertionIdentifier
        )
        guard result == kIOReturnSuccess, assertionIdentifier != 0 else {
            return .assertionFailure
        }
        held = HeldAssertion(identifier: assertionIdentifier)
        return .acquired
    }

    func release() -> KeepAwakeReleaseStatus {
        guard let assertion = held else {
            return .notHeld
        }
        let result = IOPMAssertionRelease(assertion.identifier)
        guard result == kIOReturnSuccess else {
            return .releaseFailure
        }
        held = nil
        return .released
    }
}
