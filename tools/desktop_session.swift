import AppKit
import ApplicationServices
import CryptoKit
import Darwin
import Foundation

@MainActor
final class DesktopSession {
    let directory: URL
    let application: Process
    private var requestID: UInt64 = 0

    init(appPath: String, evidencePath: String) throws {
        let manager = FileManager.default
        let scratch = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"] ?? "").standardizedFileURL.resolvingSymlinksInPath()
        directory = URL(fileURLWithPath: evidencePath).standardizedFileURL.resolvingSymlinksInPath()
        guard scratch.path != "/", directory.path.hasPrefix(scratch.path + "/"),
              directory.lastPathComponent != "", !manager.fileExists(atPath: directory.appendingPathComponent("owned-app.pid").path) else {
            throw HelperFailure(code: "invalid_test_directory", message: "Use a new evidence directory within the current scratch directory")
        }
        try manager.createDirectory(at: directory, withIntermediateDirectories: true)
        let source = URL(fileURLWithPath: appPath).standardizedFileURL
        let destination = directory.appendingPathComponent("Prophesee Capture.app")
        guard source.pathExtension == "app", manager.fileExists(atPath: source.appendingPathComponent("Contents/MacOS/prophesee-gpui").path),
              !manager.fileExists(atPath: destination.path) else {
            throw HelperFailure(code: "invalid_app", message: "A staged Prophesee Capture app and a fresh destination are required")
        }
        try manager.copyItem(at: source, to: destination)
        let home = directory.appendingPathComponent("home")
        try manager.createDirectory(at: home, withIntermediateDirectories: true)
        let stdout = directory.appendingPathComponent("app.stdout")
        let stderr = directory.appendingPathComponent("app.stderr")
        manager.createFile(atPath: stdout.path, contents: nil)
        manager.createFile(atPath: stderr.path, contents: nil)
        application = Process()
        application.executableURL = destination.appendingPathComponent("Contents/MacOS/prophesee-gpui")
        application.currentDirectoryURL = directory
        application.environment = [
            "HOME": home.path, "PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "LANG": "en_US.UTF-8",
            "TMPDIR": scratch.path + "/", "PROPHESEE_UI_TEST_DIR": directory.path,
            "PROPHESEE_DISABLE_AUTO_PREVIEW": "1"
        ]
        application.standardOutput = try FileHandle(forWritingTo: stdout)
        application.standardError = try FileHandle(forWritingTo: stderr)
        try application.run()
        try Data(String(application.processIdentifier).utf8).write(to: directory.appendingPathComponent("owned-app.pid"), options: .atomic)
    }

    func request(_ arguments: [String: Any]) throws -> [String: Any] {
        guard let action = arguments["action"] as? String,
              ["status", "resize_main", "resize_settings", "open_settings", "close_settings", "replay", "stop_save", "quit"].contains(action) else {
            throw HelperFailure(code: "invalid_test_action", message: "Only software-only production-path test actions are allowed")
        }
        let argument = arguments["argument"] as? String ?? ""
        guard !argument.contains("\t"), !argument.contains("\n"), !argument.contains("\r") else {
            throw HelperFailure(code: "invalid_test_argument", message: "The probe argument must fit one TSV field")
        }
        requestID += 1
        let data = Data("\(requestID)\t\(action)\t\(argument)\n".utf8)
        try data.write(to: directory.appendingPathComponent("request.tsv"), options: .atomic)
        var expected = arguments["expected"] as? [String: String] ?? [:]
        expected["id"] = String(requestID)
        return try awaitState(expected: expected, different: [:], timeout: 12)
    }

