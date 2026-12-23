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

@c public func prophesee_appkit_usb_hotplug_descriptor(
    _ descriptor: UnsafeMutablePointer<Int32>?
) -> Int32 {
    guard Thread.isMainThread else {
        return UsbHotplugStatus.notMainThread.code
    }
    guard let descriptor else {
        return UsbHotplugStatus.invalidArgument.code
    }
    let result = MainActor.assumeIsolated {
        installedBridges.usbHotplugDescriptor()
    }
    guard result.status == .ok, let fileDescriptor = result.descriptor else {
        return result.status.code
    }
    descriptor.pointee = fileDescriptor
    return result.status.code
}

@c public func prophesee_appkit_usb_hotplug_drain(
    _ drained: UnsafeMutablePointer<UInt32>?
) -> Int32 {
    guard Thread.isMainThread else {
        return UsbHotplugStatus.notMainThread.code
    }
    guard let drained else {
        return UsbHotplugStatus.invalidArgument.code
    }
    let result = MainActor.assumeIsolated {
        installedBridges.drainUsbHotplug()
    }
    guard result.status == .ok else {
        return result.status.code
    }
    drained.pointee = result.drained
    return result.status.code
}

@c public func prophesee_appkit_main_display_max_fps_status(
    _ maximumFramesPerSecond: UnsafeMutablePointer<UInt32>?
) -> Int32 {
    guard Thread.isMainThread else {
        return DisplayQueryStatus.notMainThread.code
    }
    guard let maximumFramesPerSecond else {
        return DisplayQueryStatus.invalidArgument.code
    }
    let result = MainActor.assumeIsolated {
        DisplayQuery.primaryCapabilities()
    }
    switch result {
    case .success(let capabilities):
        maximumFramesPerSecond.pointee = capabilities.maximumFramesPerSecond
        return DisplayQueryStatus.ok.code
    case .failure(let error):
        return DisplayQueryStatus(displayError: error).code
    }
}

@c public func prophesee_appkit_primary_display_refresh_target(
    _ requestedHz: UInt32,
    _ effectiveHz: UnsafeMutablePointer<UInt32>?
) -> Int32 {
    guard Thread.isMainThread else {
        return DisplayQueryStatus.notMainThread.code
    }
    let result = MainActor.assumeIsolated {
        DisplayQuery.primaryRefreshTarget(requestedHz: requestedHz)
    }
    return reportRefreshTarget(result, effectiveHz: effectiveHz)
}

@c public func prophesee_appkit_screen_display_refresh_target(
    _ displayIdentifier: UInt32,
    _ requestedHz: UInt32,
    _ effectiveHz: UnsafeMutablePointer<UInt32>?
) -> Int32 {
    guard Thread.isMainThread else {
        return DisplayQueryStatus.notMainThread.code
    }
    let result = MainActor.assumeIsolated {
        DisplayQuery.refreshTarget(
            forDisplayIdentifier: displayIdentifier,
            requestedHz: requestedHz
        )
    }
    return reportRefreshTarget(result, effectiveHz: effectiveHz)
}

@c public func prophesee_appkit_window_display_refresh_target(
    _ windowNumber: Int64,
    _ requestedHz: UInt32,
    _ effectiveHz: UnsafeMutablePointer<UInt32>?
) -> Int32 {
    guard Thread.isMainThread else {
        return DisplayQueryStatus.notMainThread.code
    }
    let result = MainActor.assumeIsolated {
        DisplayQuery.refreshTarget(
            forWindowNumber: windowNumber,
            requestedHz: requestedHz
        )
    }
    return reportRefreshTarget(result, effectiveHz: effectiveHz)
}

@c public func prophesee_appkit_main_display_max_fps() -> UInt32 {
    guard Thread.isMainThread else {
        return 0
    }
    return MainActor.assumeIsolated {
        switch DisplayQuery.primaryCapabilities() {
        case .success(let capabilities):
            capabilities.maximumFramesPerSecond
        case .failure:
            0
        }
    }
}

@c public func prophesee_appkit_main_display_native_size(
    _ width: UnsafeMutablePointer<UInt32>?,
    _ height: UnsafeMutablePointer<UInt32>?
) -> Int32 {
    guard Thread.isMainThread else {
        return DisplayQueryStatus.notMainThread.code
    }
    let result = MainActor.assumeIsolated {
        DisplayQuery.primaryCapabilities()
    }
    return reportLegacyDisplaySize(result, visiblePoints: false, width: width, height: height)
}

