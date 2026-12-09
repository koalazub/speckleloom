import AppKit
import PropheseeAppKitContract
import Testing
@testable import PropheseeAppKitBridge

@MainActor
final class ForwardedDelegate: NSObject, NSApplicationDelegate {
    var menuActions = 0

    @objc func existingMenuAction() {
        menuActions += 1
    }

    @objc func applicationWillTerminate(_ notification: Notification) {
        menuActions += 10
    }

    @objc func applicationDidFinishLaunching(_ notification: Notification) {
        menuActions += 100
    }

    @objc func applicationShouldHandleReopen(
        _ sender: NSApplication,
        hasVisibleWindows flag: Bool
    ) -> Bool {
        flag
    }

    @objc func handleGPUIMenuItem(_ item: Any?) {
        menuActions += 1000
    }

    @objc func validateMenuItem(_ item: Any?) -> Bool {
        true
    }

    @objc func applicationDockMenu(_ sender: NSApplication) -> NSMenu? {
        nil
    }
}

@MainActor
final class FakeDelegateHost: TerminationDelegateHost {
    var terminationDelegate: (any NSApplicationDelegate)?

    init(delegate: (any NSApplicationDelegate)?) {
        terminationDelegate = delegate
    }
}

@MainActor
final class TerminatingDelegate: NSObject, NSApplicationDelegate {
    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        .terminateCancel
    }
}

@MainActor
final class RecordingResponder: TerminationResponder {
    var replies: [Bool] = []

    func reply(toApplicationShouldTerminate terminal: Bool) {
        replies.append(terminal)
    }
}

@MainActor
final class RecordingScheduler: TerminationWakeScheduling {
    var delays: [UInt64] = []
    var immediateInvocations = 0
    var cancellations = 0

    func scheduleWake(afterMilliseconds delay: UInt64) {
        delays.append(delay)
    }

    func invokeWakeNow() {
        immediateInvocations += 1
    }

    func cancelPendingWake() {
        cancellations += 1
    }
}

@MainActor
private enum DecisionFixture {
    static let cancel: @convention(c) () -> Int32 = { PROPHESEE_APPKIT_TERMINATION_CANCEL }
    static let approve: @convention(c) () -> Int32 = { PROPHESEE_APPKIT_TERMINATION_APPROVE }
    static let deferred: @convention(c) () -> Int32 = { PROPHESEE_APPKIT_TERMINATION_DEFER }
    static let unknown: @convention(c) () -> Int32 = { PROPHESEE_APPKIT_TERMINATION_DEFER + 1 }
}

@MainActor
private func makeBridge(
    forwarded: (any NSApplicationDelegate)?,
    start: @escaping @convention(c) () -> Int32
) throws -> (TerminationBridge, FakeDelegateHost, RecordingResponder, RecordingScheduler) {
    let host = FakeDelegateHost(delegate: forwarded)
    let responder = RecordingResponder()
    let scheduler = RecordingScheduler()
    let bridge = try TerminationBridge.install(
        host: host,
        responder: responder,
        scheduler: scheduler,
        start: start
    )
    return (bridge, host, responder, scheduler)
}

@MainActor
struct TerminationBridgeTests {
    @Test
    func installReplacesTheDelegateAndRetainsTheForwardedDelegate() throws {
        let forwarded = ForwardedDelegate()
        let (bridge, host, _, _) = try makeBridge(
            forwarded: forwarded,
            start: DecisionFixture.deferred
        )
        #expect(host.terminationDelegate === bridge.installedDelegate)
        #expect(host.terminationDelegate !== forwarded)
    }

