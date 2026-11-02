import Foundation
import Testing
@testable import PropheseeAppKitBridge

nonisolated(unsafe) private var observedWakes = 0

private final class SchedulerBox: @unchecked Sendable {
    let scheduler: RunLoopTerminationWakeScheduler

    init(_ scheduler: RunLoopTerminationWakeScheduler) {
        self.scheduler = scheduler
    }
}

@MainActor
private func scheduleFromAnotherThread(
    _ scheduler: RunLoopTerminationWakeScheduler,
    afterMilliseconds delay: UInt64
) {
    let box = SchedulerBox(scheduler)
    let thread = Thread {
        RunLoop.main.perform(inModes: [.common, .modalPanel]) {
            MainActor.assumeIsolated {
                box.scheduler.scheduleWake(afterMilliseconds: delay)
            }
        }
    }
    thread.start()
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
    observedWakes = 0
    let scheduler = RunLoopTerminationWakeScheduler(wake: { observedWakes += 1 })
    scheduleFromAnotherThread(scheduler, afterMilliseconds: 0)
    #expect(pump(.modalPanel) { observedWakes > 0 })
    #expect(observedWakes == 1)
}

@MainActor
@Test
func deadlineWakeIsDeliveredWhileTheDefaultModeRuns() {
    observedWakes = 0
    let scheduler = RunLoopTerminationWakeScheduler(wake: { observedWakes += 1 })
    scheduleFromAnotherThread(scheduler, afterMilliseconds: 20)
    #expect(pump(.default) { observedWakes > 0 })
    #expect(observedWakes == 1)
}

@MainActor
@Test
func deadlineWakeIsDeliveredWhileTheModalPanelModeRuns() {
    observedWakes = 0
    let scheduler = RunLoopTerminationWakeScheduler(wake: { observedWakes += 1 })
    scheduleFromAnotherThread(scheduler, afterMilliseconds: 20)
    #expect(pump(.modalPanel) { observedWakes > 0 })
    #expect(observedWakes == 1)
}
