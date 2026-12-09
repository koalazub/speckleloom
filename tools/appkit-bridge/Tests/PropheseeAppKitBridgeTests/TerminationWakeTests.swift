import Foundation
import Synchronization
import Testing
@testable import PropheseeAppKitBridge

private enum WakeObservation {
    static let count = Mutex<Int>(0)

    static func reset() {
        count.withLock { $0 = 0 }
    }

    static var value: Int {
        count.withLock { $0 }
    }
}

@MainActor
private func pump(_ mode: RunLoop.Mode, until condition: () -> Bool) -> Bool {
    let deadline = Date().addingTimeInterval(3)
    while !condition() && Date() < deadline {
        RunLoop.current.run(mode: mode, before: Date().addingTimeInterval(0.02))
    }
    return condition()
}

@MainActor
@Test
func immediateWakeIsDeliveredWhileTheModalPanelModeRuns() {
    WakeObservation.reset()
    let scheduler = RunLoopTerminationWakeScheduler(wake: { WakeObservation.count.withLock { $0 += 1 } })
    scheduler.scheduleWake(afterMilliseconds: 0)
    #expect(pump(.modalPanel) { WakeObservation.value > 0 })
    #expect(WakeObservation.value == 1)
}

@MainActor
@Test
func deadlineWakeIsDeliveredWhileTheDefaultModeRuns() {
    WakeObservation.reset()
    let scheduler = RunLoopTerminationWakeScheduler(wake: { WakeObservation.count.withLock { $0 += 1 } })
    scheduler.scheduleWake(afterMilliseconds: 20)
    #expect(pump(.default) { WakeObservation.value > 0 })
    #expect(WakeObservation.value == 1)
}

@MainActor
@Test
func deadlineWakeIsDeliveredWhileTheModalPanelModeRuns() {
    WakeObservation.reset()
    let scheduler = RunLoopTerminationWakeScheduler(wake: { WakeObservation.count.withLock { $0 += 1 } })
    scheduler.scheduleWake(afterMilliseconds: 20)
    #expect(pump(.modalPanel) { WakeObservation.value > 0 })
    #expect(WakeObservation.value == 1)
}