    @Test
    func installRequiresAnExistingDelegate() {
        let host = FakeDelegateHost(delegate: nil)
        #expect(throws: TerminationInstallationError.missingDelegate) {
            try TerminationBridge.install(
                host: host,
                responder: RecordingResponder(),
                scheduler: RecordingScheduler(),
                start: DecisionFixture.deferred
            )
        }
    }

    @Test
    func installRefusesADelegateThatOwnsTermination() {
        let existing = TerminatingDelegate()
        let host = FakeDelegateHost(delegate: existing)
        #expect(throws: TerminationInstallationError.delegateConflict) {
            try TerminationBridge.install(
                host: host,
                responder: RecordingResponder(),
                scheduler: RecordingScheduler(),
                start: DecisionFixture.deferred
            )
        }
        #expect(host.terminationDelegate === existing)
    }

    @Test
    func startCallbackMapsTheTerminationDecision() throws {
        let cases: [(@convention(c) () -> Int32, NSApplication.TerminateReply)] = [
            (DecisionFixture.cancel, .terminateCancel),
            (DecisionFixture.approve, .terminateNow),
            (DecisionFixture.deferred, .terminateLater),
            (DecisionFixture.unknown, .terminateCancel)
        ]
        for (start, expected) in cases {
            let (bridge, _, _, _) = try makeBridge(
                forwarded: ForwardedDelegate(),
                start: start
            )
            let proxy = try #require(bridge.installedDelegate as? ApplicationTerminationProxy)
            #expect(proxy.applicationShouldTerminate(NSApplication.shared) == expected)
        }
    }

    @Test
    func deferredTerminationAcceptsExactlyOneReply() throws {
        let (bridge, _, responder, _) = try makeBridge(
            forwarded: ForwardedDelegate(),
            start: DecisionFixture.deferred
        )
        let proxy = try #require(bridge.installedDelegate as? ApplicationTerminationProxy)
        #expect(proxy.applicationShouldTerminate(NSApplication.shared) == .terminateLater)
        #expect(bridge.awaitingReply)
        #expect(bridge.reply(terminal: true) == .replied)
        #expect(responder.replies == [true])
        #expect(!bridge.awaitingReply)
        #expect(bridge.reply(terminal: false) == .noDeferredRequest)
        #expect(responder.replies == [true])
    }

    @Test
    func replyBeforeADeferralIsIgnored() throws {
        let (bridge, _, responder, _) = try makeBridge(forwarded: ForwardedDelegate(), start: DecisionFixture.deferred)
        #expect(bridge.reply(terminal: true) == .noDeferredRequest)
        #expect(responder.replies.isEmpty)
    }

    @Test
    func unhandledSelectorsAreNotAdvertisedOrForwarded() throws {
        let forwarded = ForwardedDelegate()
        let (bridge, _, _, _) = try makeBridge(forwarded: forwarded, start: DecisionFixture.deferred)
        let proxy = try #require(bridge.installedDelegate as? ApplicationTerminationProxy)
        let missing = NSSelectorFromString("propheseeUnimplementedSelector")
        #expect(!proxy.responds(to: missing))
        #expect(proxy.forwardingTarget(for: missing) == nil)
    }

    @Test
    func forwardedDelegateSelectorsRemainReachableThroughTheProxy() throws {
        let forwarded = ForwardedDelegate()
        let (bridge, _, _, _) = try makeBridge(forwarded: forwarded, start: DecisionFixture.deferred)
        let proxy = try #require(bridge.installedDelegate as? ApplicationTerminationProxy)
        for name in [
            "existingMenuAction",
            "applicationWillTerminate:",
            "applicationDidFinishLaunching:",
            "applicationShouldHandleReopen:hasVisibleWindows:",
            "handleGPUIMenuItem:",
            "validateMenuItem:",
            "applicationDockMenu:"
        ] {
            let selector = NSSelectorFromString(name)
            #expect(proxy.responds(to: selector))
            #expect((proxy.forwardingTarget(for: selector) as AnyObject?) === forwarded)
        }
        proxy.perform(NSSelectorFromString("existingMenuAction"))
        #expect(forwarded.menuActions == 1)
        proxy.perform(
            NSSelectorFromString("applicationWillTerminate:"),
            with: Notification(name: Notification.Name("PropheseeAppKitBridgeTest"))
        )
        #expect(forwarded.menuActions == 11)
    }

    @Test
    func bridgeRequestsTheWakeDelayFromTheScheduler() throws {
        let (bridge, _, _, scheduler) = try makeBridge(forwarded: ForwardedDelegate(), start: DecisionFixture.deferred)
        bridge.scheduleWake(afterMilliseconds: 9000)
        bridge.scheduleWake(afterMilliseconds: 0)
        bridge.invokeWakeNow()
        #expect(scheduler.delays == [9000, 0])
        #expect(scheduler.immediateInvocations == 1)
    }

    @Test
    func replyCancelsAnyPendingFallbackWake() throws {
        let (bridge, _, responder, scheduler) = try makeBridge(
            forwarded: ForwardedDelegate(),
            start: DecisionFixture.deferred
        )
        let proxy = try #require(bridge.installedDelegate as? ApplicationTerminationProxy)
        #expect(proxy.applicationShouldTerminate(NSApplication.shared) == .terminateLater)
        bridge.scheduleWake(afterMilliseconds: 9000)
        #expect(bridge.reply(terminal: true) == .replied)
        #expect(responder.replies == [true])
        #expect(scheduler.cancellations == 1)
    }
}