@c public func prophesee_appkit_main_display_visible_points(
    _ width: UnsafeMutablePointer<UInt32>?,
    _ height: UnsafeMutablePointer<UInt32>?
) -> Int32 {
    guard Thread.isMainThread else {
        return DisplayQueryStatus.notMainThread.code
    }
    let result = MainActor.assumeIsolated {
        DisplayQuery.primaryCapabilities()
    }
    return reportLegacyDisplaySize(result, visiblePoints: true, width: width, height: height)
}

@c public func prophesee_appkit_primary_display_capabilities(
    _ maximumFramesPerSecond: UnsafeMutablePointer<UInt32>?,
    _ nativeWidth: UnsafeMutablePointer<UInt32>?,
    _ nativeHeight: UnsafeMutablePointer<UInt32>?,
    _ visibleWidth: UnsafeMutablePointer<UInt32>?,
    _ visibleHeight: UnsafeMutablePointer<UInt32>?
) -> Int32 {
    guard Thread.isMainThread else {
        return DisplayQueryStatus.notMainThread.code
    }
    let result = MainActor.assumeIsolated {
        DisplayQuery.primaryCapabilities()
    }
    return writeDisplayCapabilities(
        result,
        maximumFramesPerSecond: maximumFramesPerSecond,
        nativeWidth: nativeWidth,
        nativeHeight: nativeHeight,
        visibleWidth: visibleWidth,
        visibleHeight: visibleHeight
    )
}

@c public func prophesee_appkit_screen_display_capabilities(
    _ displayIdentifier: UInt32,
    _ maximumFramesPerSecond: UnsafeMutablePointer<UInt32>?,
    _ nativeWidth: UnsafeMutablePointer<UInt32>?,
    _ nativeHeight: UnsafeMutablePointer<UInt32>?,
    _ visibleWidth: UnsafeMutablePointer<UInt32>?,
    _ visibleHeight: UnsafeMutablePointer<UInt32>?
) -> Int32 {
    guard Thread.isMainThread else {
        return DisplayQueryStatus.notMainThread.code
    }
    let result = MainActor.assumeIsolated {
        DisplayQuery.capabilities(forDisplayIdentifier: displayIdentifier)
    }
    return writeDisplayCapabilities(
        result,
        maximumFramesPerSecond: maximumFramesPerSecond,
        nativeWidth: nativeWidth,
        nativeHeight: nativeHeight,
        visibleWidth: visibleWidth,
        visibleHeight: visibleHeight
    )
}

@c public func prophesee_appkit_window_display_capabilities(
    _ windowNumber: Int64,
    _ maximumFramesPerSecond: UnsafeMutablePointer<UInt32>?,
    _ nativeWidth: UnsafeMutablePointer<UInt32>?,
    _ nativeHeight: UnsafeMutablePointer<UInt32>?,
    _ visibleWidth: UnsafeMutablePointer<UInt32>?,
    _ visibleHeight: UnsafeMutablePointer<UInt32>?
) -> Int32 {
    guard Thread.isMainThread else {
        return DisplayQueryStatus.notMainThread.code
    }
    let result = MainActor.assumeIsolated {
        DisplayQuery.capabilities(forWindowNumber: windowNumber)
    }
    return writeDisplayCapabilities(
        result,
        maximumFramesPerSecond: maximumFramesPerSecond,
        nativeWidth: nativeWidth,
        nativeHeight: nativeHeight,
        visibleWidth: visibleWidth,
        visibleHeight: visibleHeight
    )
}

@c public func prophesee_appkit_system_preferences(
    _ increaseContrast: UnsafeMutablePointer<UInt32>?,
    _ reduceMotion: UnsafeMutablePointer<UInt32>?,
    _ reduceTransparency: UnsafeMutablePointer<UInt32>?,
    _ appearance: UnsafeMutablePointer<Int32>?
) -> Int32 {
    guard Thread.isMainThread else {
        return SystemPreferencesQueryStatus.notMainThread.code
    }
    guard let increaseContrast,
          let reduceMotion,
          let reduceTransparency,
          let appearance else {
        return SystemPreferencesQueryStatus.invalidArgument.code
    }
    let snapshot = MainActor.assumeIsolated {
        SystemPreferencesQuery.snapshot()
    }
    increaseContrast.pointee = snapshot.increaseContrast ? 1 : 0
    reduceMotion.pointee = snapshot.reduceMotion ? 1 : 0
    reduceTransparency.pointee = snapshot.reduceTransparency ? 1 : 0
    appearance.pointee = snapshot.appearance.code
    return SystemPreferencesQueryStatus.ok.code
}

