import AppKit
import Foundation
import PropheseeAppKitContract

@c public func prophesee_appkit_main_display_max_fps() -> UInt32 {
    guard Thread.isMainThread, let screen = NSScreen.main else { return 0 }
    return UInt32(screen.maximumFramesPerSecond)
}

@c public func prophesee_appkit_main_display_native_size(
    _ width: UnsafeMutablePointer<UInt32>?,
    _ height: UnsafeMutablePointer<UInt32>?
) -> Int32 {
    guard Thread.isMainThread else {
        return PROPHESEE_APPKIT_DISPLAY_NOT_MAIN_THREAD
    }
    guard let screen = NSScreen.main else {
        return PROPHESEE_APPKIT_DISPLAY_UNAVAILABLE
    }
    let scale = screen.backingScaleFactor
    let size = screen.frame.size
    width?.pointee = UInt32((size.width * scale).rounded())
    height?.pointee = UInt32((size.height * scale).rounded())
    return PROPHESEE_APPKIT_DISPLAY_OK
}

@c public func prophesee_appkit_main_display_visible_points(
    _ width: UnsafeMutablePointer<UInt32>?,
    _ height: UnsafeMutablePointer<UInt32>?
) -> Int32 {
    guard Thread.isMainThread else {
        return PROPHESEE_APPKIT_DISPLAY_NOT_MAIN_THREAD
    }
    guard let screen = NSScreen.main else {
        return PROPHESEE_APPKIT_DISPLAY_UNAVAILABLE
    }
    let size = screen.visibleFrame.size
    width?.pointee = UInt32(size.width.rounded())
    height?.pointee = UInt32(size.height.rounded())
    return PROPHESEE_APPKIT_DISPLAY_OK
}