    func awaitState(expected: [String: String], different: [String: String], timeout: Double) throws -> [String: Any] {
        guard timeout.isFinite, timeout > 0, timeout <= 60 else {
            throw HelperFailure(code: "invalid_deadline", message: "State deadline must be within 60 seconds")
        }
        let descriptor = open(directory.path, O_EVTONLY)
        guard descriptor >= 0 else { throw HelperFailure(code: "state_watch_failed", message: "Cannot observe the owned evidence directory") }
        defer { close(descriptor) }
        let queue = kqueue()
        guard queue >= 0 else { throw HelperFailure(code: "state_watch_failed", message: "Cannot create native event queue") }
        defer { close(queue) }
        var registration = kevent(ident: UInt(descriptor), filter: Int16(EVFILT_VNODE), flags: UInt16(EV_ADD | EV_ENABLE | EV_CLEAR), fflags: UInt32(NOTE_WRITE | NOTE_RENAME | NOTE_DELETE), data: 0, udata: nil)
        guard kevent(queue, &registration, 1, nil, 0, nil) >= 0 else {
            throw HelperFailure(code: "state_watch_failed", message: "Cannot register evidence notifications")
        }
        let deadline = ContinuousClock.now.advanced(by: .seconds(timeout))
        while true {
            let state = try readState()
            if !state.isEmpty, state["pid"] == String(application.processIdentifier),
               expected.allSatisfy({ state[$0.key] == $0.value }),
               different.allSatisfy({ state[$0.key] != nil && state[$0.key] != $0.value }) {
                guard state["error", default: ""].isEmpty else {
                    throw HelperFailure(code: "app_request_rejected", message: state["error", default: "Request rejected"])
                }
                return ["state": state, "pid": Int(application.processIdentifier), "source": "native_vnode_app_evidence"]
            }
            let remaining = ContinuousClock.now.duration(to: deadline)
            let components = remaining.components
            if remaining <= .zero {
                throw HelperFailure(code: "app_state_timeout", message: "The owned app did not publish the expected state before its deadline. Last state: \(state)")
            }
            var bound = timespec(tv_sec: Int(components.seconds), tv_nsec: Int(components.attoseconds / 1_000_000_000))
            var event = kevent()
            let count = kevent(queue, nil, 0, &event, 1, &bound)
            guard count >= 0 else {
                if errno == EINTR { continue }
                throw HelperFailure(code: "state_watch_failed", message: "Native evidence notification failed")
            }
        }
    }

    func closeApplication() throws -> [String: Any] {
        if !application.isRunning {
            return ["pid": Int(application.processIdentifier), "exited": true, "exit_code": application.terminationStatus]
        }
        let queue = kqueue()
        guard queue >= 0 else { throw HelperFailure(code: "exit_watch_failed", message: "Cannot create native exit observer") }
        defer { close(queue) }
        var registration = kevent(ident: UInt(application.processIdentifier), filter: Int16(EVFILT_PROC), flags: UInt16(EV_ADD | EV_ENABLE | EV_ONESHOT), fflags: UInt32(NOTE_EXIT), data: 0, udata: nil)
        guard kevent(queue, &registration, 1, nil, 0, nil) >= 0 else {
            throw HelperFailure(code: "exit_watch_failed", message: "Cannot observe the owned application's exit")
        }
        _ = try request(["action": "quit"])
        var bound = timespec(tv_sec: 12, tv_nsec: 0)
        var event = kevent()
        guard kevent(queue, nil, 0, &event, 1, &bound) == 1 else {
            throw HelperFailure(code: "app_exit_timeout", message: "Owned app did not exit after graceful quit")
        }
        application.waitUntilExit()
        return ["pid": Int(application.processIdentifier), "exited": true, "exit_code": application.terminationStatus]
    }

    private func readState() throws -> [String: String] {
        let path = directory.appendingPathComponent("evidence.txt")
        guard FileManager.default.fileExists(atPath: path.path) else { return [:] }
        let data = try Data(contentsOf: path)
        guard data.count <= 131_072, let text = String(data: data, encoding: .utf8) else {
            throw HelperFailure(code: "invalid_state_evidence", message: "App state evidence exceeded its bounds or encoding contract")
        }
        var state: [String: String] = [:]
        for line in text.split(separator: "\n") {
            let fields = line.split(separator: "=", maxSplits: 1, omittingEmptySubsequences: false)
            guard fields.count == 2 else { continue }
            state[String(fields[0])] = String(fields[1])
        }
        return state
    }
}