@c public func prophesee_appkit_install_system_preferences_observer(
    _ callback: @convention(c) (UInt32) -> Void
) -> Int32 {
    guard Thread.isMainThread else {
        return SystemPreferencesInstallStatus.notMainThread.code
    }
    let callbacks = SystemPreferencesCallbacks(callback: callback)
    return MainActor.assumeIsolated {
        installedBridges.installSystemPreferencesObserver(callbacks: callbacks).code
    }
}

@c public func prophesee_appkit_remove_system_preferences_observer() -> Int32 {
    guard Thread.isMainThread else {
        return SystemPreferencesRemoveStatus.notMainThread.code
    }
    return MainActor.assumeIsolated {
        installedBridges.removeSystemPreferencesObserver().code
    }
}

@c public func prophesee_appkit_keep_awake_acquire(
    _ reason: UnsafePointer<CChar>?,
    _ preventsDisplaySleep: UInt32
) -> Int32 {
    guard Thread.isMainThread else {
        return KeepAwakeAcquireStatus.notMainThread.code
    }
    guard let parsedReason = BridgeCString.string(reason) else {
        return KeepAwakeAcquireStatus.invalidReason.code
    }
    let displaySleepPrevented = preventsDisplaySleep != 0
    return MainActor.assumeIsolated {
        let status = installedBridges.keepAwake.acquire(
            reason: parsedReason,
            preventsDisplaySleep: displaySleepPrevented
        )
        return status.code
    }
}

@c public func prophesee_appkit_keep_awake_release() -> Int32 {
    guard Thread.isMainThread else {
        return KeepAwakeReleaseStatus.notMainThread.code
    }
    return MainActor.assumeIsolated {
        installedBridges.keepAwake.release().code
    }
}

@c public func prophesee_appkit_present_open_panel(
    _ windowNumber: Int64,
    _ canChooseFiles: UInt32,
    _ canChooseDirectories: UInt32,
    _ callback: @convention(c) (Int32, UnsafePointer<CChar>?) -> Void
) -> Int32 {
    guard Thread.isMainThread else {
        return PanelPresentationStatus.notMainThread.code
    }
    guard let request = OpenPanelRequest.make(
        canChooseFiles: canChooseFiles,
        canChooseDirectories: canChooseDirectories
    ) else {
        return PanelPresentationStatus.invalidRequest.code
    }
    let callbacks = PanelCallbacks(callback: callback)
    return MainActor.assumeIsolated {
        let status = NativePanels.presentOpenPanel(
            windowNumber: windowNumber,
            request: request,
            callbacks: callbacks
        )
        return status.code
    }
}

@c public func prophesee_appkit_present_save_panel(
    _ windowNumber: Int64,
    _ suggestedFilename: UnsafePointer<CChar>?,
    _ callback: @convention(c) (Int32, UnsafePointer<CChar>?) -> Void
) -> Int32 {
    guard Thread.isMainThread else {
        return PanelPresentationStatus.notMainThread.code
    }
    let parsedFilename: String?
    if let suggestedFilename {
        guard let parsed = BridgeCString.string(suggestedFilename) else {
            return PanelPresentationStatus.invalidRequest.code
        }
        parsedFilename = parsed
    } else {
        parsedFilename = nil
    }
    guard let request = SavePanelRequest.make(suggestedFilename: parsedFilename) else {
        return PanelPresentationStatus.invalidRequest.code
    }
    let callbacks = PanelCallbacks(callback: callback)
    return MainActor.assumeIsolated {
        let status = NativePanels.presentSavePanel(
            windowNumber: windowNumber,
            request: request,
            callbacks: callbacks
        )
        return status.code
    }
}

@c public func prophesee_appkit_menu_begin(
    _ callback: @convention(c) (Int32) -> Void
) -> Int32 {
    guard Thread.isMainThread else {
        return MenuStatus.notMainThread.code
    }
    let callbacks = MenuCallbacks(callback: callback)
    return MainActor.assumeIsolated {
        installedBridges.menuController.begin(callbacks: callbacks).code
    }
}

