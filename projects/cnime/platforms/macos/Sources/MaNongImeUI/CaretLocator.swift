import AppKit
import InputMethodKit

public enum CaretLocator {
    /// 3-tier macOS cursor rectangle lookup returning AppKit global screen coordinates:
    /// 1) IMK `attributes(forCharacterIndex:lineHeightRectangle:)`
    /// 2) IMK `firstRect(forCharacterRange:actualRange:)`
    /// 3) Active mouse / key window bottom-left fallback when Electron/legacy apps omit caret info.
    public static func caretRect(for client: Any?) -> NSRect {
        caretRectIfAvailable(for: client) ?? mouseFallbackRect()
    }

    /// Tiers 1 and 2 only: `nil` when the client reports no usable caret rectangle.
    public static func caretRectIfAvailable(for client: Any?) -> NSRect? {
        guard let textInput = client as? IMKTextInput else { return nil }
        var lineRect = NSRect.zero
        _ = textInput.attributes(forCharacterIndex: 0, lineHeightRectangle: &lineRect)
        if isUsableScreenRect(lineRect) {
            return normalizedCaretRect(lineRect)
        }
        let sel = textInput.selectedRange()
        let queryRange = (sel.location != NSNotFound)
            ? NSRange(location: sel.location, length: 0)
            : NSRange(location: 0, length: 0)
        var actualRange = NSRange(location: NSNotFound, length: 0)
        let firstRect = textInput.firstRect(
            forCharacterRange: queryRange,
            actualRange: &actualRange
        )
        if isUsableScreenRect(firstRect) {
            return normalizedCaretRect(firstRect)
        }
        return nil
    }

    /// Last resort: just below the mouse pointer.
    public static func mouseFallbackRect() -> NSRect {
        let mouse = NSEvent.mouseLocation
        return NSRect(x: mouse.x, y: mouse.y - 20, width: 1, height: 18)
    }

    /// Computes final panel origin clamped to the active monitor's `visibleFrame`, flipping
    /// cleanly above the caret line when insufficient vertical room remains below.
    public static func panelOrigin(
        caretRect: NSRect,
        panelSize: NSSize,
        screens: [NSScreen] = NSScreen.screens,
        mainScreen: NSScreen? = NSScreen.main
    ) -> NSPoint {
        let caretCenter = NSPoint(x: caretRect.midX, y: caretRect.midY)
        let targetScreen = screens.first(where: { NSPointInRect(caretCenter, $0.frame) })
            ?? screens.first(where: { $0.frame.intersects(caretRect) })
            ?? mainScreen
            ?? screens.first
        guard let visible = targetScreen?.visibleFrame else {
            return NSPoint(x: caretRect.minX, y: caretRect.minY - panelSize.height - 6)
        }
        return panelOrigin(caretRect: caretRect, panelSize: panelSize, visibleFrame: visible)
    }

    public static func panelOrigin(
        caretRect: NSRect,
        panelSize: NSSize,
        visibleFrame visible: NSRect
    ) -> NSPoint {
        let gap: CGFloat = 6.0
        var x = caretRect.minX
        var y = caretRect.minY - panelSize.height - gap

        // Flip above caret if placing below would clip below the screen's usable visibleFrame
        if y < visible.minY + 4 {
            let aboveY = caretRect.maxY + gap
            if aboveY + panelSize.height <= visible.maxY - 4 {
                y = aboveY
            } else {
                y = visible.minY + 4
            }
        }

        // Clamp horizontally and vertically inside visibleFrame
        let maxX = max(visible.minX + 4, visible.maxX - panelSize.width - 4)
        x = min(max(x, visible.minX + 4), maxX)
        let maxY = max(visible.minY + 4, visible.maxY - panelSize.height - 4)
        y = min(max(y, visible.minY + 4), maxY)
        return NSPoint(x: round(x), y: round(y))
    }

    private static func normalizedCaretRect(_ rect: NSRect) -> NSRect {
        NSRect(
            x: rect.origin.x,
            y: rect.origin.y,
            width: max(rect.size.width, 1),
            height: max(rect.size.height, 18)
        )
    }

    private static func isUsableScreenRect(_ rect: NSRect) -> Bool {
        rect.origin.x.isFinite && rect.origin.y.isFinite
            && rect.size.width.isFinite && rect.size.height.isFinite
            && rect.size.width >= 0 && rect.size.height >= 0
            && (abs(rect.origin.x) > 0.5 || abs(rect.origin.y) > 0.5 || rect.size.height >= 4)
    }
}