@MainActor
enum NativeFileChannel {
    static func serve(_ service: NativeUIService, directory: String) async throws {
        let root = try scratchDirectory(directory)
        let readyPath = root.appendingPathComponent("ready.json")
        guard !FileManager.default.fileExists(atPath: readyPath.path) else {
            throw HelperFailure(code: "session_exists", message: "Use a new native file-session directory")
        }
        let events = try NativeDirectoryEvents(root)
        let preflight = try await service.handle("preflight", [:])
        let executable = Bundle.main.executableURL ?? URL(fileURLWithPath: CommandLine.arguments[0])
        let executableHash = SHA256.hash(data: try Data(contentsOf: executable)).map { String(format: "%02x", $0) }.joined()
        let ready: [String: Any] = ["pid": Int(ProcessInfo.processInfo.processIdentifier), "protocol_version": 1, "preflight": preflight, "directory": root.path, "started_at": ISO8601DateFormatter().string(from: Date()), "executable_sha256": executableHash]
        try JSONSerialization.data(withJSONObject: ready, options: [.sortedKeys]).write(to: readyPath, options: .atomic)
        var exitReason = "unexpected_return"
        defer {
            let finished: [String: Any] = ["pid": Int(ProcessInfo.processInfo.processIdentifier), "reason": exitReason]
            if let data = try? JSONSerialization.data(withJSONObject: finished, options: [.sortedKeys]) {
                try? data.write(to: root.appendingPathComponent("finished.json"), options: .atomic)
            }
        }
        guard preflight["status"] as? String == "ready" else {
            throw HelperFailure(code: "preflight_blocked", message: "The file-session host did not pass native permission checks")
        }
        var lastIdentifier = ""
        while true {
            let path = root.appendingPathComponent("request.json")
            if let data = try? Data(contentsOf: path), data.count <= 65_536,
               let value = try JSONSerialization.jsonObject(with: data) as? [String: Any],
               let identifier = value["id"] as? String,
               identifier.range(of: "^[A-Za-z0-9_-]{1,64}$", options: .regularExpression) != nil,
               identifier != lastIdentifier,
               let action = value["action"] as? String,
               let arguments = value["arguments"] as? [String: Any] {
                lastIdentifier = identifier
                let response: [String: Any]
                do {
                    response = ["id": identifier, "ok": true, "result": try await service.handle(action, arguments)]
                } catch let failure as HelperFailure {
                    response = ["id": identifier, "ok": false, "error": ["code": failure.code, "message": failure.message]]
                } catch {
                    response = ["id": identifier, "ok": false, "error": ["code": "native_error", "message": String(describing: error)]]
                }
                try JSONSerialization.data(withJSONObject: response, options: [.sortedKeys]).write(to: root.appendingPathComponent("reply-\(identifier).json"), options: .atomic)
                if action == "shutdown" {
                    exitReason = "requested_shutdown"
                    return
                }
            }
            try events.wait(timeout: nil)
        }
    }

    static func recordFailure(directory: String, error: Error) {
        guard let root = try? scratchDirectory(directory),
              let data = try? JSONSerialization.data(withJSONObject: ["error": String(describing: error), "pid": Int(ProcessInfo.processInfo.processIdentifier)], options: [.sortedKeys]) else { return }
        try? data.write(to: root.appendingPathComponent("failure.json"), options: .atomic)
    }

    static func request(directory: String, input: String) throws -> Int32 {
        let root = try scratchDirectory(directory)
        let data = try Data(contentsOf: URL(fileURLWithPath: input))
        guard data.count <= 65_536,
              let value = try JSONSerialization.jsonObject(with: data) as? [String: Any],
              let identifier = value["id"] as? String,
              identifier.range(of: "^[A-Za-z0-9_-]{1,64}$", options: .regularExpression) != nil else {
            throw HelperFailure(code: "invalid_request", message: "Expected a bounded JSON request with a unique safe identifier")
        }
        let responsePath = root.appendingPathComponent("reply-\(identifier).json")
        guard !FileManager.default.fileExists(atPath: responsePath.path) else {
            throw HelperFailure(code: "request_already_completed", message: "Use a unique request id rather than accepting an old reply")
        }
        let events = try NativeDirectoryEvents(root)
        let readyData = try Data(contentsOf: root.appendingPathComponent("ready.json"))
        guard let ready = try JSONSerialization.jsonObject(with: readyData) as? [String: Any],
              let pid = ready["pid"] as? Int32, pid > 0 else {
            throw HelperFailure(code: "server_not_ready", message: "A current native session readiness receipt is required")
        }
        try events.watchProcess(pid)
        try data.write(to: root.appendingPathComponent("request.json"), options: .atomic)
        let deadline = ContinuousClock.now.advanced(by: .seconds(30))
        while true {
            if let response = try? Data(contentsOf: responsePath), response.count <= 262_144,
               let object = try JSONSerialization.jsonObject(with: response) as? [String: Any], object["id"] as? String == identifier {
                FileHandle.standardOutput.write(response)
                FileHandle.standardOutput.write(Data([10]))
                return object["ok"] as? Bool == true ? 0 : 2
            }
            try events.wait(timeout: ContinuousClock.now.duration(to: deadline))
        }
    }

