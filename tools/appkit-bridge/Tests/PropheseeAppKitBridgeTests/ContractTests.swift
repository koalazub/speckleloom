import AppKit
import PropheseeAppKitContract
import Synchronization
import Testing
@testable import PropheseeAppKitBridge

@Test
func bridgeStatusCodesUseTheContractConstants() {
    #expect(UsbInstallStatus.installed.code == PROPHESEE_APPKIT_USB_INSTALL_INSTALLED)
    #expect(UsbInstallStatus.alreadyInstalled.code == PROPHESEE_APPKIT_USB_INSTALL_ALREADY_INSTALLED)
    #expect(UsbInstallStatus.notMainThread.code == PROPHESEE_APPKIT_USB_INSTALL_NOT_MAIN_THREAD)
    #expect(UsbInstallStatus.notificationPortFailure.code == PROPHESEE_APPKIT_USB_INSTALL_NOTIFICATION_PORT_FAILURE)
    #expect(UsbInstallStatus.notificationFailure.code == PROPHESEE_APPKIT_USB_INSTALL_NOTIFICATION_FAILURE)
    #expect(UsbInstallStatus.hotplugPipeFailure.code == PROPHESEE_APPKIT_USB_INSTALL_HOTPLUG_PIPE_FAILURE)

    #expect(UsbRemoveStatus.removed.code == PROPHESEE_APPKIT_USB_REMOVE_REMOVED)
    #expect(UsbRemoveStatus.noWatcher.code == PROPHESEE_APPKIT_USB_REMOVE_NO_WATCHER)
    #expect(UsbRemoveStatus.notMainThread.code == PROPHESEE_APPKIT_USB_REMOVE_NOT_MAIN_THREAD)

    #expect(DisplayQueryStatus.ok.code == PROPHESEE_APPKIT_DISPLAY_OK)
    #expect(DisplayQueryStatus.unavailable.code == PROPHESEE_APPKIT_DISPLAY_UNAVAILABLE)
    #expect(DisplayQueryStatus.notMainThread.code == PROPHESEE_APPKIT_DISPLAY_NOT_MAIN_THREAD)
    #expect(DisplayQueryStatus.invalidArgument.code == PROPHESEE_APPKIT_DISPLAY_INVALID_ARGUMENT)
    #expect(DisplayQueryStatus.noDisplayTarget.code == PROPHESEE_APPKIT_DISPLAY_NO_TARGET)
}

@Test
func usbEventCodesUseTheContractConstants() {
    #expect(UsbWatcherEvent.attached.code == PROPHESEE_APPKIT_USB_EVENT_ATTACHED)
    #expect(UsbWatcherEvent.detached.code == PROPHESEE_APPKIT_USB_EVENT_DETACHED)
}

@Test
func displayQueriesRejectNonMainThreads() async {
    let (status, fps, width, height) = await Task.detached {
        var width: UInt32 = 0
        var height: UInt32 = 0
        let status = prophesee_appkit_main_display_native_size(&width, &height)
        let fps = prophesee_appkit_main_display_max_fps()
        return (status, fps, width, height)
    }.value
    #expect(status == PROPHESEE_APPKIT_DISPLAY_NOT_MAIN_THREAD)
    #expect(fps == 0)
    #expect(width == 0)
    #expect(height == 0)
}

@Test
func displayNumericClampsWithoutTrapping() {
    #expect(DisplayNumeric.clampedFramesPerSecond(480) == 240)
    #expect(DisplayNumeric.clampedFramesPerSecond(120) == 120)
    #expect(DisplayNumeric.clampedFramesPerSecond(0) == nil)
    #expect(DisplayNumeric.clampedFramesPerSecond(-60) == nil)
    #expect(DisplayNumeric.clampedDimension(1.4) == 1)
    #expect(DisplayNumeric.clampedDimension(0) == nil)
    #expect(DisplayNumeric.clampedDimension(-1) == nil)
    #expect(DisplayNumeric.clampedDimension(.nan) == nil)
    #expect(DisplayNumeric.clampedDimension(.infinity) == nil)
    #expect(DisplayNumeric.clampedDimension(1e30) == UInt32.max)
    #expect(DisplayNumeric.scaledPixels(points: 1e30, scale: 2) == UInt32.max)
    #expect(DisplayNumeric.scaledPixels(points: 10, scale: 0) == nil)
}

