import AppKit
import Darwin
import Foundation

@MainActor
enum ApplicationWorkspace {
    static func registeredApplication(identifier: BundleIdentifier) throws(ApplicationControlError) -> URL {
        guard let url = NSWorkspace.shared.urlForApplication(withBundleIdentifier: identifier.value),
              url.isFileURL, url.path.hasPrefix("/") else {
            throw .notRegistered(identifier: identifier.value)
        }
        return url
    }

    static func terminateRunningApplications(
        identifier: BundleIdentifier,
        timeoutSeconds: TimeInterval = 10.0
    ) throws(ApplicationControlError) -> Int {
        let running = NSRunningApplication.runningApplications(withBundleIdentifier: identifier.value)
        if running.isEmpty {
            return 0
        }
        for application in running {
            _ = application.terminate()
        }
        let deadline = Date().addingTimeInterval(timeoutSeconds)
        while Date() < deadline {
            let remaining = NSRunningApplication
                .runningApplications(withBundleIdentifier: identifier.value)
                .filter { !$0.isTerminated }
            if remaining.isEmpty {
                return running.count
            }
            RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.05))
        }
        let remaining = NSRunningApplication
            .runningApplications(withBundleIdentifier: identifier.value)
            .filter { !$0.isTerminated }
        if !remaining.isEmpty {
            throw .terminationTimedOut(identifier: identifier.value)
        }
        return running.count
    }

    nonisolated static func waitForProcessExits(pids: [Int32]) -> Int {
        let exited = DispatchSemaphore(value: 0)
        var sources: [DispatchSourceProcess] = []
        for pid in pids {
            if kill(pid, 0) == -1 && errno == ESRCH {
                continue
            }
            let source = DispatchSource.makeProcessSource(identifier: pid, eventMask: .exit)
            source.setEventHandler {
                exited.signal()
            }
            sources.append(source)
            source.resume()
        }
        for _ in sources {
            exited.wait()
        }
        return pids.count
    }
}
