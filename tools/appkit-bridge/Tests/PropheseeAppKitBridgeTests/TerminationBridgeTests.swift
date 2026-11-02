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

    func scheduleWake(afterMilliseconds delay: UInt64) {
        delays.append(delay)
    }
}

@MainActor
private enum DecisionFixture {
    static let cancel: @convention(c) () -> Int32 = { PROPHESEE_APPKIT_TERMINATION_CANCEL }
    static let approve: @convention(c) () -> Int32 = { PROPHESEE_APPKIT_TERMINATION_APPROVE }
    static let deferred: @convention(c) () -> Int32 = { PROPHESEE_APPKIT_TERMINATION_DEFER }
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

@MainActor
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

@MainActor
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

@MainActor
@Test
func startCallbackMapsTheTerminationDecision() throws {
    let cases: [(@convention(c) () -> Int32, NSApplication.TerminateReply)] = [
        (DecisionFixture.cancel, .terminateCancel),
        (DecisionFixture.approve, .terminateNow),
        (DecisionFixture.deferred, .terminateLater)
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

@MainActor
@Test
func deferredTerminationAcceptsExactlyOneReply() throws {
    let (bridge, _, responder, _) = try makeBridge(
        forwarded: ForwardedDelegate(),
        start: DecisionFixture.deferred
    )
    let proxy = try #require(bridge.installedDelegate as? ApplicationTerminationProxy)
    #expect(proxy.applicationShouldTerminate(NSApplication.shared) == .terminateLater)
    #expect(bridge.awaitingReply)
    #expect(bridge.reply(terminal: true))
    #expect(responder.replies == [true])
    #expect(!bridge.awaitingReply)
    #expect(!bridge.reply(terminal: false))
    #expect(responder.replies == [true])
}

@MainActor
@Test
func replyBeforeADeferralIsIgnored() throws {
    let (bridge, _, responder, _) = try makeBridge(forwarded: ForwardedDelegate(), start: DecisionFixture.deferred)
    #expect(!bridge.reply(terminal: true))
    #expect(responder.replies.isEmpty)
}

@MainActor
@Test
func unhandledSelectorsAreNotAdvertisedOrForwarded() throws {
    let forwarded = ForwardedDelegate()
    let (bridge, _, _, _) = try makeBridge(forwarded: forwarded, start: DecisionFixture.deferred)
    let proxy = try #require(bridge.installedDelegate as? ApplicationTerminationProxy)
    let missing = NSSelectorFromString("propheseeUnimplementedSelector")
    #expect(!proxy.responds(to: missing))
    #expect(proxy.forwardingTarget(for: missing) == nil)
}

@MainActor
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

@MainActor
@Test
func bridgeRequestsTheWakeDelayFromTheScheduler() throws {
    let (bridge, _, _, scheduler) = try makeBridge(forwarded: ForwardedDelegate(), start: DecisionFixture.deferred)
    bridge.scheduleWake(afterMilliseconds: 9000)
    bridge.scheduleWake(afterMilliseconds: 0)
    #expect(scheduler.delays == [9000, 0])
}
