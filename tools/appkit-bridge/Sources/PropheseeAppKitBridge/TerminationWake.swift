import Foundation

@MainActor
final class RunLoopTerminationWakeScheduler: TerminationWakeScheduling {
    private let relay: WakeRelay

    init(wake: @escaping @convention(c) () -> Void) {
        relay = WakeRelay(wake: wake)
    }

    func scheduleWake(afterMilliseconds delay: UInt64) {
        if delay == 0 {
            relay.perform(
                #selector(WakeRelay.fire(_:)),
                on: .main,
                with: nil,
                waitUntilDone: false,
                modes: [RunLoop.Mode.common.rawValue, RunLoop.Mode.modalPanel.rawValue]
            )
            return
        }
        let timer = Timer(
            timeInterval: Double(delay) / 1000,
            target: relay,
            selector: #selector(WakeRelay.fire(_:)),
            userInfo: nil,
            repeats: false
        )
        RunLoop.main.add(timer, forMode: .common)
        RunLoop.main.add(timer, forMode: .modalPanel)
    }
}

private final class WakeRelay: NSObject {
    private let wake: @convention(c) () -> Void

    init(wake: @escaping @convention(c) () -> Void) {
        self.wake = wake
    }

    @objc func fire(_ sender: Any?) {
        wake()
    }
}