@Test
func displayCapabilityResolutionClampsRefreshRateAndSizes() throws {
    let capabilities = try DisplayCapabilities.resolve(
        rawFramesPerSecond: 300,
        backingScale: 2,
        frameWidthPoints: 1728,
        frameHeightPoints: 1117,
        visibleWidthPoints: 1728,
        visibleHeightPoints: 1055
    ).get()
    #expect(capabilities.maximumFramesPerSecond == 240)
    #expect(capabilities.nativeSize == DisplaySize(width: 3456, height: 2234))
    #expect(capabilities.visiblePoints == DisplaySize(width: 1728, height: 1055))

    let capped = try DisplayCapabilities.resolve(
        rawFramesPerSecond: 120,
        backingScale: 2,
        frameWidthPoints: 100,
        frameHeightPoints: 100,
        visibleWidthPoints: 100,
        visibleHeightPoints: 100
    ).get()
    #expect(capped.maximumFramesPerSecond == 120)
    #expect(throws: DisplayQueryError.unavailable) {
        try DisplayCapabilities.resolve(
            rawFramesPerSecond: 0,
            backingScale: 2,
            frameWidthPoints: 100,
            frameHeightPoints: 100,
            visibleWidthPoints: 100,
            visibleHeightPoints: 100
        ).get()
    }
    #expect(throws: DisplayQueryError.unavailable) {
        try DisplayCapabilities.resolve(
            rawFramesPerSecond: 120,
            backingScale: .nan,
            frameWidthPoints: 100,
            frameHeightPoints: 100,
            visibleWidthPoints: 100,
            visibleHeightPoints: 100
        ).get()
    }
}

@Test
func typedDisplayQueriesReturnStatusesOffMainThread() async {
    let (status, sentinel) = await Task.detached {
        var fps: UInt32 = 7
        var width: UInt32 = 7
        var height: UInt32 = 7
        var visibleWidth: UInt32 = 7
        var visibleHeight: UInt32 = 7
        let status = prophesee_appkit_primary_display_capabilities(
            &fps,
            &width,
            &height,
            &visibleWidth,
            &visibleHeight
        )
        return (status, [fps, width, height, visibleWidth, visibleHeight])
    }.value
    #expect(status == PROPHESEE_APPKIT_DISPLAY_NOT_MAIN_THREAD)
    #expect(sentinel == [7, 7, 7, 7, 7])
}

@Test
func systemAppearanceClassificationAndCodes() {
    #expect(SystemAppearance.classify(isDark: false, highContrast: false) == .light)
    #expect(SystemAppearance.classify(isDark: true, highContrast: false) == .dark)
    #expect(SystemAppearance.classify(isDark: false, highContrast: true) == .highContrastLight)
    #expect(SystemAppearance.classify(isDark: true, highContrast: true) == .highContrastDark)
    #expect(SystemAppearance.unknown.code == PROPHESEE_APPKIT_APPEARANCE_UNKNOWN)
    #expect(SystemAppearance.light.code == PROPHESEE_APPKIT_APPEARANCE_LIGHT)
    #expect(SystemAppearance.dark.code == PROPHESEE_APPKIT_APPEARANCE_DARK)
    #expect(SystemAppearance.highContrastLight.code == PROPHESEE_APPKIT_APPEARANCE_HIGH_CONTRAST_LIGHT)
    #expect(SystemAppearance.highContrastDark.code == PROPHESEE_APPKIT_APPEARANCE_HIGH_CONTRAST_DARK)
    #expect(SystemPreferencesChange.appearance.rawValue == UInt32(PROPHESEE_APPKIT_PREFERENCES_APPEARANCE_CHANGED))
    #expect(SystemPreferencesChange.accessibility.rawValue == UInt32(PROPHESEE_APPKIT_PREFERENCES_ACCESSIBILITY_CHANGED))
}

@Test
func systemPreferencesQueryRejectsInvalidCalls() async {
    let offMain = await Task.detached {
        var contrast: UInt32 = 0
        var motion: UInt32 = 0
        var transparency: UInt32 = 0
        var appearance: Int32 = 0
        return prophesee_appkit_system_preferences(
            &contrast,
            &motion,
            &transparency,
            &appearance
        )
    }.value
    #expect(offMain == PROPHESEE_APPKIT_PREFERENCES_NOT_MAIN_THREAD)

    let status = await Task { @MainActor in
        prophesee_appkit_system_preferences(nil, nil, nil, nil)
    }.value
    #expect(status == PROPHESEE_APPKIT_PREFERENCES_INVALID_ARGUMENT)
}

@MainActor
@Test
func systemPreferencesObserverInstallAndRemoveAreIdempotent() {
    let callback: @convention(c) (UInt32) -> Void = { _ in }
    _ = prophesee_appkit_remove_system_preferences_observer()
    #expect(prophesee_appkit_install_system_preferences_observer(callback) == PROPHESEE_APPKIT_PREFERENCES_OBSERVER_INSTALLED)
    #expect(prophesee_appkit_install_system_preferences_observer(callback) == PROPHESEE_APPKIT_PREFERENCES_OBSERVER_ALREADY_INSTALLED)
    #expect(prophesee_appkit_remove_system_preferences_observer() == PROPHESEE_APPKIT_PREFERENCES_OBSERVER_REMOVED)
    #expect(prophesee_appkit_remove_system_preferences_observer() == PROPHESEE_APPKIT_PREFERENCES_OBSERVER_NO_OBSERVER)
}

