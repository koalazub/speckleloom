import AppKit
import CoreFoundation

@MainActor
final class RunLoopTerminationWakeScheduler: TerminationWakeScheduling {
    private static let wakeModes: [RunLoop.Mode] = [.common, .modalPanel, .eventTracking]
    private let wake: @convention(c) () -> Void
    private var pendingTimer: Timer?

    init(wake: @escaping @convention(c) () -> Void) {
        self.wake = wake
    }

    func scheduleWake(afterMilliseconds delay: UInt64) {
        cancelPendingWake()
        if delay == 0 {
            RunLoop.main.perform(inModes: Self.wakeModes) { [wake] in
                wake()
            }
            CFRunLoopWakeUp(CFRunLoopGetMain())
            return
        }
        let timer = Timer(
            timeInterval: Double(delay) / 1000,
            repeats: false,
            block: { [weak self, wake] _ in
                MainActor.assumeIsolated {
                    self?.pendingTimer = nil
                }
                wake()
            }
        )
        pendingTimer = timer
        for mode in Self.wakeModes {
            RunLoop.main.add(timer, forMode: mode)
        }
        CFRunLoopWakeUp(CFRunLoopGetMain())
    }

    func invokeWakeNow() {
        cancelPendingWake()
        wake()
    }

    func cancelPendingWake() {
        pendingTimer?.invalidate()
        pendingTimer = nil
    }
}
