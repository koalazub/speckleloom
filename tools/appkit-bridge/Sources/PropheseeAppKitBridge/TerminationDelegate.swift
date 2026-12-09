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
    private let forwarded: RuntimeForwardedDelegate
    private let start: @convention(c) () -> Int32
    var onDeferred: (@MainActor () -> Void)?

    init(forwarded: any NSApplicationDelegate, start: @escaping @convention(c) () -> Int32) {
        self.forwarded = RuntimeForwardedDelegate(forwarded)
        self.start = start
        super.init()
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        switch TerminationDecision(reply: start()) ?? .cancel {
        case .cancel:
            return .terminateCancel
        case .approve:
            return .terminateNow
        case .deferred:
            onDeferred?()
            return .terminateLater
        }
    }

    override func responds(to selector: Selector!) -> Bool {
        super.responds(to: selector) || forwarded.responds(to: selector)
    }

    override func forwardingTarget(for selector: Selector!) -> Any? {
        if super.responds(to: selector) || !forwarded.responds(to: selector) {
            return super.forwardingTarget(for: selector)
        }
        return forwarded.target
    }
}