@MainActor
@Test
func keepAwakeReasonValidationRejectsEmptyAndControlInput() {
    #expect(KeepAwakeReason.validated("Bench capture in progress") == "Bench capture in progress")
    #expect(KeepAwakeReason.validated("  Bench capture  ") == "Bench capture")
    #expect(KeepAwakeReason.validated("") == nil)
    #expect(KeepAwakeReason.validated(" \n\t ") == nil)
    #expect(KeepAwakeReason.validated("line\nbreak") == nil)
    #expect(KeepAwakeReason.validated(String(repeating: "a", count: 256)) != nil)
    #expect(KeepAwakeReason.validated(String(repeating: "a", count: 257)) == nil)
    let keepAwake = KeepAwakeController()
    #expect(keepAwake.acquire(reason: "", preventsDisplaySleep: true) == .invalidReason)
    #expect(keepAwake.release() == .notHeld)
}

@Test
func keepAwakeBridgeRejectsInvalidReasonAndNonMainThread() async {
    let offMain = await Task.detached {
        withCStringPointer("Bench capture") { reason in
            prophesee_appkit_keep_awake_acquire(reason, 1)
        }
    }.value
    #expect(offMain == PROPHESEE_APPKIT_KEEP_AWAKE_NOT_MAIN_THREAD)

    let invalid = await Task { @MainActor in
        prophesee_appkit_keep_awake_acquire(nil, 1)
    }.value
    #expect(invalid == PROPHESEE_APPKIT_KEEP_AWAKE_INVALID_REASON)
}

@Test
func panelRequestsValidateAndMapOutcomes() {
    #expect(OpenPanelRequest.make(canChooseFiles: 0, canChooseDirectories: 0) == nil)
    #expect(OpenPanelRequest.make(canChooseFiles: 1, canChooseDirectories: 0)?.canChooseFiles == true)
    #expect(OpenPanelRequest.make(canChooseFiles: 0, canChooseDirectories: 1)?.canChooseDirectories == true)
    #expect(OpenPanelRequest.make(canChooseFiles: 1, canChooseDirectories: 1)?.canChooseFiles == true)

    #expect(SavePanelRequest.make(suggestedFilename: nil)?.suggestedFilename == nil)
    #expect(SavePanelRequest.make(suggestedFilename: "")?.suggestedFilename == nil)
    #expect(SavePanelRequest.make(suggestedFilename: "capture.mcap")?.suggestedFilename == "capture.mcap")
    #expect(SavePanelRequest.make(suggestedFilename: "folder/capture.mcap") == nil)
    #expect(SavePanelRequest.make(suggestedFilename: "capture\n.mcap") == nil)
    #expect(SavePanelRequest.make(suggestedFilename: String(repeating: "a", count: 256)) == nil)

    #expect(PanelPolicy.completion(accepted: false, selectedPath: "/tmp/a") == .cancelled)
    #expect(PanelPolicy.completion(accepted: true, selectedPath: "/tmp/a") == .selected(path: "/tmp/a"))
    #expect(PanelPolicy.completion(accepted: true, selectedPath: nil) == .selectionMissing)
    #expect(PanelPolicy.completion(accepted: true, selectedPath: "") == .selectionMissing)
    #expect(PanelCompletion.cancelled.status.code == PROPHESEE_APPKIT_PANEL_CANCELLED)
    #expect(PanelCompletion.selected(path: "/tmp/a").status.code == PROPHESEE_APPKIT_PANEL_SELECTED)
    #expect(PanelCompletion.selectionMissing.status.code == PROPHESEE_APPKIT_PANEL_SELECTION_MISSING)
    #expect(PanelPresentationStatus.presented.code == PROPHESEE_APPKIT_PANEL_PRESENTED)
    #expect(PanelPresentationStatus.notMainThread.code == PROPHESEE_APPKIT_PANEL_NOT_MAIN_THREAD)
    #expect(PanelPresentationStatus.noWindow.code == PROPHESEE_APPKIT_PANEL_NO_WINDOW)
    #expect(PanelPresentationStatus.invalidRequest.code == PROPHESEE_APPKIT_PANEL_INVALID_REQUEST)
    #expect(PanelPresentationStatus.presentationFailure.code == PROPHESEE_APPKIT_PANEL_PRESENTATION_FAILURE)
}

private let menuCallback: @convention(c) (Int32) -> Void = { _ in }

@Test
func menuModelValidationAndModifierMapping() throws {
    let title = try NativeMenuModel.validatedTitle(" File ").get()
    #expect(title == "File")
    #expect(throws: MenuModelError.invalidTitle) {
        try NativeMenuModel.validatedTitle("   ").get()
    }
    #expect(throws: MenuModelError.invalidTitle) {
        try NativeMenuModel.validatedTitle("File\nMenu").get()
    }
    let emptyKey = try NativeMenuModel.validatedKeyEquivalent("").get()
    #expect(emptyKey == "")
    let singleKey = try NativeMenuModel.validatedKeyEquivalent("s").get()
    #expect(singleKey == "s")
    #expect(throws: MenuModelError.invalidKeyEquivalent) {
        try NativeMenuModel.validatedKeyEquivalent("save").get()
    }
    let combined = PROPHESEE_APPKIT_MENU_MODIFIER_COMMAND | PROPHESEE_APPKIT_MENU_MODIFIER_SHIFT
    let modifiers = try NativeMenuModel.validatedModifiers(combined).get()
    #expect(modifiers == combined)
    #expect(throws: MenuModelError.invalidModifiers) {
        try NativeMenuModel.validatedModifiers(0x8000).get()
    }
    let flags = NativeMenuModel.modifierFlags(
        PROPHESEE_APPKIT_MENU_MODIFIER_COMMAND |
            PROPHESEE_APPKIT_MENU_MODIFIER_OPTION
    )
    #expect(flags == [.command, .option])
}

