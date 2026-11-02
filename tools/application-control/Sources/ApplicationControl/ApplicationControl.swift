import AppKit
import Darwin
import Foundation

struct ApplicationControlError: Error, CustomStringConvertible {
    let description: String
}

enum ApplicationCommand: Equatable {
    case lookup(String)
    case quit(URL)

    init(arguments: [String]) throws {
        guard arguments.count == 2 else {
            throw ApplicationControlError(description: "Expected lookup BUNDLE_IDENTIFIER or quit APPLICATION_PATH.")
        }
        let value = arguments[1]
        guard !value.isEmpty,
              !value.hasPrefix("-"),
              value.rangeOfCharacter(from: .controlCharacters) == nil else {
            throw ApplicationControlError(description: "The application identifier or path is invalid.")
        }
        switch arguments[0] {
        case "lookup":
            guard value.rangeOfCharacter(from: .whitespacesAndNewlines) == nil else {
                throw ApplicationControlError(description: "A bundle identifier cannot contain whitespace.")
            }
            self = .lookup(value)
        case "quit":
            guard value.hasPrefix("/"), URL(fileURLWithPath: value).pathExtension == "app" else {
                throw ApplicationControlError(description: "Quit requires an absolute application-bundle path.")
            }
            self = .quit(URL(fileURLWithPath: value).standardizedFileURL)
        default:
            throw ApplicationControlError(description: "Expected lookup or quit.")
        }
    }
}

@MainActor
struct ApplicationWorkspace {
    func registeredApplication(identifier: String) throws -> URL {
        guard let url = NSWorkspace.shared.urlForApplication(withBundleIdentifier: identifier),
              url.isFileURL, url.path.hasPrefix("/") else {
            throw ApplicationControlError(description: "macOS has no registered application for \(identifier).")
        }
        return url
    }

    func quitApplication(at url: URL) throws {
        guard Bundle(url: url)?.bundleIdentifier != nil else {
            throw ApplicationControlError(description: "The application bundle is missing or invalid: \(url.path).")
        }
        let target = url.standardizedFileURL.resolvingSymlinksInPath()
        let applications = NSWorkspace.shared.runningApplications.filter {
            $0.bundleURL?.standardizedFileURL.resolvingSymlinksInPath() == target
        }
        try quit(applications: applications)
    }

    func quit(applications: [NSRunningApplication], timeout: TimeInterval = 12) throws {
        let deadline = Date().addingTimeInterval(timeout)
        for application in applications where !application.isTerminated {
            let observation = application.observe(\.isTerminated, options: [.new]) { _, _ in
                CFRunLoopStop(CFRunLoopGetMain())
            }
            defer { observation.invalidate() }
            guard application.terminate() || application.isTerminated else {
                throw ApplicationControlError(description: "The application refused a normal quit request. Installation must stop.")
            }
            while !application.isTerminated {
                let remaining = deadline.timeIntervalSinceNow
                guard remaining > 0 else {
                    throw ApplicationControlError(description: "The application has not finished quitting. No force termination was attempted.")
                }
                let result = CFRunLoopRunInMode(.defaultMode, remaining, true)
                if result == .finished && !application.isTerminated {
                    throw ApplicationControlError(description: "macOS could not observe application termination. Installation must stop.")
                }
            }
        }
    }
}

@main
struct ApplicationControl {
    @MainActor
    static func main() {
        do {
            let command = try ApplicationCommand(arguments: Array(CommandLine.arguments.dropFirst()))
            let workspace = ApplicationWorkspace()
            switch command {
            case .lookup(let identifier):
                print(try workspace.registeredApplication(identifier: identifier).path)
            case .quit(let url):
                try workspace.quitApplication(at: url)
            }
        } catch {
            FileHandle.standardError.write(Data("application-control: \(error)\n".utf8))
            exit(EXIT_FAILURE)
        }
    }
}
