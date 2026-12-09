import AppKit

@MainActor
final class InstalledBridges {
    private var terminationBridge: TerminationBridge?
    private var usbWatcher: UsbWatcher?

    func installTermination(callbacks: TerminationCallbacks) -> TerminationInstallStatus {
        guard terminationBridge == nil else {
            return .alreadyInstalled
        }
        let application = NSApplication.shared
        do {
            terminationBridge = try TerminationBridge.install(
                host: ApplicationDelegateHost(application: application),
                responder: ApplicationTerminationResponder(application: application),
                scheduler: RunLoopTerminationWakeScheduler(wake: callbacks.wake),
                start: callbacks.start
            )
            return .installed
        } catch {
            switch error {
            case .missingDelegate:
                return .missingDelegate
            case .delegateConflict:
                return .delegateConflict
            }
        }
    }

    func replyTermination(terminal: Bool) -> TerminationReplyStatus {
        guard let terminationBridge else {
            return .noBridge
        }
        switch terminationBridge.reply(terminal: terminal) {
        case .replied:
            return .replied
        case .noDeferredRequest:
            return .noDeferredRequest
        }
    }

    func scheduleTerminationWake(afterMilliseconds delay: UInt64) -> TerminationWakeStatus {
        guard let terminationBridge else {
            return .noBridge
        }
        terminationBridge.scheduleWake(afterMilliseconds: delay)
        return .scheduled
    }

    func invokeTerminationWakeNow() -> TerminationWakeStatus {
        guard let terminationBridge else {
            return .noBridge
        }
        terminationBridge.invokeWakeNow()
        return .scheduled
    }

    func installUsbWatcher(callbacks: UsbWatcherCallbacks) -> UsbInstallStatus {
        guard usbWatcher == nil else {
            return .alreadyInstalled
        }
        do {
            usbWatcher = try UsbWatcher(callbacks: callbacks)
            return .installed
        } catch {
            switch error {
            case .notificationPort:
                return .notificationPortFailure
            case .notification:
                return .notificationFailure
            }
        }
    }

    func removeUsbWatcher() -> UsbRemoveStatus {
        guard let usbWatcher else {
            return .noWatcher
        }
        usbWatcher.stop()
        self.usbWatcher = nil
        return .removed
    }
}