@MainActor
@Test
func menuControllerBuildsAndDiscardsTransactionally() {
    let controller = NativeMenuController()
    #expect(controller.discard() == .notActive)
    #expect(controller.begin(callback: menuCallback) == .ok)
    #expect(controller.begin(callback: menuCallback) == .alreadyActive)
    let root = controller.addRoot(title: " Capture ")
    #expect(root.status == .ok)
    #expect(root.index == 0)
    #expect(controller.addItem(rootIndex: 0, title: "Start", keyEquivalent: "r", modifiers: PROPHESEE_APPKIT_MENU_MODIFIER_COMMAND, actionCode: 7) == .ok)
    #expect(controller.addItem(rootIndex: 0, title: nil, keyEquivalent: "", modifiers: 0, actionCode: 0) == .ok)
    #expect(controller.addItem(rootIndex: 1, title: "Missing", keyEquivalent: "", modifiers: 0, actionCode: 1) == .invalidRoot)
    #expect(controller.addItem(rootIndex: 0, title: "Bad", keyEquivalent: "", modifiers: 0, actionCode: -1) == .invalidArgument)
    #expect(controller.addItem(rootIndex: 0, title: "Bad", keyEquivalent: "xx", modifiers: 0, actionCode: 1) == .invalidArgument)
    #expect(controller.discard() == .ok)
    #expect(controller.addItem(rootIndex: 0, title: "Start", keyEquivalent: "", modifiers: 0, actionCode: 1) == .notActive)
}

@MainActor
@Test
func menuStatusCodesUseTheContractConstants() {
    #expect(MenuStatus.ok.code == PROPHESEE_APPKIT_MENU_OK)
    #expect(MenuStatus.alreadyActive.code == PROPHESEE_APPKIT_MENU_ALREADY_ACTIVE)
    #expect(MenuStatus.notActive.code == PROPHESEE_APPKIT_MENU_NOT_ACTIVE)
    #expect(MenuStatus.notMainThread.code == PROPHESEE_APPKIT_MENU_NOT_MAIN_THREAD)
    #expect(MenuStatus.invalidArgument.code == PROPHESEE_APPKIT_MENU_INVALID_ARGUMENT)
    #expect(MenuStatus.invalidRoot.code == PROPHESEE_APPKIT_MENU_INVALID_ROOT)
    #expect(MenuStatus.actionFailure.code == PROPHESEE_APPKIT_MENU_ACTION_FAILURE)
}

