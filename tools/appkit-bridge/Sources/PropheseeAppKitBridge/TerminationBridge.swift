import AppKit

enum TerminationInstallationError: Error, Equatable {
    case delegateConflict
    case missingDelegate
}

enum TerminationReplyOutcome: Equatable {
    case replied
    case noDeferredRequest
}

enum TerminationBridgeState: Equatable {
    case idle
    case awaitingReply
}

struct TerminationCallbacks: Sendable {
    let start: @convention(c) () -> Int32
    let wake: @convention(c) () -> Void
}

@MainActor
protocol TerminationResponder: AnyObject {
    func reply(toApplicationShouldTerminate terminal: Bool)
}

@MainActor
final class ApplicationTerminationResponder: TerminationResponder {
    private let application: NSApplication

    init(application: NSApplication) {
        self.application = application
    }

    func reply(toApplicationShouldTerminate terminal: Bool) {
        application.reply(toApplicationShouldTerminate: terminal)
    }
}

@MainActor
protocol TerminationWakeScheduling: AnyObject {
    func scheduleWake(afterMilliseconds delay: UInt64)
    func invokeWakeNow()
    func cancelPendingWake()
}

@MainActor
final class TerminationBridge {
    private let host: TerminationDelegateHost
    private let responder: TerminationResponder
    private let scheduler: TerminationWakeScheduling
    private let proxy: ApplicationTerminationProxy
    private(set) var state: TerminationBridgeState = .idle

    private init(
        host: TerminationDelegateHost,
        responder: TerminationResponder,
        scheduler: TerminationWakeScheduling,
        proxy: ApplicationTerminationProxy
    ) {
        self.host = host
        self.responder = responder
        self.scheduler = scheduler
        self.proxy = proxy
    }

    static func install(
        host: TerminationDelegateHost,
        responder: TerminationResponder,
        scheduler: TerminationWakeScheduling,
        start: @escaping @convention(c) () -> Int32
    ) throws(TerminationInstallationError) -> TerminationBridge {
        guard let forwarded = host.terminationDelegate else {
            throw TerminationInstallationError.missingDelegate
        }
        let shouldTerminate = NSSelectorFromString("applicationShouldTerminate:")
        if forwarded.responds(to: shouldTerminate) {
            throw TerminationInstallationError.delegateConflict
        }
        let proxy = ApplicationTerminationProxy(forwarded: forwarded, start: start)
        let bridge = TerminationBridge(
            host: host,
            responder: responder,
            scheduler: scheduler,
            proxy: proxy
        )
        proxy.onDeferred = { [weak bridge] in bridge?.noteDeferred() }
        host.terminationDelegate = proxy
        return bridge
    }

    var installedDelegate: any NSApplicationDelegate {
        proxy
    }

    var awaitingReply: Bool {
        state == .awaitingReply
    }

    func noteDeferred() {
        state = .awaitingReply
    }

    func scheduleWake(afterMilliseconds delay: UInt64) {
        scheduler.scheduleWake(afterMilliseconds: delay)
    }

    func invokeWakeNow() {
        scheduler.invokeWakeNow()
    }

    func reply(terminal: Bool) -> TerminationReplyOutcome {
        guard state == .awaitingReply else {
            return .noDeferredRequest
        }
        state = .idle
        scheduler.cancelPendingWake()
        responder.reply(toApplicationShouldTerminate: terminal)
        return .replied
    }
}
