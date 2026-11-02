import AppKit
import Foundation
import PropheseeAppKitContract

struct TerminationCallbacks: Sendable {
    let start: @convention(c) () -> Int32
    let wake: @convention(c) () -> Void
}

@MainActor private var installedBridge: TerminationBridge?
@MainActor private var installedUsbWatcher: UsbWatcher?

@c public func prophesee_appkit_install_termination_bridge(
    _ start: @convention(c) () -> Int32,
    _ wake: @convention(c) () -> Void
) -> Int32 {
    guard Thread.isMainThread else {
        return PROPHESEE_APPKIT_INSTALL_NOT_MAIN_THREAD
    }
    let callbacks = TerminationCallbacks(start: start, wake: wake)
    return MainActor.assumeIsolated {
        if installedBridge != nil {
            return PROPHESEE_APPKIT_INSTALL_ALREADY_INSTALLED
        }
        let application = NSApplication.shared
        let host = ApplicationDelegateHost(application: application)
        let responder = ApplicationTerminationResponder(application: application)
        let scheduler = RunLoopTerminationWakeScheduler(wake: callbacks.wake)
        do {
            installedBridge = try TerminationBridge.install(
                host: host,
                responder: responder,
                scheduler: scheduler,
                start: callbacks.start
            )
            return PROPHESEE_APPKIT_INSTALL_INSTALLED
        } catch TerminationInstallationError.missingDelegate {
            return PROPHESEE_APPKIT_INSTALL_MISSING_DELEGATE
        } catch TerminationInstallationError.delegateConflict {
            return PROPHESEE_APPKIT_INSTALL_DELEGATE_CONFLICT
        } catch {
            return PROPHESEE_APPKIT_INSTALL_UNEXPECTED_FAILURE
        }
    }
}

@c public func prophesee_appkit_reply_termination(_ terminal: Int32) -> Int32 {
    guard Thread.isMainThread else {
        return PROPHESEE_APPKIT_REPLY_NOT_MAIN_THREAD
    }
    return MainActor.assumeIsolated {
        guard let bridge = installedBridge else {
            return PROPHESEE_APPKIT_REPLY_NO_BRIDGE
        }
        return bridge.reply(terminal: terminal != 0)
            ? PROPHESEE_APPKIT_REPLY_REPLIED
            : PROPHESEE_APPKIT_REPLY_NO_DEFERRED_REQUEST
    }
}

@c public func prophesee_appkit_schedule_termination_wake(_ delayMilliseconds: UInt64) -> Int32 {
    if Thread.isMainThread {
        return MainActor.assumeIsolated {
            guard let bridge = installedBridge else {
                return PROPHESEE_APPKIT_WAKE_NO_BRIDGE
            }
            bridge.scheduleWake(afterMilliseconds: delayMilliseconds)
            return PROPHESEE_APPKIT_WAKE_SCHEDULED
        }
    }
    RunLoop.main.perform(inModes: [.common, .modalPanel]) {
        MainActor.assumeIsolated {
            installedBridge?.scheduleWake(afterMilliseconds: delayMilliseconds)
        }
    }
    return PROPHESEE_APPKIT_WAKE_SCHEDULED
}

@c public func prophesee_appkit_install_usb_watcher(
    _ callback: @convention(c) (Int32) -> Void
) -> Int32 {
    guard Thread.isMainThread else {
        return PROPHESEE_APPKIT_USB_INSTALL_NOT_MAIN_THREAD
    }
    let callbacks = UsbWatcherCallbacks(event: callback)
    return MainActor.assumeIsolated {
        guard installedUsbWatcher == nil else {
            return PROPHESEE_APPKIT_USB_INSTALL_ALREADY_INSTALLED
        }
        do {
            installedUsbWatcher = try UsbWatcher(callbacks: callbacks)
            return PROPHESEE_APPKIT_USB_INSTALL_INSTALLED
        } catch UsbWatcherInstallationError.notificationPort {
            return PROPHESEE_APPKIT_USB_INSTALL_NOTIFICATION_PORT_FAILURE
        } catch {
            return PROPHESEE_APPKIT_USB_INSTALL_NOTIFICATION_FAILURE
        }
    }
}

@c public func prophesee_appkit_remove_usb_watcher() -> Int32 {
    guard Thread.isMainThread else {
        return PROPHESEE_APPKIT_USB_REMOVE_NOT_MAIN_THREAD
    }
    return MainActor.assumeIsolated {
        guard let watcher = installedUsbWatcher else {
            return PROPHESEE_APPKIT_USB_REMOVE_NO_WATCHER
        }
        watcher.stop()
        installedUsbWatcher = nil
        return PROPHESEE_APPKIT_USB_REMOVE_REMOVED
    }
}