@Test
func remainingBridgeStatusCodesMatchContractConstants() {
    #expect(SystemPreferencesQueryStatus.ok.code == PROPHESEE_APPKIT_PREFERENCES_OK)
    #expect(SystemPreferencesQueryStatus.unavailable.code == PROPHESEE_APPKIT_PREFERENCES_UNAVAILABLE)
    #expect(SystemPreferencesQueryStatus.notMainThread.code == PROPHESEE_APPKIT_PREFERENCES_NOT_MAIN_THREAD)
    #expect(SystemPreferencesQueryStatus.invalidArgument.code == PROPHESEE_APPKIT_PREFERENCES_INVALID_ARGUMENT)

    #expect(SystemPreferencesInstallStatus.installed.code == PROPHESEE_APPKIT_PREFERENCES_OBSERVER_INSTALLED)
    #expect(SystemPreferencesInstallStatus.alreadyInstalled.code == PROPHESEE_APPKIT_PREFERENCES_OBSERVER_ALREADY_INSTALLED)
    #expect(SystemPreferencesInstallStatus.notMainThread.code == PROPHESEE_APPKIT_PREFERENCES_OBSERVER_NOT_MAIN_THREAD)

    #expect(SystemPreferencesRemoveStatus.removed.code == PROPHESEE_APPKIT_PREFERENCES_OBSERVER_REMOVED)
    #expect(SystemPreferencesRemoveStatus.noObserver.code == PROPHESEE_APPKIT_PREFERENCES_OBSERVER_NO_OBSERVER)
    #expect(SystemPreferencesRemoveStatus.notMainThread.code == PROPHESEE_APPKIT_PREFERENCES_OBSERVER_REMOVE_NOT_MAIN_THREAD)

    #expect(KeepAwakeAcquireStatus.acquired.code == PROPHESEE_APPKIT_KEEP_AWAKE_ACQUIRED)
    #expect(KeepAwakeAcquireStatus.alreadyHeld.code == PROPHESEE_APPKIT_KEEP_AWAKE_ALREADY_HELD)
    #expect(KeepAwakeAcquireStatus.notMainThread.code == PROPHESEE_APPKIT_KEEP_AWAKE_NOT_MAIN_THREAD)
    #expect(KeepAwakeAcquireStatus.invalidReason.code == PROPHESEE_APPKIT_KEEP_AWAKE_INVALID_REASON)
    #expect(KeepAwakeAcquireStatus.assertionFailure.code == PROPHESEE_APPKIT_KEEP_AWAKE_ASSERTION_FAILURE)

    #expect(KeepAwakeReleaseStatus.released.code == PROPHESEE_APPKIT_KEEP_AWAKE_RELEASED)
    #expect(KeepAwakeReleaseStatus.notHeld.code == PROPHESEE_APPKIT_KEEP_AWAKE_NOT_HELD)
    #expect(KeepAwakeReleaseStatus.notMainThread.code == PROPHESEE_APPKIT_KEEP_AWAKE_RELEASE_NOT_MAIN_THREAD)
    #expect(KeepAwakeReleaseStatus.releaseFailure.code == PROPHESEE_APPKIT_KEEP_AWAKE_RELEASE_FAILURE)

    #expect(PanelPresentationStatus.presented.code == PROPHESEE_APPKIT_PANEL_PRESENTED)
    #expect(PanelPresentationStatus.notMainThread.code == PROPHESEE_APPKIT_PANEL_NOT_MAIN_THREAD)
    #expect(PanelPresentationStatus.noWindow.code == PROPHESEE_APPKIT_PANEL_NO_WINDOW)
    #expect(PanelPresentationStatus.invalidRequest.code == PROPHESEE_APPKIT_PANEL_INVALID_REQUEST)
    #expect(PanelPresentationStatus.presentationFailure.code == PROPHESEE_APPKIT_PANEL_PRESENTATION_FAILURE)

    #expect(PanelCompletionStatus.selected.code == PROPHESEE_APPKIT_PANEL_SELECTED)
    #expect(PanelCompletionStatus.cancelled.code == PROPHESEE_APPKIT_PANEL_CANCELLED)
    #expect(PanelCompletionStatus.selectionMissing.code == PROPHESEE_APPKIT_PANEL_SELECTION_MISSING)
}

@Test
func displayRefreshPolicyClampsAndUsesDefaultFallback() {
    #expect(DisplayRefreshPolicy.effectiveRefreshRate(requestedHz: 120, panelMaxHz: 120) == 120)
    #expect(DisplayRefreshPolicy.effectiveRefreshRate(requestedHz: 240, panelMaxHz: 120) == 120)
    #expect(DisplayRefreshPolicy.effectiveRefreshRate(requestedHz: 240, panelMaxHz: 360) == 240)
    #expect(DisplayRefreshPolicy.effectiveRefreshRate(requestedHz: 0, panelMaxHz: 120) == 120)
    #expect(DisplayRefreshPolicy.effectiveRefreshRate(requestedHz: 0, panelMaxHz: 0) == 60)
    #expect(DisplayRefreshPolicy.effectiveRefreshRate(requestedHz: 30, panelMaxHz: 120) == 30)
    #expect(DisplayRefreshPolicy.effectiveRefreshRate(requestedHz: 240, rawPanelMaxHz: 120) == 120)
    #expect(DisplayRefreshPolicy.effectiveRefreshRate(requestedHz: 120, rawPanelMaxHz: 0) == 60)
    #expect(DisplayRefreshPolicy.effectiveRefreshRate(requestedHz: 480, rawPanelMaxHz: 300) == 240)
    #expect(DisplayRefreshPolicy.effectiveRefreshRate(requestedHz: 90, rawPanelMaxHz: 60) == 60)
}

@MainActor
@Test
func displayQueriesRejectInvalidTargetsAndResolveExplicitScreen() throws {
    #expect(throws: DisplayQueryError.invalidArgument) {
        try DisplayQuery.capabilities(forDisplayIdentifier: 0).get()
    }
    #expect(throws: DisplayQueryError.noDisplayTarget) {
        try DisplayQuery.capabilities(forDisplayIdentifier: UInt32.max).get()
    }
    #expect(throws: DisplayQueryError.invalidArgument) {
        try DisplayQuery.capabilities(forWindowNumber: 0).get()
    }
    #expect(throws: DisplayQueryError.invalidArgument) {
        try DisplayQuery.capabilities(forWindowNumber: -1).get()
    }
    #expect(throws: DisplayQueryError.noDisplayTarget) {
        try DisplayQuery.capabilities(forWindowNumber: Int64.max).get()
    }
    guard let screen = NSScreen.screens.first else {
        Issue.record("NSScreen.screens is empty; explicit display target unavailable")
        return
    }
    let direct = try DisplayQuery.capabilities(for: screen).get()
    guard let identifier = DisplayQuery.displayIdentifier(for: screen) else {
        Issue.record("NSScreen has no valid NSScreenNumber")
        return
    }
    let byIdentifier = try DisplayQuery.capabilities(forDisplayIdentifier: identifier).get()
    #expect(byIdentifier == direct)
    #expect(direct.maximumFramesPerSecond > 0)
    #expect(direct.maximumFramesPerSecond <= 240)
    #expect(direct.nativeSize.width > 0)
    #expect(direct.nativeSize.height > 0)
    #expect(direct.visiblePoints.width > 0)
    #expect(direct.visiblePoints.height > 0)
}

