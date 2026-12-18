import Foundation

@MainActor private var installedBridges = InstalledBridges()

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
