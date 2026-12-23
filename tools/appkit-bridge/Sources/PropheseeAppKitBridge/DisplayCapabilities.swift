import AppKit
import Foundation

struct DisplaySize: Equatable, Sendable {
    let width: UInt32
    let height: UInt32
}

struct DisplayCapabilities: Equatable, Sendable {
    let maximumFramesPerSecond: UInt32
    let nativeSize: DisplaySize
    let visiblePoints: DisplaySize
}

enum DisplayQueryError: Error, Equatable, Sendable {
    case notMainThread
    case unavailable
    case invalidArgument
    case noDisplayTarget
}

extension DisplayQueryStatus {
    init(displayError: DisplayQueryError) {
        switch displayError {
        case .notMainThread:
            self = .notMainThread
        case .unavailable:
            self = .unavailable
        case .invalidArgument:
            self = .invalidArgument
        case .noDisplayTarget:
            self = .noDisplayTarget
        }
    }
}

enum DisplayNumeric {
    static let maximumFramesPerSecond: UInt32 = 240
    static let maximumDimension = Double(UInt32.max)

    static func clampedFramesPerSecond(_ raw: Int) -> UInt32? {
        guard raw > 0 else {
            return nil
        }
        let bounded = min(raw, Int(maximumFramesPerSecond))
        guard bounded > 0 else {
            return nil
        }
        return UInt32(bounded)
    }

    static func clampedDimension(_ raw: Double) -> UInt32? {
        guard raw.isFinite, raw > 0 else {
            return nil
        }
        let rounded = raw.rounded()
        guard rounded.isFinite, rounded > 0 else {
            return nil
        }
        if rounded >= maximumDimension {
            return UInt32.max
        }
        let value = UInt32(rounded)
        return value > 0 ? value : nil
    }

    static func scaledPixels(points: Double, scale: Double) -> UInt32? {
        guard points.isFinite, scale.isFinite, points > 0, scale > 0 else {
            return nil
        }
        let pixels = points * scale
        guard pixels.isFinite else {
            return nil
        }
        return clampedDimension(pixels)
    }
}

enum DisplayRefreshPolicy {
    static let maximumFramesPerSecond: UInt32 = 240
    static let defaultFramesPerSecond: UInt32 = 60

    static func effectiveRefreshRate(requestedHz: UInt32, panelMaxHz: UInt32) -> UInt32 {
        let cappedPanel: UInt32
        if panelMaxHz == 0 {
            cappedPanel = defaultFramesPerSecond
        } else if panelMaxHz > maximumFramesPerSecond {
            cappedPanel = maximumFramesPerSecond
        } else {
            cappedPanel = panelMaxHz
        }
        if requestedHz == 0 {
            return cappedPanel
        }
        return min(requestedHz, cappedPanel)
    }

    static func effectiveRefreshRate(requestedHz: UInt32, rawPanelMaxHz: Int) -> UInt32 {
        let panelMaxHz: UInt32
        if rawPanelMaxHz <= 0 {
            panelMaxHz = 0
        } else if rawPanelMaxHz >= Int(maximumFramesPerSecond) {
            panelMaxHz = maximumFramesPerSecond
        } else {
            panelMaxHz = UInt32(clamping: rawPanelMaxHz)
        }
        return effectiveRefreshRate(requestedHz: requestedHz, panelMaxHz: panelMaxHz)
    }
}

extension DisplayCapabilities {
    static func resolve(
        rawFramesPerSecond: Int,
        backingScale: Double,
        frameWidthPoints: Double,
        frameHeightPoints: Double,
        visibleWidthPoints: Double,
        visibleHeightPoints: Double
    ) -> Result<DisplayCapabilities, DisplayQueryError> {
        guard let framesPerSecond = DisplayNumeric.clampedFramesPerSecond(rawFramesPerSecond) else {
            return .failure(.unavailable)
        }
        guard let nativeWidth = DisplayNumeric.scaledPixels(
            points: frameWidthPoints,
            scale: backingScale
        ),
        let nativeHeight = DisplayNumeric.scaledPixels(
            points: frameHeightPoints,
            scale: backingScale
        ),
        let visibleWidth = DisplayNumeric.clampedDimension(visibleWidthPoints),
        let visibleHeight = DisplayNumeric.clampedDimension(visibleHeightPoints) else {
            return .failure(.unavailable)
        }
        return .success(
            DisplayCapabilities(
                maximumFramesPerSecond: framesPerSecond,
                nativeSize: DisplaySize(width: nativeWidth, height: nativeHeight),
                visiblePoints: DisplaySize(width: visibleWidth, height: visibleHeight)
            )
        )
    }
}