@Test
func displayRefreshTargetsRejectOffMainThread() async {
    let values = await Task.detached {
        var primaryHz: UInt32 = 77
        var screenHz: UInt32 = 77
        var windowHz: UInt32 = 77
        var maxFps: UInt32 = 77
        let primary = prophesee_appkit_primary_display_refresh_target(120, &primaryHz)
        let screen = prophesee_appkit_screen_display_refresh_target(1, 120, &screenHz)
        let window = prophesee_appkit_window_display_refresh_target(1, 120, &windowHz)
        let fps = prophesee_appkit_main_display_max_fps_status(&maxFps)
        return (primary, screen, window, fps, primaryHz, screenHz, windowHz, maxFps)
    }.value
    #expect(values.0 == PROPHESEE_APPKIT_DISPLAY_NOT_MAIN_THREAD)
    #expect(values.1 == PROPHESEE_APPKIT_DISPLAY_NOT_MAIN_THREAD)
    #expect(values.2 == PROPHESEE_APPKIT_DISPLAY_NOT_MAIN_THREAD)
    #expect(values.3 == PROPHESEE_APPKIT_DISPLAY_NOT_MAIN_THREAD)
    #expect(values.4 == 77)
    #expect(values.5 == 77)
    #expect(values.6 == 77)
    #expect(values.7 == 77)
}

@MainActor
@Test
func displayRefreshHooksClampAndValidateTargets() {
    var hz: UInt32 = 99
    var fps: UInt32 = 99
    #expect(prophesee_appkit_primary_display_refresh_target(120, nil) == PROPHESEE_APPKIT_DISPLAY_INVALID_ARGUMENT)
    #expect(prophesee_appkit_screen_display_refresh_target(0, 120, &hz) == PROPHESEE_APPKIT_DISPLAY_INVALID_ARGUMENT)
    #expect(prophesee_appkit_window_display_refresh_target(0, 120, &hz) == PROPHESEE_APPKIT_DISPLAY_INVALID_ARGUMENT)
    #expect(prophesee_appkit_window_display_refresh_target(-1, 120, &hz) == PROPHESEE_APPKIT_DISPLAY_INVALID_ARGUMENT)
    #expect(prophesee_appkit_window_display_refresh_target(Int64.max, 120, &hz) == PROPHESEE_APPKIT_DISPLAY_NO_TARGET)
    #expect(prophesee_appkit_main_display_max_fps_status(nil) == PROPHESEE_APPKIT_DISPLAY_INVALID_ARGUMENT)

    let targetStatus = prophesee_appkit_primary_display_refresh_target(480, &hz)
    #expect(targetStatus == PROPHESEE_APPKIT_DISPLAY_OK)
    #expect(hz > 0)
    #expect(hz <= 240)
    let fpsStatus = prophesee_appkit_main_display_max_fps_status(&fps)
    #expect(fpsStatus == PROPHESEE_APPKIT_DISPLAY_OK)
    #expect(fps > 0)
    #expect(fps <= 240)
    #expect(prophesee_appkit_main_display_max_fps() == fps)
    #expect(hz <= fps)
    guard let screen = NSScreen.screens.first,
          let identifier = DisplayQuery.displayIdentifier(for: screen) else {
        Issue.record("NSScreen.screens is empty; screen refresh target unavailable")
        return
    }
    var screenHz: UInt32 = 0
    let screenStatus = prophesee_appkit_screen_display_refresh_target(identifier, 120, &screenHz)
    #expect(screenStatus == PROPHESEE_APPKIT_DISPLAY_OK)
    #expect(screenHz > 0)
    #expect(screenHz <= 240)
}

@MainActor
@Test
func legacyDisplaySizeRequiresBothOutputPointers() {
    var width: UInt32 = 11
    var height: UInt32 = 13
    #expect(prophesee_appkit_main_display_native_size(nil, &height) == PROPHESEE_APPKIT_DISPLAY_INVALID_ARGUMENT)
    #expect(prophesee_appkit_main_display_native_size(&width, nil) == PROPHESEE_APPKIT_DISPLAY_INVALID_ARGUMENT)
    #expect(prophesee_appkit_main_display_visible_points(nil, &height) == PROPHESEE_APPKIT_DISPLAY_INVALID_ARGUMENT)
    #expect(prophesee_appkit_main_display_visible_points(&width, nil) == PROPHESEE_APPKIT_DISPLAY_INVALID_ARGUMENT)
    #expect(width == 11)
    #expect(height == 13)
}

