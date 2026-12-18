import PropheseeAppKitContract
import Testing
@testable import PropheseeAppKitBridge

@Test
func bridgeStatusCodesUseTheContractConstants() {
    #expect(UsbInstallStatus.installed.code == PROPHESEE_APPKIT_USB_INSTALL_INSTALLED)
    #expect(UsbInstallStatus.alreadyInstalled.code == PROPHESEE_APPKIT_USB_INSTALL_ALREADY_INSTALLED)
    #expect(UsbInstallStatus.notMainThread.code == PROPHESEE_APPKIT_USB_INSTALL_NOT_MAIN_THREAD)
    #expect(UsbInstallStatus.notificationPortFailure.code == PROPHESEE_APPKIT_USB_INSTALL_NOTIFICATION_PORT_FAILURE)
    #expect(UsbInstallStatus.notificationFailure.code == PROPHESEE_APPKIT_USB_INSTALL_NOTIFICATION_FAILURE)

    #expect(UsbRemoveStatus.removed.code == PROPHESEE_APPKIT_USB_REMOVE_REMOVED)
    #expect(UsbRemoveStatus.noWatcher.code == PROPHESEE_APPKIT_USB_REMOVE_NO_WATCHER)
    #expect(UsbRemoveStatus.notMainThread.code == PROPHESEE_APPKIT_USB_REMOVE_NOT_MAIN_THREAD)

    #expect(DisplayQueryStatus.ok.code == PROPHESEE_APPKIT_DISPLAY_OK)
    #expect(DisplayQueryStatus.unavailable.code == PROPHESEE_APPKIT_DISPLAY_UNAVAILABLE)
    #expect(DisplayQueryStatus.notMainThread.code == PROPHESEE_APPKIT_DISPLAY_NOT_MAIN_THREAD)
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
