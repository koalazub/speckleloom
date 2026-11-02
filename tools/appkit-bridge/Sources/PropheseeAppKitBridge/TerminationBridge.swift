import AppKit

enum TerminationInstallationError: Error, Equatable {
    case delegateConflict
    case missingDelegate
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
}

@MainActor
final class TerminationBridge {
    private let host: TerminationDelegateHost
    private let responder: TerminationResponder
    private let scheduler: TerminationWakeScheduling
    private let proxy: ApplicationTerminationProxy
    private(set) var awaitingReply = false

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
    ) throws -> TerminationBridge {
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
        proxy.deferred = { [weak bridge] in bridge?.awaitingReply = true }
        host.terminationDelegate = proxy
        return bridge
    }

    var installedDelegate: any NSApplicationDelegate {
        proxy
    }

    func scheduleWake(afterMilliseconds delay: UInt64) {
        scheduler.scheduleWake(afterMilliseconds: delay)
    }

    @discardableResult
    func reply(terminal: Bool) -> Bool {
        guard awaitingReply else {
            return false
        }
        awaitingReply = false
        responder.reply(toApplicationShouldTerminate: terminal)
        return true
    }
}