@c public func prophesee_appkit_menu_add_root(
    _ title: UnsafePointer<CChar>?,
    _ rootIndex: UnsafeMutablePointer<Int32>?
) -> Int32 {
    guard Thread.isMainThread else {
        return MenuStatus.notMainThread.code
    }
    guard let rootIndex,
          let parsedTitle = BridgeCString.string(title) else {
        return MenuStatus.invalidArgument.code
    }
    let result = MainActor.assumeIsolated {
        installedBridges.menuController.addRoot(title: parsedTitle)
    }
    if result.status == .ok, let index = result.index {
        rootIndex.pointee = Int32(clamping: index)
    }
    return result.status.code
}

@c public func prophesee_appkit_menu_add_item(
    _ rootIndex: Int32,
    _ title: UnsafePointer<CChar>?,
    _ keyEquivalent: UnsafePointer<CChar>?,
    _ modifiers: UInt32,
    _ actionCode: Int32
) -> Int32 {
    guard Thread.isMainThread else {
        return MenuStatus.notMainThread.code
    }
    let parsedTitle: String?
    if let title {
        guard let parsed = BridgeCString.string(title) else {
            return MenuStatus.invalidArgument.code
        }
        parsedTitle = parsed
    } else {
        parsedTitle = nil
    }
    let parsedKeyEquivalent: String
    if let keyEquivalent {
        guard let parsed = BridgeCString.string(keyEquivalent) else {
            return MenuStatus.invalidArgument.code
        }
        parsedKeyEquivalent = parsed
    } else {
        parsedKeyEquivalent = ""
    }
    return MainActor.assumeIsolated {
        let status = installedBridges.menuController.addItem(
            rootIndex: rootIndex,
            title: parsedTitle,
            keyEquivalent: parsedKeyEquivalent,
            modifiers: modifiers,
            actionCode: actionCode
        )
        return status.code
    }
}

@c public func prophesee_appkit_menu_commit() -> Int32 {
    guard Thread.isMainThread else {
        return MenuStatus.notMainThread.code
    }
    return MainActor.assumeIsolated {
        installedBridges.menuController.commit().code
    }
}

@c public func prophesee_appkit_menu_discard() -> Int32 {
    guard Thread.isMainThread else {
        return MenuStatus.notMainThread.code
    }
    return MainActor.assumeIsolated {
        installedBridges.menuController.discard().code
    }
}

private func reportLegacyDisplaySize(
    _ result: Result<DisplayCapabilities, DisplayQueryError>,
    visiblePoints: Bool,
    width: UnsafeMutablePointer<UInt32>?,
    height: UnsafeMutablePointer<UInt32>?
) -> Int32 {
    guard let width, let height else {
        return DisplayQueryStatus.invalidArgument.code
    }
    switch result {
    case .success(let capabilities):
        let size = visiblePoints ? capabilities.visiblePoints : capabilities.nativeSize
        width.pointee = size.width
        height.pointee = size.height
        return DisplayQueryStatus.ok.code
    case .failure(let error):
        return DisplayQueryStatus(displayError: error).code
    }
}

private func reportRefreshTarget(
    _ result: Result<UInt32, DisplayQueryError>,
    effectiveHz: UnsafeMutablePointer<UInt32>?
) -> Int32 {
    guard let effectiveHz else {
        return DisplayQueryStatus.invalidArgument.code
    }
    switch result {
    case .success(let hz):
        effectiveHz.pointee = hz
        return DisplayQueryStatus.ok.code
    case .failure(let error):
        return DisplayQueryStatus(displayError: error).code
    }
}

private func writeDisplayCapabilities(
    _ result: Result<DisplayCapabilities, DisplayQueryError>,
    maximumFramesPerSecond: UnsafeMutablePointer<UInt32>?,
    nativeWidth: UnsafeMutablePointer<UInt32>?,
    nativeHeight: UnsafeMutablePointer<UInt32>?,
    visibleWidth: UnsafeMutablePointer<UInt32>?,
    visibleHeight: UnsafeMutablePointer<UInt32>?
) -> Int32 {
    guard let maximumFramesPerSecond,
          let nativeWidth,
          let nativeHeight,
          let visibleWidth,
          let visibleHeight else {
        return DisplayQueryStatus.invalidArgument.code
    }
    switch result {
    case .success(let capabilities):
        maximumFramesPerSecond.pointee = capabilities.maximumFramesPerSecond
        nativeWidth.pointee = capabilities.nativeSize.width
        nativeHeight.pointee = capabilities.nativeSize.height
        visibleWidth.pointee = capabilities.visiblePoints.width
        visibleHeight.pointee = capabilities.visiblePoints.height
        return DisplayQueryStatus.ok.code
    case .failure(let error):
        return DisplayQueryStatus(displayError: error).code
    }
}
