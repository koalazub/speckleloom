import Foundation
import Testing

@testable import ApplicationControl

@Test
func lookupCommandPreservesTheSuppliedIdentifier() throws {
    let identifier = try BundleIdentifier(validating: "example.sensor-capture")
    #expect(try ApplicationCommand(arguments: ["lookup", "example.sensor-capture"]) == .lookup(identifier))
}

@Test
func quitCommandPreservesTheSuppliedIdentifier() throws {
    let identifier = try BundleIdentifier(validating: "example.sensor-capture")
    #expect(try ApplicationCommand(arguments: ["quit", "example.sensor-capture"]) == .quit(identifier))
}

@Test
func waitExitCommandPreservesSuppliedPids() throws {
    #expect(try ApplicationCommand(arguments: ["wait-exit", "42"]) == .waitExit([42]))
    #expect(try ApplicationCommand(arguments: ["wait-exit", "42", "43"]) == .waitExit([42, 43]))
}

@Test(arguments: [[], ["lookup"], ["quit"], ["lookup", "example.capture", "extra"], ["quit", "example.capture", "extra"], ["unknown", "example.capture"], ["wait-exit"], ["wait-exit", "0"], ["wait-exit", "-1"], ["wait-exit", "abc"], ["wait-exit", "1.5"]])
func rejectsInvalidCommandShape(arguments: [String]) {
    #expect(throws: ApplicationControlError.invalidCommandShape) { try ApplicationCommand(arguments: arguments) }
}

@Test
func quitRejectsFilesystemPathsAsIdentifiers() {
    #expect(throws: ApplicationControlError.invalidIdentifier) {
        try ApplicationCommand(arguments: ["quit", "/Applications/Example.app"])
    }
}

@Test(arguments: ["", " example.capture", "example.capture ", "example. capture", "--help", "example\0capture", "example\ncapture", "example\tcapture", "example\rcapture"])
func rejectsInvalidIdentifiersWithoutNormalisingThem(identifier: String) {
    #expect(throws: ApplicationControlError.invalidIdentifier) { try BundleIdentifier(validating: identifier) }
}

@Test @MainActor
func missingRegistrationIsAnExplicitFailure() throws {
    let identifier = try BundleIdentifier(validating: "invalid." + UUID().uuidString)
    #expect(throws: ApplicationControlError.notRegistered(identifier: identifier.value)) {
        try ApplicationWorkspace.registeredApplication(identifier: identifier)
    }
}

@Test
func waitForProcessExitsReturnsImmediatelyForExitedPid() throws {
    let process = Process()
    process.executableURL = URL(fileURLWithPath: "/usr/bin/true")
    try process.run()
    process.waitUntilExit()
    #expect(ApplicationWorkspace.waitForProcessExits(pids: [process.processIdentifier]) == 1)
}

@Test
func waitForProcessExitsBlocksUntilLivePidExits() throws {
    let process = Process()
    process.executableURL = URL(fileURLWithPath: "/bin/sleep")
    process.arguments = ["30"]
    try process.run()
    let pid = process.processIdentifier
    DispatchQueue.global().asyncAfter(deadline: .now() + 0.2) {
        process.terminate()
    }
    #expect(ApplicationWorkspace.waitForProcessExits(pids: [pid]) == 1)
}

@Test @MainActor
func terminatingAbsentApplicationReturnsZeroImmediately() throws {
    let identifier = try BundleIdentifier(validating: "invalid." + UUID().uuidString)
    #expect(try ApplicationWorkspace.terminateRunningApplications(identifier: identifier, timeoutSeconds: 0.2) == 0)
}
