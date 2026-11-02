import Foundation
import Testing

@testable import ApplicationControl

@Test
func lookupPreservesTheSuppliedIdentifier() throws {
    #expect(try ApplicationLookup(arguments: ["lookup", "example.sensor-capture"]).identifier == "example.sensor-capture")
}

@Test(arguments: [[], ["lookup"], ["lookup", "example.capture", "extra"], ["unknown", "example.capture"], ["quit", "/Applications/Example.app"]])
func rejectsInvalidCommandShape(arguments: [String]) {
    #expect(throws: ApplicationControlError.self) { try ApplicationLookup(arguments: arguments) }
}

@Test(arguments: ["", " example.capture", "example.capture ", "example. capture", "--help", "example\0capture", "example\ncapture", "example\tcapture", "example\rcapture"])
func rejectsInvalidIdentifiersWithoutNormalisingThem(identifier: String) {
    #expect(throws: ApplicationControlError.self) { try ApplicationLookup(arguments: ["lookup", identifier]) }
}

@Test @MainActor
func missingRegistrationIsAnExplicitFailure() {
    #expect(throws: ApplicationControlError.self) {
        try ApplicationWorkspace().registeredApplication(identifier: "invalid." + UUID().uuidString)
    }
}
