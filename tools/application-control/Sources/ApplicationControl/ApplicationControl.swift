import AppKit
import Darwin
import Foundation

struct ApplicationControlError: Error, CustomStringConvertible {
    let description: String
}

struct ApplicationLookup: Equatable {
    let identifier: String

    init(arguments: [String]) throws(ApplicationControlError) {
        guard arguments.count == 2, arguments[0] == "lookup" else {
            throw ApplicationControlError(description: "Expected lookup BUNDLE_IDENTIFIER.")
        }
        let value = arguments[1]
        guard !value.isEmpty,
              !value.hasPrefix("-"),
              value.rangeOfCharacter(from: .controlCharacters) == nil,
              value.rangeOfCharacter(from: .whitespacesAndNewlines) == nil else {
            throw ApplicationControlError(description: "The application identifier is invalid.")
        }
        identifier = value
    }
}

@MainActor
struct ApplicationWorkspace {
    func registeredApplication(identifier: String) throws(ApplicationControlError) -> URL {
        guard let url = NSWorkspace.shared.urlForApplication(withBundleIdentifier: identifier),
              url.isFileURL, url.path.hasPrefix("/") else {
            throw ApplicationControlError(description: "macOS has no registered application for \(identifier).")
        }
        return url
    }
}

@main
struct ApplicationControl {
    @MainActor
    static func main() {
        do {
            let lookup = try ApplicationLookup(arguments: Array(CommandLine.arguments.dropFirst()))
            let workspace = ApplicationWorkspace()
            print(try workspace.registeredApplication(identifier: lookup.identifier).path)
        } catch {
            FileHandle.standardError.write(Data("application-control: \(error)\n".utf8))
            exit(EXIT_FAILURE)
        }
    }
}
