import AppKit
import CoreFoundation

@MainActor private var installedBridges = InstalledBridges()

@c public func prophesee_appkit_install_termination_bridge(
    _ start: @convention(c) () -> Int32,
    _ wake: @convention(c) () -> Void
) -> Int32 {
    guard Thread.isMainThread else {
        return TerminationInstallStatus.notMainThread.code
    }
    let callbacks = TerminationCallbacks(start: start, wake: wake)
    return MainActor.assumeIsolated {
        installedBridges.installTermination(callbacks: callbacks).code
    }
}

@c public func prophesee_appkit_reply_termination(_ terminal: Int32) -> Int32 {
    guard Thread.isMainThread else {
        return TerminationReplyStatus.notMainThread.code
    }
    return MainActor.assumeIsolated {
        installedBridges.replyTermination(terminal: terminal != 0).code
    }
}

@c public func prophesee_appkit_schedule_termination_wake(_ delayMilliseconds: UInt64) -> Int32 {
    if Thread.isMainThread {
        return MainActor.assumeIsolated {
            installedBridges.scheduleTerminationWake(afterMilliseconds: delayMilliseconds).code
        }
    }
    RunLoop.main.perform(inModes: [.common, .modalPanel, .eventTracking]) {
        MainActor.assumeIsolated {
            if delayMilliseconds == 0 {
                _ = installedBridges.invokeTerminationWakeNow()
            } else {
                _ = installedBridges.scheduleTerminationWake(afterMilliseconds: delayMilliseconds)
            }
        }
    }
    CFRunLoopWakeUp(CFRunLoopGetMain())
    return TerminationWakeStatus.scheduled.code
}

@c public func prophesee_appkit_install_usb_watcher(
    _ callback: @convention(c) (Int32) -> Void
) -> Int32 {
    guard Thread.isMainThread else {
        return UsbInstallStatus.notMainThread.code
    }
    let callbacks = UsbWatcherCallbacks(event: callback)
    return MainActor.assumeIsolated {
        installedBridges.installUsbWatcher(callbacks: callbacks).code
    }
}

@c public func prophesee_appkit_remove_usb_watcher() -> Int32 {
    guard Thread.isMainThread else {
        return UsbRemoveStatus.notMainThread.code
    }
    return MainActor.assumeIsolated {
        installedBridges.removeUsbWatcher().code
    }
}

@c public func prophesee_appkit_main_display_max_fps() -> UInt32 {
    guard Thread.isMainThread else {
        return 0
    }
    return MainActor.assumeIsolated {
        MainDisplay.maximumFramesPerSecond
    }
}

@c public func prophesee_appkit_main_display_native_size(
    _ width: UnsafeMutablePointer<UInt32>?,
    _ height: UnsafeMutablePointer<UInt32>?
) -> Int32 {
    guard Thread.isMainThread else {
        return DisplayQueryStatus.notMainThread.code
    }
    let size = MainActor.assumeIsolated {
        MainDisplay.nativeSize()
    }
    return reportDisplaySize(size, width: width, height: height).code
}

@c public func prophesee_appkit_main_display_visible_points(
    _ width: UnsafeMutablePointer<UInt32>?,
    _ height: UnsafeMutablePointer<UInt32>?
) -> Int32 {
    guard Thread.isMainThread else {
        return DisplayQueryStatus.notMainThread.code
    }
    let size = MainActor.assumeIsolated {
        MainDisplay.visiblePointsSize()
    }
    return reportDisplaySize(size, width: width, height: height).code
}

private func reportDisplaySize(
    _ size: DisplaySize?,
    width: UnsafeMutablePointer<UInt32>?,
    height: UnsafeMutablePointer<UInt32>?
) -> DisplayQueryStatus {
    guard let size else {
        return .unavailable
    }
    width?.pointee = size.width
    height?.pointee = size.height
    return .ok
}
