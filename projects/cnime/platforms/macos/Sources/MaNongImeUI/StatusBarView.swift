import AppKit
import CnimeMacosFfi
import MaNongImeShared

/// Compact floating capsule status bar matching Windows `status_bar.rs` three-tier morphs
/// (56×34pt micro-bean, streamlined capsule, and signature 7-segment LED speedometer capsule).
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
    /// Reports when the pointer enters/leaves the speedometer slot (`nil` on leave/drag/click).
    public var onSpeedHoverChanged: ((NSRect?) -> Void)?

    /// Drawn inside an `NSGlassEffectView` (macOS 26+): no opaque surface or border of its own,
    /// capsule-shaped pills, so the system glass shows through.
    public var glassMode = false {
        didSet { needsDisplay = true }
    }

    private enum PillKind {
        case modeBadge(chinese: Bool)
        case punctuation
        case menuTrigger
    }

    private struct ButtonItem {
        var action: Action
        var rect: NSRect
        var label: String
        var kind: PillKind?
    }

    private var buttons: [ButtonItem] = []
    private var currentSpeedRect: NSRect?
    private var isHoveringSpeed = false
    private var hoveredIndex: Int?
    private var trackingAreaRef: NSTrackingArea?
    private var dragStartScreen: NSPoint?
    private var didExceedDragHysteresis = false
    private var pendingCollapsedToggle: DispatchWorkItem?

    public override var isFlipped: Bool { true }
    public override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    deinit {
        pendingCollapsedToggle?.cancel()
    }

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

    // One layout drives both the panel size and the drawing, so the two can never drift apart.
    public static let expandedHeight: CGFloat = 36
    public static let collapsedHeight: CGFloat = 34
    private static let edgePadding: CGFloat = 8
    private static let itemHeight: CGFloat = 24
    private static let brandWidth: CGFloat = 24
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
    private static let menuTriggerWidth: CGFloat = 26
    private static let itemGap: CGFloat = 4

    // Morph A · 极简微豆 (`34pt` tall): `[🐼 + 中/EN]` + optional compact mini speedometer
    private static let beanPadWithBadge: CGFloat = 6
    private static let beanPadSingle: CGFloat = 8
    private static let beanBrandSize: CGFloat = 20
    private static let beanGap: CGFloat = 4
    private static let beanBadgeSize: CGFloat = 20
    private static let compactSpeedWidth: CGFloat = 42
    private static let compactMatrixSpeedWidth: CGFloat = 56
    private static let compactSpeedHeight: CGFloat = 24

    private struct Layout {
        var brand: NSRect
        var items: [ButtonItem]
        var speed: NSRect?
        var separators: [CGFloat]
        var size: NSSize
    }

    /// Three-tier morph layout matching Windows `status_bar.rs`:
    /// - Morph A (`collapsed == true`): `[🐼 + 中/EN + compact mini speed]` when `speedometer` is on,
    ///   or `56 × 34pt` micro-bean `[🐼 + 中/EN]` (`36 × 34pt` if mode hidden) when `speedometer` is off.
    /// - Morph B (`!collapsed && !speedometer`): streamlined capsule (`36pt` high)
    /// - Morph C (`!collapsed && speedometer`): signature 7-segment LED capsule (`36pt` high)
    private static func layout(for snap: MacStatusBarSnapshot, showsSpeedUnit: Bool) -> Layout {
        if snap.collapsed {
            let hasMode = snap.showModeIcon || snap.showModeText
            let pad = (hasMode || snap.speedometer) ? beanPadWithBadge : beanPadSingle
            let y = (collapsedHeight - beanBrandSize) / 2
            let brand = NSRect(x: pad, y: y, width: beanBrandSize, height: beanBrandSize)
            var items: [ButtonItem] = []
            var cursor = brand.maxX
            if hasMode {
                let badgeRect = NSRect(
                    x: cursor + beanGap,
                    y: (collapsedHeight - beanBadgeSize) / 2,
                    width: beanBadgeSize,
                    height: beanBadgeSize
                )
                let label = snap.chineseMode ? "中" : "EN"
                items.append(ButtonItem(
                    action: .toggleChinese,
                    rect: badgeRect,
                    label: label,
                    kind: .modeBadge(chinese: snap.chineseMode)
                ))
                cursor = badgeRect.maxX
            }
            var speed: NSRect?
            if snap.speedometer {
                let sw = snap.speedIsMatrix ? compactMatrixSpeedWidth : compactSpeedWidth
                let sRect = NSRect(
                    x: cursor + beanGap,
                    y: (collapsedHeight - compactSpeedHeight) / 2,
                    width: sw,
                    height: compactSpeedHeight
                )
                speed = sRect
                cursor = sRect.maxX
            }
            let width = ceil(cursor + pad)
            return Layout(brand: brand, items: items, speed: speed, separators: [], size: NSSize(width: width, height: collapsedHeight))
        }

        let y = (expandedHeight - itemHeight) / 2
        var x = edgePadding
        let brand = NSRect(x: x, y: y, width: brandWidth, height: itemHeight)
        x = brand.maxX
        var items: [ButtonItem] = []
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

        items.append(ButtonItem(action: .toggleCollapse, rect: brand, label: "", kind: nil))
        let hasMode = snap.showModeIcon || snap.showModeText
        let hasTools = snap.showPunctuation || snap.showSettingsButton
        if hasMode {
            let title = snap.showModeText
                ? (snap.chineseMode ? "拼音" : "英文")
                : (snap.chineseMode ? "中" : "EN")
            let r = place(snap.showModeText ? modeTextWidth : pillWidth, gap: brandGap)
            items.append(ButtonItem(
                action: .toggleChinese,
                rect: r,
                label: title,
                kind: .modeBadge(chinese: snap.chineseMode)
            ))
            if snap.speedometer || hasTools { separate() }
        } else if snap.speedometer || hasTools {
            x += brandGap - itemGap
        }
        if snap.speedometer {
            let speedSlotWidth: CGFloat = (showsSpeedUnit || snap.speedIsMatrix) ? speedWidth : narrowSpeedWidth
            let r = place(speedSlotWidth, gap: hasMode ? 0 : itemGap)
            speed = r
            items.append(ButtonItem(action: .showSpeedPopover(r), rect: r, label: "", kind: nil))
            if hasTools { separate() }
        }
        let afterSeparator = hasMode || snap.speedometer
        if snap.showPunctuation {
            let r = place(punctuationWidth, gap: afterSeparator ? 0 : itemGap)
            items.append(ButtonItem(
                action: .togglePunctuation,
                rect: r,
                label: snap.chinesePunctuation ? "。" : ".",
                kind: .punctuation
            ))
        }
        if snap.showSettingsButton {
            let gap: CGFloat = (afterSeparator && !snap.showPunctuation) ? 0 : itemGap
            let r = place(menuTriggerWidth, gap: gap)
            items.append(ButtonItem(action: .openMenu, rect: r, label: "⋯", kind: .menuTrigger))
        }
        return Layout(
            brand: brand,
            items: items,
            speed: speed,
            separators: separators,
            size: NSSize(width: ceil(x + edgePadding), height: expandedHeight)
        )
    }

    public func preferredSize() -> NSSize {
        guard let snap = snapshot else {
            return NSSize(width: 224, height: Self.expandedHeight)
        }
        return Self.layout(for: snap, showsSpeedUnit: showsSpeedUnit).size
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
        currentSpeedRect = layout.speed

        let rect = glassMode ? bounds : bounds.insetBy(dx: 0.5, dy: 0.5)
        let corner: CGFloat
        if glassMode {
            corner = rect.height / 2
        } else if tok.windowCorner == 2 {
            // SKIN_INK square capsule uses crisp 4pt corners (§2.4)
            corner = clampedRadius(4.0, for: rect)
        } else {
            // Modern full capsule (`17pt` for 34pt micro-bean, `18pt` for 36pt bar)
            corner = rect.height / 2
        }
        let outer = CGPath(roundedRect: rect, cornerWidth: corner, cornerHeight: corner, transform: nil)
        let pillRadius: CGFloat = glassMode
            ? Self.itemHeight / 2
            : (tok.windowCorner == 2 ? 2.5 : 7)

        ctx.saveGState()
        ctx.addPath(outer)
        ctx.clip()
        if !glassMode {
            ctx.setFillColor(tok.surface.nsColor.cgColor)
            ctx.fill(rect)
        }

        // 1. Brand panda emblem
        drawPandaEmblem(in: layout.brand, ctx: ctx, dark: tok.dark)

        // 2. Signature 7-segment LED / dot-matrix speed readout (100% preserved)
        let speedRadius: CGFloat = glassMode ? 7 : (tok.windowCorner == 2 ? 2 : 5)
        if glassMode, let sRect = layout.speed {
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
                // Status bar chrome always stays on the macOS system default UI font;
                // user font selection applies exclusively to the candidate window.
                let font = NSFont.systemFont(ofSize: 10.5, weight: .semibold)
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

        // 3. Hairline group separators
        for sx in layout.separators {
            let h: CGFloat = 15
            let sepColor = glassMode ? tok.text.nsColor.withAlphaComponent(0.18) : tok.separator.nsColor
            ctx.setFillColor(sepColor.cgColor)
            ctx.fill(NSRect(x: sx, y: (bounds.height - h) / 2, width: 1, height: h))
        }

        // 4. Interactive pills & mode badges
        for (idx, item) in buttons.enumerated() {
            guard let kind = item.kind else { continue }
            let hover = hoveredIndex == idx
            switch kind {
            case .modeBadge(let chinese):
                let badgeFill = chinese ? tok.toolbarBadgeFill.nsColor : tok.toolbarBadgeEnFill.nsColor
                let badgeText = chinese ? tok.toolbarBadgeText.nsColor : tok.toolbarBadgeEnText.nsColor
                let bR: CGFloat = snap.collapsed
                    ? (tok.windowCorner == 2 ? 2.5 : item.rect.height / 2)
                    : clampedRadius(pillRadius, for: item.rect)
                let bPath = CGPath(roundedRect: item.rect, cornerWidth: bR, cornerHeight: bR, transform: nil)
                ctx.saveGState()
                ctx.addPath(bPath)
                ctx.setFillColor(badgeFill.withAlphaComponent(hover ? 0.90 : 1.0).cgColor)
                ctx.fillPath()
                ctx.restoreGState()
                let fontSize: CGFloat = snap.collapsed
                    ? (chinese ? 10.5 : 9.0)
                    : (item.label == "EN" ? 10.5 : 11.5)
                drawCenteredText(item.label, in: item.rect, color: badgeText, size: fontSize, bold: true)

            case .punctuation:
                let fill: NSColor = glassMode
                    ? tok.text.nsColor.withAlphaComponent(hover ? 0.14 : 0.06)
                    : (hover ? tok.text.nsColor.withAlphaComponent(0.09) : .clear)
                if fill.alphaComponent > 0.001 {
                    let bR = clampedRadius(pillRadius, for: item.rect)
                    ctx.saveGState()
                    ctx.addPath(CGPath(roundedRect: item.rect, cornerWidth: bR, cornerHeight: bR, transform: nil))
                    ctx.setFillColor(fill.cgColor)
                    ctx.fillPath()
                    ctx.restoreGState()
                }
                drawPunctuationMark(item.label, in: item.rect, color: tok.text.nsColor)

            case .menuTrigger:
                let fill: NSColor = glassMode
                    ? tok.text.nsColor.withAlphaComponent(hover ? 0.14 : 0.06)
                    : (hover ? tok.text.nsColor.withAlphaComponent(0.09) : .clear)
                if fill.alphaComponent > 0.001 {
                    let bR = clampedRadius(pillRadius, for: item.rect)
                    ctx.saveGState()
                    ctx.addPath(CGPath(roundedRect: item.rect, cornerWidth: bR, cornerHeight: bR, transform: nil))
                    ctx.setFillColor(fill.cgColor)
                    ctx.fillPath()
                    ctx.restoreGState()
                }
                drawCenteredText(item.label, in: item.rect, color: tok.mutedText.nsColor, size: 13.5, bold: true)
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
        clearSpeedHover()
        if snapshot?.collapsed == true, event.clickCount >= 2 {
            pendingCollapsedToggle?.cancel()
            pendingCollapsedToggle = nil
        }
    }

    public override func mouseDragged(with event: NSEvent) {
        guard let start = dragStartScreen else { return }
        let cur = NSEvent.mouseLocation
        let dx = cur.x - start.x
        let dy = cur.y - start.y
        if !didExceedDragHysteresis && hypot(dx, dy) >= 2.0 {
            didExceedDragHysteresis = true
            pendingCollapsedToggle?.cancel()
            pendingCollapsedToggle = nil
            clearSpeedHover()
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

        // Morph A · 极简微豆 interaction contract:
        // Double-click anywhere expands back to full capsule; single-click on panda/badge toggles CN/EN,
        // while single-click directly on the compact speedometer opens/toggles the speed popover.
        if snapshot?.collapsed == true {
            let pt = convert(event.locationInWindow, from: nil)
            if event.clickCount >= 2 {
                pendingCollapsedToggle?.cancel()
                pendingCollapsedToggle = nil
                onAction?(.toggleCollapse)
            } else if let sRect = currentSpeedRect, sRect.contains(pt) {
                pendingCollapsedToggle?.cancel()
                pendingCollapsedToggle = nil
                onAction?(.showSpeedPopover(sRect))
            } else {
                pendingCollapsedToggle?.cancel()
                let work = DispatchWorkItem { [weak self] in
                    self?.pendingCollapsedToggle = nil
                    self?.onAction?(.toggleChinese)
                }
                pendingCollapsedToggle = work
                let delay = min(0.22, max(0.16, NSEvent.doubleClickInterval * 0.45))
                DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: work)
            }
            return
        }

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
        if let sRect = currentSpeedRect, sRect.contains(pt), !didExceedDragHysteresis {
            if !isHoveringSpeed {
                isHoveringSpeed = true
                onSpeedHoverChanged?(sRect)
            }
        } else {
            clearSpeedHover()
        }
    }

    public override func mouseExited(with event: NSEvent) {
        if hoveredIndex != nil {
            hoveredIndex = nil
            needsDisplay = true
        }
        clearSpeedHover()
    }

    public override func rightMouseDown(with event: NSEvent) {
        pendingCollapsedToggle?.cancel()
        pendingCollapsedToggle = nil
        clearSpeedHover()
        onContextMenu?(event)
    }

    private func clearSpeedHover() {
        if isHoveringSpeed {
            isHoveringSpeed = false
            onSpeedHoverChanged?(nil)
        }
    }

    private func clampedRadius(_ r: CGFloat, for rect: NSRect) -> CGFloat {
        min(max(0, r), min(rect.width, rect.height) / 2.0)
    }

    /// Crisp minimalist vector panda emblem (20×20pt) matching the brand identity across light & dark skins.
    private func drawPandaEmblem(in rect: NSRect, ctx: CGContext, dark: Bool) {
        let side = min(rect.width, rect.height)
        let cx = rect.midX
        let cy = rect.midY
        let ink = NSColor(srgbRed: 0x1A / 255.0, green: 0x1A / 255.0, blue: 0x1E / 255.0, alpha: 1.0)
        let faceFill = NSColor(srgbRed: 0xFD / 255.0, green: 0xFC / 255.0, blue: 0xF9 / 255.0, alpha: 1.0)
        let faceStroke = dark
            ? NSColor(srgbRed: 0xD8 / 255.0, green: 0xDC / 255.0, blue: 0xE6 / 255.0, alpha: 0.7)
            : ink.withAlphaComponent(0.88)

        ctx.saveGState()
        // Ears
        let earR = side * 0.19
        ctx.setFillColor(ink.cgColor)
        ctx.fillEllipse(in: NSRect(x: cx - side * 0.34 - earR, y: cy - side * 0.30 - earR, width: earR * 2, height: earR * 2))
        ctx.fillEllipse(in: NSRect(x: cx + side * 0.34 - earR, y: cy - side * 0.30 - earR, width: earR * 2, height: earR * 2))

        // Face oval
        let faceW = side * 0.84
        let faceH = side * 0.76
        let faceRect = NSRect(x: cx - faceW / 2, y: cy - faceH / 2 + side * 0.05, width: faceW, height: faceH)
        ctx.setFillColor(faceFill.cgColor)
        ctx.fillEllipse(in: faceRect)
        ctx.setStrokeColor(faceStroke.cgColor)
        ctx.setLineWidth(1.0)
        ctx.strokeEllipse(in: faceRect)

        // Eye patches
        let patchW = side * 0.21
        let patchH = side * 0.17
        let eyeY = faceRect.midY - side * 0.04
        ctx.setFillColor(ink.cgColor)
        ctx.fillEllipse(in: NSRect(x: cx - side * 0.17 - patchW / 2, y: eyeY - patchH / 2, width: patchW, height: patchH))
        ctx.fillEllipse(in: NSRect(x: cx + side * 0.17 - patchW / 2, y: eyeY - patchH / 2, width: patchW, height: patchH))

        // Tiny bright pupils
        let pupilR = side * 0.036
        ctx.setFillColor(faceFill.cgColor)
        ctx.fillEllipse(in: NSRect(x: cx - side * 0.15 - pupilR, y: eyeY - side * 0.015 - pupilR, width: pupilR * 2, height: pupilR * 2))
        ctx.fillEllipse(in: NSRect(x: cx + side * 0.15 - pupilR, y: eyeY - side * 0.015 - pupilR, width: pupilR * 2, height: pupilR * 2))

        // Nose
        let noseW = side * 0.13
        let noseH = side * 0.085
        ctx.setFillColor(ink.cgColor)
        ctx.fillEllipse(in: NSRect(x: cx - noseW / 2, y: faceRect.midY + side * 0.10 - noseH / 2, width: noseW, height: noseH))
        ctx.restoreGState()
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
            let pulse = abs(sin(.pi * 2 * p)) * (1 - p * 0.5)
            let glow = bar.insetBy(dx: -1.5, dy: -1.5)
            ctx.setFillColor(color.withAlphaComponent(0.35 * pulse).cgColor)
            ctx.addPath(CGPath(roundedRect: glow, cornerWidth: glow.height / 2, cornerHeight: glow.height / 2, transform: nil))
            ctx.fillPath()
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