@MainActor
enum DisplayQuery {
    static func primaryCapabilities() -> Result<DisplayCapabilities, DisplayQueryError> {
        guard let screen = NSScreen.screens.first else {
            return .failure(.noDisplayTarget)
        }
        return capabilities(for: screen)
    }

    static func capabilities(for screen: NSScreen) -> Result<DisplayCapabilities, DisplayQueryError> {
        let frame = screen.frame.size
        let visible = screen.visibleFrame.size
        return DisplayCapabilities.resolve(
            rawFramesPerSecond: screen.maximumFramesPerSecond,
            backingScale: Double(screen.backingScaleFactor),
            frameWidthPoints: Double(frame.width),
            frameHeightPoints: Double(frame.height),
            visibleWidthPoints: Double(visible.width),
            visibleHeightPoints: Double(visible.height)
        )
    }

    static func capabilities(for window: NSWindow) -> Result<DisplayCapabilities, DisplayQueryError> {
        guard let screen = window.screen else {
            return .failure(.noDisplayTarget)
        }
        return capabilities(for: screen)
    }

    static func capabilities(
        forDisplayIdentifier identifier: UInt32
    ) -> Result<DisplayCapabilities, DisplayQueryError> {
        guard identifier != 0 else {
            return .failure(.invalidArgument)
        }
        guard let screen = NSScreen.screens.first(where: {
            displayIdentifier(for: $0) == identifier
        }) else {
            return .failure(.noDisplayTarget)
        }
        return capabilities(for: screen)
    }

    static func refreshTarget(
        for screen: NSScreen,
        requestedHz: UInt32
    ) -> Result<UInt32, DisplayQueryError> {
        .success(
            DisplayRefreshPolicy.effectiveRefreshRate(
                requestedHz: requestedHz,
                rawPanelMaxHz: screen.maximumFramesPerSecond
            )
        )
    }

    static func primaryRefreshTarget(
        requestedHz: UInt32
    ) -> Result<UInt32, DisplayQueryError> {
        guard let screen = NSScreen.screens.first else {
            return .failure(.noDisplayTarget)
        }
        return refreshTarget(for: screen, requestedHz: requestedHz)
    }

    static func refreshTarget(
        forDisplayIdentifier identifier: UInt32,
        requestedHz: UInt32
    ) -> Result<UInt32, DisplayQueryError> {
        guard identifier != 0 else {
            return .failure(.invalidArgument)
        }
        guard let screen = NSScreen.screens.first(where: {
            displayIdentifier(for: $0) == identifier
        }) else {
            return .failure(.noDisplayTarget)
        }
        return refreshTarget(for: screen, requestedHz: requestedHz)
    }

    static func refreshTarget(
        forWindowNumber number: Int64,
        requestedHz: UInt32
    ) -> Result<UInt32, DisplayQueryError> {
        guard number > 0, let windowNumber = Int(exactly: number) else {
            return .failure(.invalidArgument)
        }
        guard let application = NSApp,
              let window = application.window(withWindowNumber: windowNumber) else {
            return .failure(.noDisplayTarget)
        }
        guard let screen = window.screen else {
            return .failure(.noDisplayTarget)
        }
        return refreshTarget(for: screen, requestedHz: requestedHz)
    }

    static func capabilities(
        forWindowNumber number: Int64
    ) -> Result<DisplayCapabilities, DisplayQueryError> {
        guard number > 0, let windowNumber = Int(exactly: number) else {
            return .failure(.invalidArgument)
        }
        guard let application = NSApp else {
            return .failure(.noDisplayTarget)
        }
        guard let window = application.window(withWindowNumber: windowNumber) else {
            return .failure(.noDisplayTarget)
        }
        return capabilities(for: window)
    }

    static func displayIdentifier(for screen: NSScreen) -> UInt32? {
        guard let number = screen.deviceDescription[
            NSDeviceDescriptionKey("NSScreenNumber")
        ] as? NSNumber else {
            return nil
        }
        let raw = number.int64Value
        guard raw > 0, raw <= Int64(UInt32.max) else {
            return nil
        }
        return UInt32(clamping: raw)
    }
}
