import Foundation
import Testing
@testable import ApplicationControl

@Test
func lookupPreservesTheSuppliedIdentifier() throws {
    #expect(try ApplicationCommand(arguments: ["lookup", "example.sensor-capture"]) == .lookup("example.sensor-capture"))
}

@Test(arguments: [[], ["lookup"], ["lookup", "example.capture", "extra"], ["unknown", "example.capture"]])
func rejectsInvalidCommandShape(arguments: [String]) {
    #expect(throws: ApplicationControlError.self) { try ApplicationCommand(arguments: arguments) }
}

@Test(arguments: ["", " example.capture", "example.capture ", "example. capture", "--help", "example\0capture", "example\ncapture"])
func rejectsInvalidIdentifiersWithoutNormalisingThem(identifier: String) {
    #expect(throws: ApplicationControlError.self) { try ApplicationCommand(arguments: ["lookup", identifier]) }
}

@Test
func quitPreservesPathsContainingSpaces() throws {
    let url = URL(fileURLWithPath: "/Applications/An Example.app")
    #expect(try ApplicationCommand(arguments: ["quit", url.path]) == .quit(url))
}

@Test(arguments: ["relative.app", "/Applications/not-a-bundle", "--force", "/Applications/App\nName.app"])
func rejectsUnsafeQuitTargets(path: String) {
    #expect(throws: ApplicationControlError.self) { try ApplicationCommand(arguments: ["quit", path]) }
}

@Test @MainActor
func missingRegistrationIsAnExplicitFailure() {
    #expect(throws: ApplicationControlError.self) {
        try ApplicationWorkspace().registeredApplication(identifier: "invalid." + UUID().uuidString)
    }
}

@Test @MainActor
func noRunningApplicationsRequiresNoQuitRequest() throws {
    try ApplicationWorkspace().quit(applications: [], timeout: 0)
}

@Test @MainActor
func quitRejectsAnAbsentBundle() {
    #expect(throws: ApplicationControlError.self) {
        try ApplicationWorkspace().quitApplication(at: URL(fileURLWithPath: "/missing-\(UUID().uuidString).app"))
    }
}
