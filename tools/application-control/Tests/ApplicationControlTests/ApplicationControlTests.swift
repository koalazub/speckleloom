import Darwin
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
func processLivenessClassificationHandlesEpermAndEsrch() {
    #expect(ProcessExitPolicy.classify(killResult: 0, errorCode: 0) == .running)
    #expect(ProcessExitPolicy.classify(killResult: -1, errorCode: ESRCH) == .exited)
    #expect(ProcessExitPolicy.classify(killResult: -1, errorCode: EPERM) == .permissionDenied)
    #expect(ProcessExitPolicy.classify(killResult: -1, errorCode: EINVAL) == .inspectionFailed(code: EINVAL))
}

@Test
func timeoutCalculationIsBoundedAndRejectsNonPositiveValues() throws {
    #expect(throws: ApplicationControlError.invalidTimeout) {
        try ProcessExitPolicy.timeoutNanoseconds(0)
    }
    #expect(throws: ApplicationControlError.invalidTimeout) {
        try ProcessExitPolicy.timeoutNanoseconds(-1)
    }
    #expect(throws: ApplicationControlError.invalidTimeout) {
        try ProcessExitPolicy.timeoutNanoseconds(.nan)
    }
    #expect(throws: ApplicationControlError.invalidTimeout) {
        try ProcessExitPolicy.timeoutNanoseconds(.infinity)
    }
    let millisecond = try ProcessExitPolicy.timeoutNanoseconds(0.001)
    #expect(millisecond == 1_000_000)
    let tiny = try ProcessExitPolicy.timeoutNanoseconds(1e-12)
    #expect(tiny == 1)
    let huge = try ProcessExitPolicy.timeoutNanoseconds(1e300)
    #expect(huge == UInt64.max)
    #expect(ProcessExitPolicy.deadline(nowNanoseconds: UInt64.max, timeoutNanoseconds: 1) == UInt64.max)
    #expect(ProcessExitPolicy.deadline(nowNanoseconds: 10, timeoutNanoseconds: 20) == 30)
}

@Test
func waitForProcessExitsReturnsImmediatelyForExitedPid() throws {
    let process = Process()
    process.executableURL = URL(fileURLWithPath: "/usr/bin/true")
    try process.run()
    process.waitUntilExit()
    let count = try ApplicationWorkspace.waitForProcessExits(pids: [process.processIdentifier])
    #expect(count == 1)
}

@Test
func waitForProcessExitsReturnsZeroForEmptyInput() throws {
    let count = try ApplicationWorkspace.waitForProcessExits(pids: [])
    #expect(count == 0)
}

@Test
func waitForProcessExitsBlocksUntilLivePidExits() throws {
    let process = Process()
    process.executableURL = URL(fileURLWithPath: "/bin/sleep")
    process.arguments = ["30"]
    try process.run()
    let pid = process.processIdentifier
    DispatchQueue.global().asyncAfter(deadline: .now() + 0.2) {
        _ = Darwin.kill(pid, SIGTERM)
    }
    let count = try ApplicationWorkspace.waitForProcessExits(pids: [pid])
    process.waitUntilExit()
    #expect(count == 1)
}

@Test
func waitForProcessExitsTimesOutWithTypedError() throws {
    let process = Process()
    process.executableURL = URL(fileURLWithPath: "/bin/sleep")
    process.arguments = ["30"]
    try process.run()
    let pid = process.processIdentifier
    #expect(throws: ApplicationControlError.processWaitTimedOut(pids: [pid])) {
        try ApplicationWorkspace.waitForProcessExits(pids: [pid], timeoutSeconds: 0.05)
    }
    process.terminate()
    process.waitUntilExit()
}

@Test
func waitForProcessExitsRejectsInvalidPid() {
    #expect(throws: ApplicationControlError.invalidProcessIdentifier(0)) {
        try ApplicationWorkspace.waitForProcessExits(pids: [0])
    }
    #expect(throws: ApplicationControlError.invalidTimeout) {
        try ApplicationWorkspace.waitForProcessExits(pids: [1], timeoutSeconds: 0)
    }
}

@Test @MainActor
func terminatingAbsentApplicationReturnsZeroImmediately() throws {
    let identifier = try BundleIdentifier(validating: "invalid." + UUID().uuidString)
    #expect(try ApplicationWorkspace.terminateRunningApplications(identifier: identifier, timeoutSeconds: 0.2) == 0)
    #expect(throws: ApplicationControlError.invalidTimeout) {
        try ApplicationWorkspace.terminateRunningApplications(identifier: identifier, timeoutSeconds: 0)
    }
}

@Test
func waitForProcessExitsHandlesProcessesExitingImmediately() throws {
    for _ in 0..<8 {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/true")
        try process.run()
        let pid = process.processIdentifier
        let count = try ApplicationWorkspace.waitForProcessExits(
            pids: [pid],
            timeoutSeconds: 2.0
        )
        #expect(count == 1)
        process.waitUntilExit()
    }
}

@Test
func waitForProcessExitsReportsPermissionDeniedForProtectedProcess() throws {
    let probe = kill(1, 0)
    let probeError = errno
    #expect(probe == -1 && probeError == EPERM)
    guard probe == -1, probeError == EPERM else {
        return
    }
    #expect(throws: ApplicationControlError.processPermissionDenied(pid: 1)) {
        try ApplicationWorkspace.waitForProcessExits(pids: [1], timeoutSeconds: 0.2)
    }
}

@Test
func terminationFailurePreservesIdentifierAndCause() {
    let error = ApplicationControlError.terminationFailed(
        identifier: "example.sensor-capture",
        cause: .processPermissionDenied(pid: 1)
    )
    #expect(error.description.contains("example.sensor-capture"))
    #expect(error.description.contains("Insufficient permission"))
}