@MainActor
@Test
func systemAppearanceResolvesNamedAppearances() {
    #expect(SystemAppearance.resolve(nil) == .unknown)
    guard let aqua = NSAppearance(named: .aqua),
          let dark = NSAppearance(named: .darkAqua) else {
        Issue.record("Required named NSAppearances are unavailable")
        return
    }
    #expect(SystemAppearance.resolve(aqua) == .light)
    #expect(SystemAppearance.resolve(dark) == .dark)
    guard let highContrastLight = NSAppearance(named: .accessibilityHighContrastAqua),
          let highContrastDark = NSAppearance(named: .accessibilityHighContrastDarkAqua) else {
        Issue.record("High contrast NSAppearances are unavailable")
        return
    }
    #expect(SystemAppearance.resolve(highContrastLight) == (highContrastLight.name == .accessibilityHighContrastAqua ? .highContrastLight : .light))
    #expect(SystemAppearance.resolve(highContrastDark) == (highContrastDark.name == .accessibilityHighContrastDarkAqua ? .highContrastDark : .dark))
}

@MainActor
@Test
func systemPreferencesSnapshotMatchesWorkspaceQueries() {
    let snapshot = SystemPreferencesQuery.snapshot()
    let workspace = NSWorkspace.shared
    #expect(snapshot.increaseContrast == workspace.accessibilityDisplayShouldIncreaseContrast)
    #expect(snapshot.reduceMotion == workspace.accessibilityDisplayShouldReduceMotion)
    #expect(snapshot.reduceTransparency == workspace.accessibilityDisplayShouldReduceTransparency)
    if let appearance = NSApp?.effectiveAppearance {
        #expect(snapshot.appearance == SystemAppearance.resolve(appearance))
    } else {
        #expect(snapshot.appearance == .unknown)
    }
}

@MainActor
@Test
func systemPreferencesBridgeWritesClampedBooleanAndAppearanceValues() {
    var contrast: UInt32 = 9
    var motion: UInt32 = 9
    var transparency: UInt32 = 9
    var appearance: Int32 = -1
    let status = prophesee_appkit_system_preferences(
        &contrast,
        &motion,
        &transparency,
        &appearance
    )
    #expect(status == PROPHESEE_APPKIT_PREFERENCES_OK)
    #expect(contrast <= 1)
    #expect(motion <= 1)
    #expect(transparency <= 1)
    #expect(appearance >= PROPHESEE_APPKIT_APPEARANCE_UNKNOWN)
    #expect(appearance <= PROPHESEE_APPKIT_APPEARANCE_HIGH_CONTRAST_DARK)
}

private final class PreferenceEventProbe: Sendable {
    private struct State: Sendable {
        var events: [UInt32] = []
        var waiter: CheckedContinuation<[UInt32], Never>?
    }

    private let state = Mutex(State())

    func record(_ code: UInt32) {
        let waiter = state.withLock { state -> CheckedContinuation<[UInt32], Never>? in
            state.events.append(code)
            guard state.events.count >= 2, let current = state.waiter else {
                return nil
            }
            state.waiter = nil
            return current
        }
        if let waiter {
            let events = state.withLock { $0.events }
            waiter.resume(returning: events)
        }
    }

    func waitForTwo() async -> [UInt32] {
        await withTaskCancellationHandler {
            await withCheckedContinuation { continuation in
                let ready = state.withLock { state -> [UInt32]? in
                    if state.events.count >= 2 {
                        return state.events
                    }
                    state.waiter = continuation
                    return nil
                }
                if let ready {
                    continuation.resume(returning: ready)
                }
            }
        } onCancel: {
            let waiter = state.withLock { state -> CheckedContinuation<[UInt32], Never>? in
                let current = state.waiter
                state.waiter = nil
                return current
            }
            if let waiter {
                waiter.resume(returning: [])
            }
        }
    }

    func waitWithTimeout(nanoseconds: UInt64) async -> [UInt32] {
        await withTaskGroup(of: [UInt32].self) { group in
            group.addTask {
                await self.waitForTwo()
            }
            group.addTask {
                try? await Task.sleep(nanoseconds: nanoseconds)
                return []
            }
            let result = await group.next() ?? []
            group.cancelAll()
            return result
        }
    }
}

@MainActor
@Test
func systemPreferencesObserverDeliversAppearanceAndAccessibilityChanges() async {
    let probe = PreferenceEventProbe()
    let observer = SystemPreferencesObserver(changeHandler: { code in
        probe.record(code)
    })
    defer {
        observer.stop()
    }
    DistributedNotificationCenter.default().postNotificationName(
        Notification.Name("AppleInterfaceThemeChangedNotification"),
        object: nil,
        userInfo: nil,
        deliverImmediately: true
    )
    NSWorkspace.shared.notificationCenter.post(
        name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification,
        object: nil
    )
    let events = await probe.waitWithTimeout(nanoseconds: 2_000_000_000)
    #expect(events.contains(UInt32(PROPHESEE_APPKIT_PREFERENCES_APPEARANCE_CHANGED)))
    #expect(events.contains(UInt32(PROPHESEE_APPKIT_PREFERENCES_ACCESSIBILITY_CHANGED)))
}

private func withCStringPointer<T>(_ value: String, _ body: (UnsafePointer<CChar>) -> T) -> T {
    value.withCString { pointer in
        body(pointer)
    }
}