    private static func scratchDirectory(_ path: String) throws -> URL {
        guard let scratchPath = ProcessInfo.processInfo.environment["TMPDIR"] else {
            throw HelperFailure(code: "scratch_unavailable", message: "TMPDIR must identify the current task scratch directory")
        }
        let scratch = URL(fileURLWithPath: scratchPath).standardizedFileURL.resolvingSymlinksInPath()
        let result = URL(fileURLWithPath: path).standardizedFileURL.resolvingSymlinksInPath()
        guard result.path.hasPrefix(scratch.path + "/") else {
            throw HelperFailure(code: "invalid_channel", message: "Native request channels must remain within task scratch")
        }
        try FileManager.default.createDirectory(at: result, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        return result
    }
}

@MainActor
final class ConsoleUnlockObserver {
    func wait() {
        let signal = ConsoleUnlockSignal(runLoop: CFRunLoopGetCurrent())
        let observation = DistributedNotificationCenter.default().addObserver(
            forName: Notification.Name("com.apple.screenIsUnlocked"),
            object: nil,
            queue: .main
        ) { _ in signal.receiveUnlock() }
        defer { DistributedNotificationCenter.default().removeObserver(observation) }
        while !ConsoleUnlockSignal.isUnlocked() { CFRunLoopRun() }
    }
}

private final class ConsoleUnlockSignal: @unchecked Sendable {
    private let runLoop: CFRunLoop

    init(runLoop: CFRunLoop) { self.runLoop = runLoop }

    func receiveUnlock() {
        if Self.isUnlocked() { CFRunLoopStop(runLoop) }
    }

    static func isUnlocked() -> Bool {
        guard let session = CGSessionCopyCurrentDictionary() as? [String: Any] else { return false }
        return (session["CGSSessionScreenIsLocked"] as? NSNumber)?.boolValue != true
            && (session[kCGSessionOnConsoleKey as String] as? NSNumber)?.boolValue == true
            && (session[kCGSessionLoginDoneKey as String] as? NSNumber)?.boolValue == true
    }
}

private final class NativeDirectoryEvents {
    private let descriptor: Int32
    private let queue: Int32

    init(_ directory: URL) throws {
        descriptor = open(directory.path, O_EVTONLY)
        queue = kqueue()
        guard descriptor >= 0, queue >= 0 else {
            if descriptor >= 0 { close(descriptor) }
            if queue >= 0 { close(queue) }
            throw HelperFailure(code: "channel_watch_failed", message: "Cannot create native directory observer")
        }
        var registration = kevent(ident: UInt(descriptor), filter: Int16(EVFILT_VNODE), flags: UInt16(EV_ADD | EV_ENABLE | EV_CLEAR), fflags: UInt32(NOTE_WRITE | NOTE_RENAME | NOTE_DELETE), data: 0, udata: nil)
        guard kevent(queue, &registration, 1, nil, 0, nil) >= 0 else {
            close(descriptor)
            close(queue)
            throw HelperFailure(code: "channel_watch_failed", message: "Cannot register native directory observer")
        }
    }

    deinit {
        close(descriptor)
        close(queue)
    }

    func watchProcess(_ pid: pid_t) throws {
        var registration = kevent(ident: UInt(pid), filter: Int16(EVFILT_PROC), flags: UInt16(EV_ADD | EV_ENABLE | EV_ONESHOT), fflags: UInt32(NOTE_EXIT), data: 0, udata: nil)
        guard kevent(queue, &registration, 1, nil, 0, nil) >= 0 else {
            throw HelperFailure(code: "server_exited", message: "The native session in the readiness receipt is no longer running")
        }
    }

    func wait(timeout: Duration?) throws {
        var event = kevent()
        let count: Int32
        if let timeout {
            guard timeout > .zero else { throw HelperFailure(code: "channel_timeout", message: "Native response deadline expired") }
            let components = timeout.components
            var bound = timespec(tv_sec: Int(components.seconds), tv_nsec: Int(components.attoseconds / 1_000_000_000))
            count = kevent(queue, nil, 0, &event, 1, &bound)
        } else {
            count = kevent(queue, nil, 0, &event, 1, nil)
        }
        if count < 0 && errno == EINTR { return }
        guard count > 0 else {
            throw HelperFailure(code: "channel_timeout", message: "Native response notification did not arrive")
        }
        if event.filter == Int16(EVFILT_PROC) {
            throw HelperFailure(code: "server_exited", message: "The native file-session process exited before its response")
        }
    }
}
