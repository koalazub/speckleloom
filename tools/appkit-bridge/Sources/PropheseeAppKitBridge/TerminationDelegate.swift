import AppKit

@MainActor
protocol TerminationDelegateHost: AnyObject {
    var terminationDelegate: (any NSApplicationDelegate)? { get set }
}

@MainActor
final class ApplicationDelegateHost: TerminationDelegateHost {
    private let application: NSApplication

    init(application: NSApplication) {
        self.application = application
    }

    var terminationDelegate: (any NSApplicationDelegate)? {
        get {
            application.delegate
        }
        set {
            application.delegate = newValue
        }
    }
}

@MainActor
final class ApplicationTerminationProxy: NSObject, NSApplicationDelegate {
    nonisolated(unsafe) private let forwarded: any NSApplicationDelegate
    nonisolated private let start: @convention(c) () -> Int32
    var deferred: (@MainActor () -> Void)?

    init(forwarded: any NSApplicationDelegate, start: @escaping @convention(c) () -> Int32) {
        self.forwarded = forwarded
        self.start = start
        super.init()
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        switch TerminationDecision(reply: start()) {
        case .cancel:
            return .terminateCancel
        case .approve:
            return .terminateNow
        case .deferred:
            deferred?()
            return .terminateLater
        }
    }

    override func responds(to selector: Selector!) -> Bool {
        super.responds(to: selector) || forwardedResponds(to: selector)
    }

    override func forwardingTarget(for selector: Selector!) -> Any? {
        if super.responds(to: selector) {
            return super.forwardingTarget(for: selector)
        }
        if forwardedResponds(to: selector) {
            return forwarded
        }
        return super.forwardingTarget(for: selector)
    }

    private nonisolated func forwardedResponds(to selector: Selector?) -> Bool {
        guard let selector else {
            return false
        }
        return forwarded.responds(to: selector)
    }
}