private func withCStringPointers<T>(
    _ first: String,
    _ second: String,
    _ body: (UnsafePointer<CChar>, UnsafePointer<CChar>) -> T
) -> T {
    first.withCString { firstPointer in
        second.withCString { secondPointer in
            body(firstPointer, secondPointer)
        }
    }
}

@MainActor
@Test
func panelBridgeRejectsInvalidRequestsBeforePresenting() {
    let callback: @convention(c) (Int32, UnsafePointer<CChar>?) -> Void = { _, _ in }
    #expect(prophesee_appkit_present_open_panel(0, 0, 0, callback) == PROPHESEE_APPKIT_PANEL_INVALID_REQUEST)
    let saveStatus = withCStringPointer("folder/file.mcap") { filename in
        prophesee_appkit_present_save_panel(0, filename, callback)
    }
    #expect(saveStatus == PROPHESEE_APPKIT_PANEL_INVALID_REQUEST)
    #expect(PanelPolicy.completion(accepted: true, selectedPath: "/tmp/a\0b") == .selectionMissing)
}

@Test
func panelPresentationRejectsOffMainThread() async {
    let results = await Task.detached {
        let callback: @convention(c) (Int32, UnsafePointer<CChar>?) -> Void = { _, _ in }
        let openStatus = prophesee_appkit_present_open_panel(0, 1, 0, callback)
        let saveStatus = withCStringPointer("capture.mcap") { filename in
            prophesee_appkit_present_save_panel(0, filename, callback)
        }
        return (openStatus, saveStatus)
    }.value
    #expect(results.0 == PROPHESEE_APPKIT_PANEL_NOT_MAIN_THREAD)
    #expect(results.1 == PROPHESEE_APPKIT_PANEL_NOT_MAIN_THREAD)
}

@MainActor
@Test
func menuBridgeValidatesPointersRootsAndActionCodes() {
    _ = prophesee_appkit_menu_discard()
    var root: Int32 = -1
    #expect(prophesee_appkit_menu_begin(menuCallback) == PROPHESEE_APPKIT_MENU_OK)
    #expect(prophesee_appkit_menu_begin(menuCallback) == PROPHESEE_APPKIT_MENU_ALREADY_ACTIVE)
    let addRoot = withCStringPointer("File") { title in
        prophesee_appkit_menu_add_root(title, &root)
    }
    #expect(addRoot == PROPHESEE_APPKIT_MENU_OK)
    #expect(root == 0)
    #expect(prophesee_appkit_menu_add_root(nil, &root) == PROPHESEE_APPKIT_MENU_INVALID_ARGUMENT)
    let addRootNil = withCStringPointer("Window") { title in
        prophesee_appkit_menu_add_root(title, nil)
    }
    #expect(addRootNil == PROPHESEE_APPKIT_MENU_INVALID_ARGUMENT)
    let addItem = withCStringPointers("Start", "s") { title, key in
        prophesee_appkit_menu_add_item(
            root,
            title,
            key,
            PROPHESEE_APPKIT_MENU_MODIFIER_COMMAND,
            1
        )
    }
    #expect(addItem == PROPHESEE_APPKIT_MENU_OK)
    let badAction = withCStringPointer("Missing") { title in
        prophesee_appkit_menu_add_item(root, title, nil, 0, -1)
    }
    #expect(badAction == PROPHESEE_APPKIT_MENU_INVALID_ARGUMENT)
    let badRoot = withCStringPointer("Missing") { title in
        prophesee_appkit_menu_add_item(-1, title, nil, 0, 1)
    }
    #expect(badRoot == PROPHESEE_APPKIT_MENU_INVALID_ROOT)
    #expect(prophesee_appkit_menu_add_item(root, nil, nil, 0, 0) == PROPHESEE_APPKIT_MENU_OK)
    #expect(prophesee_appkit_menu_discard() == PROPHESEE_APPKIT_MENU_OK)
    #expect(prophesee_appkit_menu_discard() == PROPHESEE_APPKIT_MENU_NOT_ACTIVE)
}

@MainActor
@Test
func keepAwakeBridgeAcquiresReleasesAndRejectsDuplicateHolds() {
    _ = prophesee_appkit_keep_awake_release()
    let acquired = withCStringPointer("Bridge test") { reason in
        prophesee_appkit_keep_awake_acquire(reason, 1)
    }
    let duplicate = withCStringPointer("Bridge test") { reason in
        prophesee_appkit_keep_awake_acquire(reason, 1)
    }
    #expect(acquired == PROPHESEE_APPKIT_KEEP_AWAKE_ACQUIRED)
    #expect(duplicate == PROPHESEE_APPKIT_KEEP_AWAKE_ALREADY_HELD)
    #expect(prophesee_appkit_keep_awake_release() == PROPHESEE_APPKIT_KEEP_AWAKE_RELEASED)
    #expect(prophesee_appkit_keep_awake_release() == PROPHESEE_APPKIT_KEEP_AWAKE_NOT_HELD)
}
