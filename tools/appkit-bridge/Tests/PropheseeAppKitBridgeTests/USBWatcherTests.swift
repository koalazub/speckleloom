import PropheseeAppKitContract
import Testing
@testable import PropheseeAppKitBridge

@MainActor
@Test
func usbWatcherInstallAndRemoveAreIdempotent() {
    let callback: @convention(c) (Int32) -> Void = { _ in }
    _ = prophesee_appkit_remove_usb_watcher()
    #expect(prophesee_appkit_install_usb_watcher(callback) == PROPHESEE_APPKIT_USB_INSTALL_INSTALLED)
    #expect(prophesee_appkit_install_usb_watcher(callback) == PROPHESEE_APPKIT_USB_INSTALL_ALREADY_INSTALLED)
    #expect(prophesee_appkit_remove_usb_watcher() == PROPHESEE_APPKIT_USB_REMOVE_REMOVED)
    #expect(prophesee_appkit_remove_usb_watcher() == PROPHESEE_APPKIT_USB_REMOVE_NO_WATCHER)
}
