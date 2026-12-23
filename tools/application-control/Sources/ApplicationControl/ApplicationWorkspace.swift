import AppKit
import Darwin
import Foundation
import Synchronization

enum ProcessLiveness: Equatable, Sendable {
    case running
    case exited
    case permissionDenied
    case inspectionFailed(code: Int32)
}

enum ProcessExitPolicy {
    static let defaultTimeoutSeconds: TimeInterval = 10.0

    static func classify(killResult: Int32, errorCode: Int32) -> ProcessLiveness {
        if killResult == 0 {
            return .running
        }
        switch errorCode {
        case ESRCH:
            return .exited
        case EPERM:
            return .permissionDenied
        default:
            return .inspectionFailed(code: errorCode)
        }
    }

    static func timeoutNanoseconds(
        _ timeoutSeconds: TimeInterval
    ) throws(ApplicationControlError) -> UInt64 {
        guard timeoutSeconds.isFinite, timeoutSeconds > 0 else {
            throw .invalidTimeout
        }
        let raw = (timeoutSeconds * 1_000_000_000.0).rounded(.up)
        guard raw.isFinite, raw < Double(UInt64.max) else {
            return UInt64.max
        }
        let nanoseconds = UInt64(raw)
        return nanoseconds > 0 ? nanoseconds : 1
    }

    static func deadline(
        nowNanoseconds: UInt64,
        timeoutNanoseconds: UInt64
    ) -> UInt64 {
        let (deadline, overflow) = nowNanoseconds.addingReportingOverflow(timeoutNanoseconds)
        return overflow ? UInt64.max : deadline
    }
}

private final class ProcessExitLatch: Sendable {
    private struct State: Sendable {
        var completed: Set<Int>
        var signaled: Bool
    }

    private let total: Int
    private let semaphore = DispatchSemaphore(value: 0)
    private let state: Mutex<State>

    init(total: Int) {
        self.total = total
        self.state = Mutex(State(completed: [], signaled: false))
    }

    func complete(_ index: Int) {
        let shouldSignal = state.withLock { state -> Bool in
            guard !state.signaled else {
                return false
            }
            state.completed.insert(index)
            guard state.completed.count == total else {
                return false
            }
            state.signaled = true
            return true
        }
        if shouldSignal {
            semaphore.signal()
        }
    }

    func wait(until deadline: DispatchTime) -> Bool {
        if state.withLock({ $0.completed.count == total }) {
            return true
        }
        let result = semaphore.wait(timeout: deadline)
        switch result {
        case .success:
            return true
        case .timedOut:
            return state.withLock({ $0.completed.count == total })
        }
    }
}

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
        _ = try ProcessExitPolicy.timeoutNanoseconds(timeoutSeconds)
        let running = NSRunningApplication.runningApplications(withBundleIdentifier: identifier.value)
        guard !running.isEmpty else {
            return 0
        }
        let active = running.filter { !$0.isTerminated }
        let pids = active.map(\.processIdentifier).filter { $0 > 0 }
        for application in active {
            _ = application.terminate()
        }
        guard !pids.isEmpty else {
            let remaining = active.filter { !$0.isTerminated }
            guard remaining.isEmpty else {
                throw .terminationTimedOut(identifier: identifier.value)
            }
            return running.count
        }
        do {
            _ = try waitForProcessExits(pids: pids, timeoutSeconds: timeoutSeconds)
        } catch {
            switch error {
            case .processWaitTimedOut:
                throw .terminationTimedOut(identifier: identifier.value)
            default:
                throw .terminationFailed(identifier: identifier.value, cause: error)
            }
        }
        return running.count
    }

    nonisolated static func waitForProcessExits(
        pids: [Int32],
        timeoutSeconds: TimeInterval = ProcessExitPolicy.defaultTimeoutSeconds
    ) throws(ApplicationControlError) -> Int {
        let timeoutNanoseconds = try ProcessExitPolicy.timeoutNanoseconds(timeoutSeconds)
        guard !pids.isEmpty else {
            return 0
        }
        for pid in pids where pid <= 0 {
            throw .invalidProcessIdentifier(pid)
        }
        let latch = ProcessExitLatch(total: pids.count)
        let queue = DispatchQueue(
            label: "dev.prophesee.application-control.process-exit",
            qos: .userInitiated
        )
        var sources: [DispatchSourceProcess] = []
        for (index, pid) in pids.enumerated() {
            let source = DispatchSource.makeProcessSource(
                identifier: pid_t(pid),
                eventMask: .exit,
                queue: queue
            )
            source.setEventHandler {
                latch.complete(index)
            }
            source.resume()
            sources.append(source)
            let killResult = kill(pid, 0)
            let errorCode = errno
            switch ProcessExitPolicy.classify(killResult: killResult, errorCode: errorCode) {
            case .running:
                continue
            case .exited:
                latch.complete(index)
            case .permissionDenied:
                for candidate in sources {
                    candidate.cancel()
                }
                throw .processPermissionDenied(pid: pid)
            case .inspectionFailed(let code):
                for candidate in sources {
                    candidate.cancel()
                }
                throw .processInspectionFailed(pid: pid, code: code)
            }
        }
        let deadlineNanoseconds = ProcessExitPolicy.deadline(
            nowNanoseconds: DispatchTime.now().uptimeNanoseconds,
            timeoutNanoseconds: timeoutNanoseconds
        )
        let completed = latch.wait(
            until: DispatchTime(uptimeNanoseconds: deadlineNanoseconds)
        )
        for source in sources {
            source.cancel()
        }
        if completed {
            return pids.count
        }
        throw .processWaitTimedOut(pids: pids)
    }
}
