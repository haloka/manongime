import AppKit
import CnimeMacosFfi
import MaNongImeShared

/// Compact floating capsule status bar matching Windows `status_bar.rs` capsules + live RGBA speedometer.
public final class StatusBarView: NSView {
    public enum Action {
        case toggleChinese
        case toggleFullWidth
        case togglePunctuation
        case toggleTraditional
        case showSpeedPopover(NSRect)
        case toggleCollapse
        case openMenu
    }

    public var snapshot: MacStatusBarSnapshot? {
        didSet { needsDisplay = true }
    }

    public var tokens: MacSkinTokens? {
        didSet { needsDisplay = true }
    }

    public var speedPanelImage: CGImage? {
        didSet { needsDisplay = true }
    }

    public var onAction: ((Action) -> Void)?
    public var onContextMenu: ((NSEvent) -> Void)?
    public var onDragMoved: ((NSPoint) -> Void)?
    public var onDragEnded: (() -> Void)?

    private var buttons: [(action: Action, rect: NSRect, label: String, active: Bool)] = []
    private var hoveredIndex: Int?
    private var trackingAreaRef: NSTrackingArea?
    private var dragStartScreen: NSPoint?
    private var didExceedDragHysteresis = false

    public override var isFlipped: Bool { true }
    public override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    public override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let existing = trackingAreaRef {
            removeTrackingArea(existing)
        }
        let area = NSTrackingArea(
            rect: bounds,
            options: [.mouseMoved, .mouseEnteredAndExited, .activeAlways, .inVisibleRect],
            owner: self,
            userInfo: nil
        )
        addTrackingArea(area)
        trackingAreaRef = area
    }

    public override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
        wantsLayer = true
    }

    public func preferredSize() -> NSSize {
        guard let snap = snapshot else {
            return NSSize(width: 240, height: 34)
        }
        if snap.collapsed {
            return NSSize(width: 44, height: 34)
        }
        var w: CGFloat = 10 + 30 + 6 // Padding + brand badge
        if snap.showModeIcon || snap.showModeText {
            w += (snap.showModeText ? 48 : 30) + 4
        }
        w += 30 + 4 // 半/全
        if snap.showPunctuation {
            w += 30 + 4
        }
        w += 30 + 4 // 简/繁
        if snap.speedometer {
            w += 84 + 4
        }
        if snap.showSettingsButton {
            w += 28 + 4
        }
        w += 6
        return NSSize(width: ceil(w), height: 34)
    }

    public override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        guard bounds.width > 2, bounds.height > 2,
              let ctx = NSGraphicsContext.current?.cgContext,
              let snap = snapshot,
              let tok = tokens else {
            return
        }

        buttons.removeAll()

        let rect = bounds.insetBy(dx: 0.5, dy: 0.5)
        let corner: CGFloat = clampedRadius(min(14.0, max(4.0, CGFloat(tok.cornerRadiusPt))), for: rect)
        let outer = CGPath(roundedRect: rect, cornerWidth: corner, cornerHeight: corner, transform: nil)

        ctx.saveGState()
        ctx.addPath(outer)
        ctx.clip()
        ctx.setFillColor(tok.surface.nsColor.cgColor)
        ctx.fill(rect)

        var x: CGFloat = rect.minX + 8
        let midY = rect.midY

        // 1. Brand capsule ("码" / drag handle, click expands when collapsed)
        let brandRect = NSRect(x: x, y: midY - 12, width: 26, height: 24)
        let brandR = clampedRadius(6, for: brandRect)
        let brandPath = CGPath(roundedRect: brandRect, cornerWidth: brandR, cornerHeight: brandR, transform: nil)
        ctx.saveGState()
        ctx.addPath(brandPath)
        ctx.setFillColor(tok.selectedStart.nsColor.cgColor)
        ctx.fillPath()
        ctx.restoreGState()
        drawCenteredText("码", in: brandRect, color: tok.selectedText.nsColor, size: 12, bold: true)
        if snap.collapsed {
            buttons.append((.toggleCollapse, brandRect, "", false))
        }
        x = brandRect.maxX + 6

        if !snap.collapsed {
            if snap.showModeIcon || snap.showModeText {
                let title = snap.showModeText
                    ? (snap.chineseMode ? "拼音" : "英文")
                    : (snap.chineseMode ? "中" : "英")
                let w: CGFloat = snap.showModeText ? 44 : 28
                let r = NSRect(x: x, y: midY - 12, width: w, height: 24)
                buttons.append((.toggleChinese, r, title, snap.chineseMode))
                x = r.maxX + 4
            }

            let fwRect = NSRect(x: x, y: midY - 12, width: 28, height: 24)
            buttons.append((.toggleFullWidth, fwRect, snap.fullWidth ? "全" : "半", snap.fullWidth))
            x = fwRect.maxX + 4

            if snap.showPunctuation {
                let pRect = NSRect(x: x, y: midY - 12, width: 28, height: 24)
                buttons.append((.togglePunctuation, pRect, snap.chinesePunctuation ? "。" : ".", snap.chinesePunctuation))
                x = pRect.maxX + 4
            }

            let tRect = NSRect(x: x, y: midY - 12, width: 28, height: 24)
            buttons.append((.toggleTraditional, tRect, snap.traditional ? "繁" : "简", snap.traditional))
            x = tRect.maxX + 4

            if snap.speedometer {
                let sRect = NSRect(x: x, y: midY - 12, width: 80, height: 24)
                if let img = speedPanelImage {
                    let sR = clampedRadius(5, for: sRect)
                    let sPath = CGPath(roundedRect: sRect, cornerWidth: sR, cornerHeight: sR, transform: nil)
                    ctx.saveGState()
                    ctx.addPath(sPath)
                    ctx.clip()
                    // CoreGraphics image draw expects upright transform under flipped view
                    ctx.translateBy(x: sRect.minX, y: sRect.maxY)
                    ctx.scaleBy(x: 1, y: -1)
                    ctx.draw(img, in: NSRect(x: 0, y: 0, width: sRect.width, height: sRect.height))
                    ctx.restoreGState()
                }
                buttons.append((.showSpeedPopover(sRect), sRect, "", false))
                x = sRect.maxX + 4
            }

            if snap.showSettingsButton {
                let gRect = NSRect(x: x, y: midY - 12, width: 26, height: 24)
                buttons.append((.openMenu, gRect, "⚙", false))
            }
        }

        // Draw interactive pills
        for (idx, item) in buttons.enumerated() where !item.label.isEmpty {
            let hover = hoveredIndex == idx
            let fill = item.active
                ? tok.selectedStart.nsColor.withAlphaComponent(0.14)
                : (hover ? tok.mutedText.nsColor.withAlphaComponent(0.12) : tok.headerSurface.nsColor.withAlphaComponent(0.75))
            let bR = clampedRadius(6, for: item.rect)
            let bPath = CGPath(roundedRect: item.rect, cornerWidth: bR, cornerHeight: bR, transform: nil)
            ctx.saveGState()
            ctx.addPath(bPath)
            ctx.setFillColor(fill.cgColor)
            ctx.fillPath()
            ctx.restoreGState()
            let textColor = item.active ? tok.selectedStart.nsColor : tok.text.nsColor
            drawCenteredText(item.label, in: item.rect, color: textColor, size: 12, bold: item.active)
        }

        ctx.restoreGState()

        ctx.saveGState()
        ctx.addPath(outer)
        ctx.setStrokeColor(tok.border.nsColor.cgColor)
        ctx.setLineWidth(1.0)
        ctx.strokePath()
        ctx.restoreGState()
    }

    public override func mouseDown(with event: NSEvent) {
        dragStartScreen = NSEvent.mouseLocation
        didExceedDragHysteresis = false
    }

    public override func mouseDragged(with event: NSEvent) {
        guard let start = dragStartScreen else { return }
        let cur = NSEvent.mouseLocation
        let dx = cur.x - start.x
        let dy = cur.y - start.y
        if !didExceedDragHysteresis && hypot(dx, dy) >= 2.0 {
            didExceedDragHysteresis = true
        }
        if didExceedDragHysteresis {
            dragStartScreen = cur
            onDragMoved?(NSPoint(x: dx, y: dy))
        }
    }

    public override func mouseUp(with event: NSEvent) {
        if didExceedDragHysteresis {
            didExceedDragHysteresis = false
            dragStartScreen = nil
            onDragEnded?()
            return
        }
        dragStartScreen = nil
        let pt = convert(event.locationInWindow, from: nil)
        if let hit = buttons.first(where: { $0.rect.contains(pt) }) {
            onAction?(hit.action)
        }
    }

    public override func mouseMoved(with event: NSEvent) {
        let pt = convert(event.locationInWindow, from: nil)
        let hit = buttons.firstIndex(where: { $0.rect.contains(pt) })
        if hit != hoveredIndex {
            hoveredIndex = hit
            needsDisplay = true
        }
    }

    public override func mouseExited(with event: NSEvent) {
        if hoveredIndex != nil {
            hoveredIndex = nil
            needsDisplay = true
        }
    }

    public override func rightMouseDown(with event: NSEvent) {
        onContextMenu?(event)
    }

    private func clampedRadius(_ r: CGFloat, for rect: NSRect) -> CGFloat {
        min(max(0, r), min(rect.width, rect.height) / 2.0)
    }

    private func drawCenteredText(_ text: String, in rect: NSRect, color: NSColor, size: CGFloat, bold: Bool) {
        let font = NSFont.systemFont(ofSize: size, weight: bold ? .semibold : .regular)
        let s = text as NSString
        let sz = s.size(withAttributes: [.font: font])
        s.draw(
            at: NSPoint(x: rect.midX - sz.width / 2.0, y: rect.midY - sz.height / 2.0),
            withAttributes: [.font: font, .foregroundColor: color]
        )
    }
}
