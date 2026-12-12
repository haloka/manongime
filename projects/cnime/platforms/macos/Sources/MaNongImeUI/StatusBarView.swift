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

    /// Transparent readout image for boost after-images when `glassMode` is off.
    public var speedBoostImage: CGImage? {
        didSet { needsDisplay = true }
    }

    /// 字/分 (or 区间) beside the digits, in the meter's own colour; nil for the dot matrix.
    public var speedLabel: (text: String, color: NSColor)? {
        didSet { needsDisplay = true }
    }

    /// The "字/分" switch (settings): off, the meter shows only its digits and narrows to fit.
    public var showsSpeedUnit = true {
        didSet { needsDisplay = true }
    }

    /// 0...1 through the "加速" after-images (`SpeedReadoutMotion`), nil when none.
    public var speedBoostPhase: CGFloat? {
        didSet { if oldValue != speedBoostPhase { needsDisplay = true } }
    }

    /// 0...1 through the glow for beating today's best, nil when none.
    public var speedRecordPhase: CGFloat? {
        didSet { if oldValue != speedRecordPhase { needsDisplay = true } }
    }

    public var onAction: ((Action) -> Void)?
    public var onContextMenu: ((NSEvent) -> Void)?
    public var onDragMoved: ((NSPoint) -> Void)?
    public var onDragEnded: (() -> Void)?

    /// Drawn inside an `NSGlassEffectView` (macOS 26+): no opaque surface or border of its own,
    /// capsule-shaped pills, so the system glass shows through.
    public var glassMode = false {
        didSet { needsDisplay = true }
    }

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

    // One layout drives both the panel size and the drawing, so the two can never drift apart
    // (they used to: the size assumed 30/84 pt items that were drawn 26–28/80 pt wide, leaving
    // ~27 pt of empty space on the right).
    private static let barHeight: CGFloat = 34
    private static let edgePadding: CGFloat = 8
    private static let itemHeight: CGFloat = 24
    private static let brandWidth: CGFloat = 26
    private static let brandGap: CGFloat = 6
    private static let pillWidth: CGFloat = 28
    private static let modeTextWidth: CGFloat = 44
    private static let speedWidth: CGFloat = 80
    /// The meter without its 字/分 label (the Rust readout's `NARROW_READOUT_WIDTH`).
    private static let narrowSpeedWidth: CGFloat = 50
    private static let punctuationWidth: CGFloat = 28
    /// Space on each side of the thin line between groups (mode | meter | tools), as on Windows.
    private static let separatorGap: CGFloat = 5
    /// Where the 字/分 label starts inside the meter, after the three digits (as on Windows).
    private static let speedLabelInset: CGFloat = 43
    private static let gearWidth: CGFloat = 26
    private static let itemGap: CGFloat = 4

    private struct Layout {
        var brand: NSRect
        var items: [(action: Action, rect: NSRect, label: String, active: Bool)]
        var speed: NSRect?
        var separators: [CGFloat]
        var width: CGFloat
    }

    /// The Windows status bar's arrangement in the Mac style: brand | 中/英 | meter | 。 (and the
    /// optional settings button). Full/half width and simplified/traditional are in the menu and
    /// the settings window instead of on the bar.
    private static func layout(for snap: MacStatusBarSnapshot, showsSpeedUnit: Bool) -> Layout {
        let y = (barHeight - itemHeight) / 2
        var x = edgePadding
        let brand = NSRect(x: x, y: y, width: brandWidth, height: itemHeight)
        x = brand.maxX
        var items: [(action: Action, rect: NSRect, label: String, active: Bool)] = []
        var speed: NSRect?
        var separators: [CGFloat] = []

        func place(_ width: CGFloat, gap: CGFloat = itemGap) -> NSRect {
            let r = NSRect(x: x + gap, y: y, width: width, height: itemHeight)
            x = r.maxX
            return r
        }
        func separate() {
            separators.append(x + separatorGap)
            x += separatorGap * 2 + 1
        }

        // The brand badge folds the bar to just itself and unfolds it again.
        items.append((.toggleCollapse, brand, "", false))
        if !snap.collapsed {
            let hasMode = snap.showModeIcon || snap.showModeText
            let hasTools = snap.showPunctuation || snap.showSettingsButton
            if hasMode {
                let title = snap.showModeText
                    ? (snap.chineseMode ? "拼音" : "英文")
                    : (snap.chineseMode ? "中" : "英")
                let r = place(snap.showModeText ? modeTextWidth : pillWidth, gap: brandGap)
                items.append((.toggleChinese, r, title, snap.chineseMode))
                if snap.speedometer || hasTools { separate() }
            } else if snap.speedometer || hasTools {
                x += brandGap - itemGap
            }
            if snap.speedometer {
                let speedSlotWidth: CGFloat = (showsSpeedUnit || snap.speedIsMatrix) ? speedWidth : narrowSpeedWidth
                let r = place(speedSlotWidth, gap: hasMode ? 0 : itemGap)
                speed = r
                items.append((.showSpeedPopover(r), r, "", false))
                if hasTools { separate() }
            }
            let afterSeparator = hasMode || snap.speedometer
            if snap.showPunctuation {
                // One mark for the current punctuation (。 Chinese, . English); the pill stays neutral.
                let r = place(punctuationWidth, gap: afterSeparator ? 0 : itemGap)
                items.append((.togglePunctuation, r, snap.chinesePunctuation ? "。" : ".", false))
            }
            if snap.showSettingsButton {
                let gap: CGFloat = (afterSeparator && !snap.showPunctuation) ? 0 : itemGap
                items.append((.openMenu, place(gearWidth, gap: gap), "⚙", false))
            }
        }
        return Layout(brand: brand, items: items, speed: speed, separators: separators, width: ceil(x + edgePadding))
    }

    public func preferredSize() -> NSSize {
        guard let snap = snapshot else {
            return NSSize(width: 240, height: Self.barHeight)
        }
        return NSSize(width: Self.layout(for: snap, showsSpeedUnit: showsSpeedUnit).width, height: Self.barHeight)
    }

    public override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        guard bounds.width > 2, bounds.height > 2,
              let ctx = NSGraphicsContext.current?.cgContext,
              let snap = snapshot,
              let tok = tokens else {
            return
        }

        let layout = Self.layout(for: snap, showsSpeedUnit: showsSpeedUnit)
        buttons = layout.items

        let rect = bounds.insetBy(dx: 0.5, dy: 0.5)
        let corner: CGFloat = glassMode
            ? rect.height / 2
            : clampedRadius(min(14.0, max(4.0, CGFloat(tok.cornerRadiusPt))), for: rect)
        let outer = CGPath(roundedRect: rect, cornerWidth: corner, cornerHeight: corner, transform: nil)
        let pillRadius: CGFloat = glassMode ? Self.itemHeight / 2 : 6

        ctx.saveGState()
        ctx.addPath(outer)
        ctx.clip()
        if !glassMode {
            ctx.setFillColor(tok.surface.nsColor.cgColor)
            ctx.fill(rect)
        }

        // 1. Brand capsule ("码" / drag handle, click expands when collapsed)
        let brandRect = layout.brand
        let brandR = clampedRadius(pillRadius, for: brandRect)
        let brandPath = CGPath(roundedRect: brandRect, cornerWidth: brandR, cornerHeight: brandR, transform: nil)
        ctx.saveGState()
        ctx.addPath(brandPath)
        ctx.setFillColor(tok.selectedStart.nsColor.cgColor)
        ctx.fillPath()
        ctx.restoreGState()
        drawCenteredText("码", in: brandRect, color: tok.selectedText.nsColor, size: 12, bold: true)

        // The wide meter's bar runs nearly edge to edge: a full capsule would clip its ends.
        let speedRadius: CGFloat = glassMode ? 7 : 5
        if glassMode, let sRect = layout.speed {
            // Same quiet fill as the other items, so the meter reads as part of the bar.
            let capsule = clampedRadius(speedRadius, for: sRect)
            ctx.saveGState()
            ctx.addPath(CGPath(roundedRect: sRect, cornerWidth: capsule, cornerHeight: capsule, transform: nil))
            ctx.setFillColor(tok.text.nsColor.withAlphaComponent(0.06).cgColor)
            ctx.fillPath()
            ctx.restoreGState()
        }
        if let sRect = layout.speed, let img = speedPanelImage {
            let sR = clampedRadius(speedRadius, for: sRect)
            let sPath = CGPath(roundedRect: sRect, cornerWidth: sR, cornerHeight: sR, transform: nil)
            ctx.saveGState()
            ctx.addPath(sPath)
            ctx.clip()
            if !glassMode && snap.speedIsMatrix {
                // Keep dot-matrix background dark blue (`MATRIX_PANEL`) around aspect-fitted dots.
                ctx.setFillColor(NSColor(srgbRed: 0x07 / 255.0, green: 0x0E / 255.0, blue: 0x22 / 255.0, alpha: 1.0).cgColor)
                ctx.fill(sRect)
            }
            // CoreGraphics image draw expects upright transform under flipped view
            // On glass or dot matrix, keep the image's own proportions (the dot-matrix look is not 80 x 24).
            var drawRect = NSRect(origin: .zero, size: sRect.size)
            if (glassMode || snap.speedIsMatrix), img.width > 0, img.height > 0 {
                let fit = min(sRect.width / CGFloat(img.width), sRect.height / CGFloat(img.height))
                let w = CGFloat(img.width) * fit, h = CGFloat(img.height) * fit
                drawRect = NSRect(x: (sRect.width - w) / 2, y: (sRect.height - h) / 2, width: w, height: h)
            }
            ctx.translateBy(x: sRect.minX, y: sRect.maxY)
            ctx.scaleBy(x: 1, y: -1)
            ctx.draw(img, in: drawRect)
            if let p = speedBoostPhase, speedLabel != nil, let trailImg = glassMode ? img : speedBoostImage {
                // "加速": fading after-images trail behind the digits (clipped above the bar),
                // using a transparent digits image so non-glass skins do not smear their panel fill.
                let catchUp = 1 - CGFloat(SpeedReadoutMotion.easeOut(Double(p)))
                ctx.saveGState()
                ctx.clip(to: NSRect(x: 0, y: 5, width: sRect.width, height: max(0, sRect.height - 5)))
                for (k, alpha) in [(1, 0.34), (2, 0.2), (3, 0.1)] {
                    ctx.setAlpha(CGFloat(alpha) * catchUp)
                    ctx.draw(trailImg, in: drawRect.offsetBy(dx: -CGFloat(k) * 4 * catchUp, dy: 0))
                }
                ctx.restoreGState()
            }
            ctx.restoreGState()
            if showsSpeedUnit, let label = speedLabel {
                let font = FontCatalog.resolveFont(family: tok.fontFamily, size: 10.5, weight: .semibold)
                let area = NSRect(
                    x: sRect.minX + Self.speedLabelInset,
                    y: sRect.minY + 1,
                    width: sRect.width - Self.speedLabelInset - 3,
                    height: 19
                )
                let attrs: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: label.color]
                let size = (label.text as NSString).size(withAttributes: attrs)
                (label.text as NSString).draw(
                    at: NSPoint(x: area.midX - size.width / 2, y: area.midY - size.height / 2),
                    withAttributes: attrs
                )
            }
            if let label = speedLabel {
                drawSpeedEffects(in: sRect, clip: sPath, color: label.color, ctx: ctx)
            }
        }

        // Draw interactive pills
        for sx in layout.separators {
            let h: CGFloat = 14
            ctx.setFillColor(tok.text.nsColor.withAlphaComponent(glassMode ? 0.18 : 0.14).cgColor)
            ctx.fill(NSRect(x: sx, y: (bounds.height - h) / 2, width: 1, height: h))
        }

        for (idx, item) in buttons.enumerated() where !item.label.isEmpty {
            let hover = hoveredIndex == idx
            let fill: NSColor
            if glassMode {
                fill = item.active
                    ? tok.selectedStart.nsColor.withAlphaComponent(0.18)
                    : tok.text.nsColor.withAlphaComponent(hover ? 0.14 : 0.06)
            } else {
                fill = item.active
                    ? tok.selectedStart.nsColor.withAlphaComponent(0.14)
                    : (hover ? tok.mutedText.nsColor.withAlphaComponent(0.12) : tok.headerSurface.nsColor.withAlphaComponent(0.75))
            }
            let bR = clampedRadius(pillRadius, for: item.rect)
            let bPath = CGPath(roundedRect: item.rect, cornerWidth: bR, cornerHeight: bR, transform: nil)
            ctx.saveGState()
            ctx.addPath(bPath)
            ctx.setFillColor(fill.cgColor)
            ctx.fillPath()
            ctx.restoreGState()
            let textColor = item.active ? tok.selectedStart.nsColor : tok.text.nsColor
            if case .togglePunctuation = item.action {
                drawPunctuationMark(item.label, in: item.rect, color: textColor)
            } else {
                drawCenteredText(item.label, in: item.rect, color: textColor, size: 12, bold: item.active)
            }
        }

        ctx.restoreGState()

        if !glassMode {
            ctx.saveGState()
            ctx.addPath(outer)
            ctx.setStrokeColor(tok.border.nsColor.cgColor)
            ctx.setLineWidth(1.0)
            ctx.strokePath()
            ctx.restoreGState()
        }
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

    /// The record glow over the meter's bar; geometry follows the Rust readout
    /// (`speed_readout.rs`: digits from x 4, or 7 when narrow, bar at y 21 / 20.5).
    private func drawSpeedEffects(in sRect: NSRect, clip: CGPath, color: NSColor, ctx: CGContext) {
        guard speedRecordPhase != nil else { return }
        let narrow = sRect.width < Self.speedWidth - 1
        ctx.saveGState()
        ctx.addPath(clip)
        ctx.clip()

        if let p = speedRecordPhase {
            let bar = narrow
                ? NSRect(x: sRect.minX + 8, y: sRect.minY + 20.5, width: 34, height: 2)
                : NSRect(x: sRect.minX + 4, y: sRect.minY + 21, width: 72, height: 2)
            // A soft glow around the bar, swelling and fading twice...
            let pulse = abs(sin(.pi * 2 * p)) * (1 - p * 0.5)
            let glow = bar.insetBy(dx: -1.5, dy: -1.5)
            ctx.setFillColor(color.withAlphaComponent(0.35 * pulse).cgColor)
            ctx.addPath(CGPath(roundedRect: glow, cornerWidth: glow.height / 2, cornerHeight: glow.height / 2, transform: nil))
            ctx.fillPath()
            // ...and a bright glint running along it once.
            let glintWidth: CGFloat = 16
            let x = bar.minX - glintWidth + (bar.width + glintWidth) * CGFloat(SpeedReadoutMotion.easeOut(Double(min(p * 1.6, 1))))
            ctx.saveGState()
            ctx.addPath(CGPath(roundedRect: bar.insetBy(dx: 0, dy: -0.5), cornerWidth: 1.5, cornerHeight: 1.5, transform: nil))
            ctx.clip()
            let colors = [NSColor.white.withAlphaComponent(0).cgColor,
                          NSColor.white.withAlphaComponent(0.95).cgColor,
                          NSColor.white.withAlphaComponent(0).cgColor] as CFArray
            if let gradient = CGGradient(colorsSpace: CGColorSpaceCreateDeviceRGB(), colors: colors, locations: [0, 0.5, 1]) {
                ctx.drawLinearGradient(gradient, start: CGPoint(x: x, y: bar.midY), end: CGPoint(x: x + glintWidth, y: bar.midY), options: [])
            }
            ctx.restoreGState()
        }
        ctx.restoreGState()
    }

    /// A lone 。 or . sits low and to one side of its advance; centre its ink horizontally and
    /// keep it on the line the other labels share, so it still reads as a full stop.
    private func drawPunctuationMark(_ mark: String, in rect: NSRect, color: NSColor) {
        let font = NSFont.systemFont(ofSize: 16, weight: .semibold)
        let attrs: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: color]
        let text = NSAttributedString(string: mark, attributes: attrs)
        let ink = text.boundingRect(with: .zero, options: [.usesLineFragmentOrigin, .usesDeviceMetrics])
        let line = (mark as NSString).size(withAttributes: [.font: NSFont.systemFont(ofSize: 12)])
        // Baseline of a 12 pt label centred in the pill, as for 中 / 码.
        let baseline = rect.midY - line.height / 2 + NSFont.systemFont(ofSize: 12).ascender
        text.draw(at: NSPoint(x: rect.midX - ink.midX, y: baseline - font.ascender))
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
