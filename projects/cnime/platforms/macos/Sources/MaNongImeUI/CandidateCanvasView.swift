import AppKit
import CnimeMacosFfi
import MaNongImeShared

/// Single-view CoreGraphics / CoreText canvas rendering both Vertical and Horizontal candidate lists
/// with full geometric, typographic, and procedural-decoration parity to the Windows candidate window.
public final class CandidateCanvasView: NSView {
    public var viewModel: MacCandidateViewModel? {
        didSet {
            hoveredRowIndex = nil
            needsDisplay = true
        }
    }

    public var tokens: MacSkinTokens? {
        didSet {
            needsDisplay = true
        }
    }

    /// Drawn inside an `NSGlassEffectView` (macOS 26+, "玻璃效果"): the skin's own layout and
    /// colours, over glass. The surface and header become translucent tints of the skin colours,
    /// the glass supplies the edge (no border) and the corners are rounder to match the status bar.
    public var glassMode = false {
        didSet { needsDisplay = true }
    }

    /// How strongly the skin's surface and header still tint the glass.
    private static let glassSurfaceAlpha: CGFloat = 0.45
    private static let glassHeaderAlpha: CGFloat = 0.7
    private static let glassMinCornerRadius: CGFloat = 14

    /// The corner radius of the window on glass, for a panel of `size`.
    public func glassCornerRadius(for size: NSSize) -> CGFloat {
        let skin = CGFloat(tokens?.cornerRadiusPt ?? 0)
        return min(max(skin, Self.glassMinCornerRadius), min(size.width, size.height) / 2)
    }

    public var onSelectCandidate: ((UInt32) -> Void)?
    public var onTurnPage: ((Int32) -> Void)?

    private var rowHitRects: [(index: UInt32, rect: NSRect)] = []
    private var prevPageRect: NSRect?
    private var nextPageRect: NSRect?
    private var hoveredRowIndex: UInt32?
    private var trackingAreaRef: NSTrackingArea?

    public override var isFlipped: Bool { true }
    public override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    public override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
        wantsLayer = true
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

    public func preferredPanelSize() -> NSSize {
        guard let vm = viewModel, let tok = tokens else {
            return NSSize(width: 260, height: 120)
        }
        let uiScale = max(0.75, CGFloat(tok.uiScalePct) / 100.0)
        let pad = CGFloat(tok.paddingPt)
        let headerH = tok.showHeader ? CGFloat(tok.headerHeightPt) : 0
        let candFont = FontCatalog.resolveFont(family: tok.fontFamily, size: CGFloat(tok.candidateFontPt))
        let numFont = NSFont.monospacedDigitSystemFont(
            ofSize: max(11 * uiScale, CGFloat(tok.candidateFontPt) * 0.78),
            weight: .semibold
        )
        let annFont = FontCatalog.resolveFont(
            family: tok.fontFamily,
            size: max(9 * uiScale, CGFloat(tok.annotationFontPt))
        )
        let preFont = FontCatalog.resolveFont(family: tok.fontFamily, size: CGFloat(tok.preeditFontPt), weight: .medium)
        let preW = measureTextWidth(vm.preeditDisplay, font: preFont)
            + CGFloat(tok.planetReservePt)
            + CGFloat(tok.textLeftPt)
            + pad
            + 8 * uiScale

        if tok.orientation == 1 {
            // Horizontal single-row strip using the exact pill metrics as `draw()`
            let edge = pad + 4 * uiScale
            var rowW: CGFloat = edge * 2
            for (idx, row) in vm.rows.enumerated() {
                let textW = measureTextWidth(row.displayText, font: candFont)
                if vm.nextWordActive {
                    rowW += textW + 20 * uiScale
                } else {
                    let numText = "\(row.indexInPage + 1)."
                    rowW += measureTextWidth(numText, font: numFont) + textW + 20 * uiScale
                }
                if idx + 1 < vm.rows.count {
                    rowW += 4 * uiScale
                }
            }
            if vm.totalPages > 1 {
                rowW += 50 * uiScale
            }
            let minW = max(CGFloat(tok.widthPt), 220 * uiScale)
            let maxW = max(CGFloat(tok.maxWidthPt), 480 * uiScale)
            let w = min(max(max(preW, rowW), minW), maxW)
            let verticalPad = tok.showHeader ? (pad + 4 * uiScale) : (pad * 2 + 2 * uiScale)
            let h = headerH + CGFloat(tok.rowHeightPt) + verticalPad
            return NSSize(width: ceil(w), height: ceil(h))
        } else {
            // Vertical list (default)
            var maxRowW: CGFloat = 0
            for row in vm.rows {
                let numW = vm.nextWordActive
                    ? 0
                    : measureTextWidth("\(row.indexInPage + 1).", font: numFont)
                let itemW = numW
                    + measureTextWidth(row.displayText, font: candFont)
                    + CGFloat(tok.textLeftPt)
                    + 20 * uiScale
                let showBadge = !vm.nextWordActive
                    && row.indexInPage == vm.selectedInPage
                    && (tok.skinId == 0 || tok.skinId == 3)
                    && vm.pageIndex == 0
                    && row.indexInPage == 0
                let badgeExtra = showBadge ? 44 * uiScale : 0
                let annExtra: CGFloat = (tok.showAnnotations && !(row.annotation ?? "").isEmpty)
                    ? min(measureTextWidth(row.annotation ?? "", font: annFont) + 14 * uiScale, 150 * uiScale)
                    : 0
                maxRowW = max(maxRowW, itemW + max(badgeExtra, 20 * uiScale) + annExtra)
            }
            let minW = CGFloat(tok.widthPt)
            let maxW = CGFloat(tok.maxWidthPt)
            let w = min(max(max(minW, preW), maxRowW), maxW)
            let rowsH = CGFloat(max(vm.rows.count, 1)) * CGFloat(tok.rowHeightPt)
            let footerH: CGFloat = vm.totalPages > 1 ? ceil(22 * uiScale) : 0
            let topBottomPad = tok.showHeader ? (pad + 2 * uiScale) : (pad * 2)
            let h = headerH + rowsH + footerH + topBottomPad
            return NSSize(width: ceil(w), height: ceil(h))
        }
    }

    public override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        guard bounds.width > 2, bounds.height > 2,
              let ctx = NSGraphicsContext.current?.cgContext,
              let vm = viewModel,
              let tok = tokens else {
            return
        }

        rowHitRects.removeAll()
        prevPageRect = nil
        nextPageRect = nil

        let rect = glassMode ? bounds : bounds.insetBy(dx: 0.5, dy: 0.5)
        let corner = glassMode
            ? clampedRadius(glassCornerRadius(for: bounds.size), for: rect)
            : clampedRadius(CGFloat(tok.cornerRadiusPt), for: rect)
        let outerPath = CGPath(
            roundedRect: rect,
            cornerWidth: corner,
            cornerHeight: corner,
            transform: nil
        )

        ctx.saveGState()
        ctx.addPath(outerPath)
        ctx.clip()

        // 1. Background surface (a tint of it over glass)
        let surface = glassMode ? tok.surface.nsColor.withAlphaComponent(Self.glassSurfaceAlpha) : tok.surface.nsColor
        ctx.setFillColor(surface.cgColor)
        ctx.fill(rect)

        let uiScale = max(0.75, CGFloat(tok.uiScalePct) / 100.0)
        let pad = CGFloat(tok.paddingPt)
        let activeSub = activeSubtitleTarget(vm: vm, tok: tok)
        var cursorY = rect.minY

        // 2. Preedit Header + Skin Decorations
        if tok.showHeader {
            let headerRect = NSRect(x: rect.minX, y: rect.minY, width: rect.width, height: CGFloat(tok.headerHeightPt))
            if let grad = CGGradient(
                colorsSpace: CGColorSpaceCreateDeviceRGB(),
                colors: [tok.headerSurface.nsColor, tok.headerEnd.nsColor]
                    .map { glassMode ? $0.withAlphaComponent(Self.glassHeaderAlpha) : $0 }
                    .map(\.cgColor) as CFArray,
                locations: [0.0, 1.0]
            ) {
                // Unclipped, the diagonal gradient also covers most of the list and leaves a
                // wedge in the far corner.
                ctx.saveGState()
                ctx.clip(to: headerRect)
                ctx.drawLinearGradient(
                    grad,
                    start: CGPoint(x: headerRect.minX, y: headerRect.minY),
                    end: CGPoint(x: headerRect.maxX, y: headerRect.maxY),
                    options: []
                )
                ctx.restoreGState()
            } else {
                let headerFill = glassMode ? tok.headerSurface.nsColor.withAlphaComponent(Self.glassHeaderAlpha) : tok.headerSurface.nsColor
                ctx.setFillColor(headerFill.cgColor)
                ctx.fill(headerRect)
            }

            drawSkinDecoration(in: ctx, headerRect: headerRect, tokens: tok, uiScale: uiScale)

            // Preedit text (clipped cleanly before decoration / right edge)
            let preFont = FontCatalog.resolveFont(family: tok.fontFamily, size: CGFloat(tok.preeditFontPt), weight: .medium)
            let preAttrs: [NSAttributedString.Key: Any] = [
                .font: preFont,
                .foregroundColor: vm.nextWordActive ? tok.mutedText.nsColor : tok.preeditText.nsColor,
            ]
            let preStr = NSAttributedString(string: vm.preeditDisplay.isEmpty ? " " : vm.preeditDisplay, attributes: preAttrs)
            let preSize = preStr.size()
            let preX = rect.minX + CGFloat(tok.textLeftPt)
            let preY = headerRect.minY + (headerRect.height - preSize.height) / 2.0
            let headerRightReserve: CGFloat = (tok.decoration == "cosmic" || tok.skinId == 0)
                ? CGFloat(tok.planetReservePt)
                : (tok.skinId == 3 ? 24 * uiScale : 12 * uiScale)
            let maxPreW = max(16, rect.maxX - preX - headerRightReserve - 6 * uiScale)
            preStr.draw(
                with: NSRect(x: preX, y: preY, width: maxPreW, height: preSize.height),
                options: [.usesLineFragmentOrigin, .truncatesLastVisibleLine]
            )
            if tok.orientation == 1, let sub = activeSub?.text {
                let preEnd = preX + min(preSize.width, maxPreW)
                let subRight = rect.maxX - headerRightReserve - 6 * uiScale
                drawInlineSubtitle(
                    subtitle: sub,
                    availableLeft: preEnd + 14 * uiScale,
                    rightEdge: subRight,
                    centerY: headerRect.midY,
                    color: tok.mutedText.nsColor,
                    tokens: tok,
                    uiScale: uiScale
                )
            }

            // Divider line under header
            ctx.setFillColor(tok.separator.nsColor.cgColor)
            ctx.fill(NSRect(x: rect.minX + 6 * uiScale, y: headerRect.maxY - CGFloat(tok.separatorWidthPt), width: rect.width - 12 * uiScale, height: max(0.5, CGFloat(tok.separatorWidthPt))))
            cursorY = headerRect.maxY + 2 * uiScale
        } else {
            cursorY += pad
        }

        // 3. Candidates (Horizontal vs Vertical)
        let candFont = FontCatalog.resolveFont(family: tok.fontFamily, size: CGFloat(tok.candidateFontPt))
        let numFont = NSFont.monospacedDigitSystemFont(ofSize: max(11 * uiScale, CGFloat(tok.candidateFontPt) * 0.78), weight: .semibold)
        let annFont = FontCatalog.resolveFont(family: tok.fontFamily, size: max(9 * uiScale, CGFloat(tok.annotationFontPt)))
        let inset = CGFloat(tok.selectionInsetPt)
        let selRadius = CGFloat(tok.selectionRadiusPt)

        if tok.orientation == 1 {
            // Horizontal single-row strip
            let rowH = CGFloat(tok.rowHeightPt)
            var x = rect.minX + pad + 4 * uiScale
            let availableRight = vm.totalPages > 1 ? rect.maxX - pad - 50 * uiScale : rect.maxX - pad - 4 * uiScale

            for row in vm.rows {
                let isSelected = !vm.nextWordActive && row.indexInPage == vm.selectedInPage
                let isHovered = hoveredRowIndex == row.indexInPage
                let wordText = row.displayText
                let wordSize = (wordText as NSString).size(withAttributes: [.font: candFont])
                let numText = "\(row.indexInPage + 1)."
                let numSize = vm.nextWordActive
                    ? .zero
                    : (numText as NSString).size(withAttributes: [.font: numFont])
                let pillW = numSize.width + wordSize.width + 20 * uiScale
                if x + pillW > availableRight + 2 && x > rect.minX + pad + 12 * uiScale {
                    break
                }
                let pillRect = NSRect(x: x, y: cursorY + 2 * uiScale, width: pillW, height: rowH - 4 * uiScale)
                rowHitRects.append((index: row.indexInPage, rect: pillRect))

                if isSelected {
                    drawSelectionFill(ctx: ctx, rect: pillRect, radius: selRadius, tokens: tok)
                } else if isHovered {
                    drawHoverFill(ctx: ctx, rect: pillRect, radius: selRadius, tokens: tok)
                }

                let textColor = isSelected ? tok.selectedText.nsColor : tok.text.nsColor
                let wordX: CGFloat
                if vm.nextWordActive {
                    wordX = pillRect.minX + 10 * uiScale
                } else {
                    let numColor = isSelected ? tok.selectedText.nsColor.withAlphaComponent(0.88) : tok.mutedText.nsColor
                    (numText as NSString).draw(
                        at: NSPoint(x: pillRect.minX + 7 * uiScale, y: pillRect.midY - numSize.height / 2.0),
                        withAttributes: [.font: numFont, .foregroundColor: numColor]
                    )
                    wordX = pillRect.minX + 11 * uiScale + numSize.width
                }
                (wordText as NSString).draw(
                    at: NSPoint(x: wordX, y: pillRect.midY - wordSize.height / 2.0),
                    withAttributes: [.font: candFont, .foregroundColor: textColor]
                )
                x += pillW + 4 * uiScale
            }

            if vm.totalPages > 1 {
                drawPagerChevrons(ctx: ctx, rightX: rect.maxX - 8 * uiScale, centerY: cursorY + rowH / 2.0, vm: vm, tokens: tok, uiScale: uiScale)
            }
        } else {
            // Vertical list
            let rowH = CGFloat(tok.rowHeightPt)
            for (idx, row) in vm.rows.enumerated() {
                let rowRect = NSRect(x: rect.minX + inset, y: cursorY, width: rect.width - inset * 2, height: rowH - 2 * uiScale)
                rowHitRects.append((index: row.indexInPage, rect: rowRect))

                let isSelected = !vm.nextWordActive && row.indexInPage == vm.selectedInPage
                let isHovered = hoveredRowIndex == row.indexInPage

                if isSelected {
                    drawSelectionFill(ctx: ctx, rect: rowRect, radius: selRadius, tokens: tok)
                } else if isHovered {
                    drawHoverFill(ctx: ctx, rect: rowRect, radius: selRadius, tokens: tok)
                } else if tok.showSeparators && idx > 0 {
                    ctx.setFillColor(tok.rowSeparator.nsColor.cgColor)
                    ctx.fill(NSRect(x: rowRect.minX + 6 * uiScale, y: rowRect.minY, width: rowRect.width - 12 * uiScale, height: 0.5))
                }

                let textColor = isSelected ? tok.selectedText.nsColor : tok.text.nsColor
                let wordSize = (row.displayText as NSString).size(withAttributes: [.font: candFont])
                let numOffset: CGFloat
                if vm.nextWordActive {
                    numOffset = 0
                } else {
                    let numColor = isSelected ? tok.selectedText.nsColor.withAlphaComponent(0.90) : tok.mutedText.nsColor
                    let numText = "\(row.indexInPage + 1)."
                    let numSize = (numText as NSString).size(withAttributes: [.font: numFont])
                    (numText as NSString).draw(
                        at: NSPoint(x: rect.minX + CGFloat(tok.textLeftPt), y: rowRect.midY - numSize.height / 2.0),
                        withAttributes: [.font: numFont, .foregroundColor: numColor]
                    )
                    numOffset = numSize.width + 8 * uiScale
                }
                let hasVisibleAnnotation = tok.showAnnotations && !(row.annotation ?? "").isEmpty
                let inlineSubtitle: String? = (!hasVisibleAnnotation && activeSub?.indexInPage == row.indexInPage)
                    ? activeSub?.text
                    : nil
                let showBadge = !vm.nextWordActive && isSelected && inlineSubtitle == nil && (tok.skinId == 0 || tok.skinId == 3) && vm.pageIndex == 0 && row.indexInPage == 0
                let bFont = NSFont.systemFont(ofSize: 9.5 * uiScale, weight: .semibold)
                let badgeStr = "首选"
                let bSize = showBadge ? (badgeStr as NSString).size(withAttributes: [.font: bFont]) : .zero
                let badgeReserve: CGFloat = showBadge ? (bSize.width + 18 * uiScale) : (10 * uiScale)

                var rightEdge = rowRect.maxX - badgeReserve
                if tok.showAnnotations, let ann = row.annotation, !ann.isEmpty {
                    let annColor = isSelected ? tok.selectedText.nsColor.withAlphaComponent(0.84) : tok.mutedText.nsColor
                    let annSize = (ann as NSString).size(withAttributes: [.font: annFont])
                    let maxAnnW = min(annSize.width, max(48 * uiScale, rowRect.width * 0.42))
                    let annRect = NSRect(
                        x: rightEdge - maxAnnW - 4 * uiScale,
                        y: rowRect.midY - annSize.height / 2.0,
                        width: maxAnnW,
                        height: annSize.height
                    )
                    (ann as NSString).draw(
                        with: annRect,
                        options: [.usesLineFragmentOrigin, .truncatesLastVisibleLine],
                        attributes: [.font: annFont, .foregroundColor: annColor]
                    )
                    rightEdge = annRect.minX - 6 * uiScale
                }

                let wordX = rect.minX + CGFloat(tok.textLeftPt) + numOffset
                let maxWordW = max(12, rightEdge - wordX)
                let wordRect = NSRect(x: wordX, y: rowRect.midY - wordSize.height / 2.0, width: maxWordW, height: wordSize.height)
                (row.displayText as NSString).draw(
                    with: wordRect,
                    options: [.usesLineFragmentOrigin, .truncatesLastVisibleLine],
                    attributes: [.font: candFont, .foregroundColor: textColor]
                )
                if let sub = inlineSubtitle {
                    let subColor = isSelected ? tok.selectedText.nsColor.withAlphaComponent(0.62) : tok.mutedText.nsColor
                    drawInlineSubtitle(
                        subtitle: sub,
                        availableLeft: wordX + wordSize.width + 12 * uiScale,
                        rightEdge: rowRect.maxX - 10 * uiScale,
                        centerY: rowRect.midY,
                        color: subColor,
                        tokens: tok,
                        uiScale: uiScale
                    )
                }

                // Top-1 badge when Cosmic or Ink skin and selected
                if showBadge {
                    let bRect = NSRect(
                        x: rowRect.maxX - bSize.width - 14 * uiScale,
                        y: rowRect.midY - (bSize.height + 4 * uiScale) / 2.0,
                        width: bSize.width + 10 * uiScale,
                        height: bSize.height + 4 * uiScale
                    )
                    let bRadius = clampedRadius(4 * uiScale, for: bRect)
                    let bPath = CGPath(roundedRect: bRect, cornerWidth: bRadius, cornerHeight: bRadius, transform: nil)
                    ctx.saveGState()
                    ctx.addPath(bPath)
                    ctx.setFillColor(tok.selectedText.nsColor.withAlphaComponent(0.22).cgColor)
                    ctx.fillPath()
                    ctx.restoreGState()
                    (badgeStr as NSString).draw(
                        at: NSPoint(x: bRect.minX + 5 * uiScale, y: bRect.minY + 2 * uiScale),
                        withAttributes: [.font: bFont, .foregroundColor: tok.selectedText.nsColor]
                    )
                }

                cursorY += rowH
            }

            if vm.totalPages > 1 {
                drawPagerChevrons(ctx: ctx, rightX: rect.maxX - 10 * uiScale, centerY: cursorY + 10 * uiScale, vm: vm, tokens: tok, uiScale: uiScale)
            }
        }

        ctx.restoreGState()

        // 4. Outer crisp border (the glass draws its own edge)
        guard !glassMode else { return }
        ctx.saveGState()
        ctx.addPath(outerPath)
        ctx.setStrokeColor(tok.border.nsColor.cgColor)
        ctx.setLineWidth(max(1.0, CGFloat(tok.borderWidthPt)))
        ctx.strokePath()
        ctx.restoreGState()
    }

    public override func mouseMoved(with event: NSEvent) {
        let pt = convert(event.locationInWindow, from: nil)
        let hit = rowHitRects.first(where: { $0.rect.contains(pt) })?.index
        if hit != hoveredRowIndex {
            hoveredRowIndex = hit
            needsDisplay = true
        }
    }

    public override func mouseExited(with event: NSEvent) {
        if hoveredRowIndex != nil {
            hoveredRowIndex = nil
            needsDisplay = true
        }
    }

    public override func mouseDown(with event: NSEvent) {
        let pt = convert(event.locationInWindow, from: nil)
        if let prev = prevPageRect, prev.contains(pt), viewModel?.hasPrevPage == true {
            onTurnPage?(-1)
            return
        }
        if let next = nextPageRect, next.contains(pt), viewModel?.hasNextPage == true {
            onTurnPage?(1)
            return
        }
        if let hit = rowHitRects.first(where: { $0.rect.contains(pt) }) {
            onSelectCandidate?(hit.index)
        }
    }

    private func drawSelectionFill(ctx: CGContext, rect: NSRect, radius: CGFloat, tokens: MacSkinTokens) {
        let safeR = clampedRadius(radius, for: rect)
        let path = CGPath(roundedRect: rect, cornerWidth: safeR, cornerHeight: safeR, transform: nil)
        ctx.saveGState()
        ctx.addPath(path)
        ctx.clip()
        if tokens.selectionGradient,
           let grad = CGGradient(
               colorsSpace: CGColorSpaceCreateDeviceRGB(),
               colors: [tokens.selectedStart.nsColor.cgColor, tokens.selectedEnd.nsColor.cgColor] as CFArray,
               locations: [0.0, 1.0]
           ) {
            ctx.drawLinearGradient(
                grad,
                start: CGPoint(x: rect.minX, y: rect.minY),
                end: CGPoint(x: rect.maxX, y: rect.maxY),
                options: []
            )
        } else {
            ctx.setFillColor(tokens.selectedStart.nsColor.cgColor)
            ctx.fill(rect)
        }
        ctx.restoreGState()
    }

    private func drawHoverFill(ctx: CGContext, rect: NSRect, radius: CGFloat, tokens: MacSkinTokens) {
        let safeR = clampedRadius(radius, for: rect)
        let path = CGPath(roundedRect: rect, cornerWidth: safeR, cornerHeight: safeR, transform: nil)
        ctx.saveGState()
        ctx.addPath(path)
        ctx.setFillColor(tokens.selectedStart.nsColor.withAlphaComponent(0.14).cgColor)
        ctx.fillPath()
        ctx.restoreGState()
    }

    private func drawPagerChevrons(ctx: CGContext, rightX: CGFloat, centerY: CGFloat, vm: MacCandidateViewModel, tokens: MacSkinTokens, uiScale: CGFloat) {
        let btnW: CGFloat = 18 * uiScale
        let btnH: CGFloat = 18 * uiScale
        let nextR = NSRect(x: rightX - btnW, y: centerY - btnH / 2.0, width: btnW, height: btnH)
        let prevR = NSRect(x: nextR.minX - btnW - 4 * uiScale, y: centerY - btnH / 2.0, width: btnW, height: btnH)
        prevPageRect = prevR
        nextPageRect = nextR

        let font = NSFont.systemFont(ofSize: 12 * uiScale, weight: .bold)
        let prevColor = vm.hasPrevPage ? tokens.text.nsColor : tokens.mutedText.nsColor.withAlphaComponent(0.45)
        let nextColor = vm.hasNextPage ? tokens.text.nsColor : tokens.mutedText.nsColor.withAlphaComponent(0.45)

        let prevStr = "‹" as NSString
        let nextStr = "›" as NSString
        let pSize = prevStr.size(withAttributes: [.font: font])
        let nSize = nextStr.size(withAttributes: [.font: font])
        prevStr.draw(at: NSPoint(x: prevR.midX - pSize.width / 2, y: prevR.midY - pSize.height / 2), withAttributes: [.font: font, .foregroundColor: prevColor])
        nextStr.draw(at: NSPoint(x: nextR.midX - nSize.width / 2, y: nextR.midY - nSize.height / 2), withAttributes: [.font: font, .foregroundColor: nextColor])
    }

    private func drawSkinDecoration(in ctx: CGContext, headerRect: NSRect, tokens: MacSkinTokens, uiScale: CGFloat) {
        if tokens.decoration == "cosmic" || tokens.skinId == 0 {
            // Subtle ringed planet + geometric stars matching Windows Cosmic banner
            let cx = headerRect.maxX - 24 * uiScale
            let cy = headerRect.midY
            let r = CGFloat(7.5 * tokens.planetScale)
            ctx.saveGState()
            ctx.setFillColor(tokens.planet.nsColor.cgColor)
            ctx.fillEllipse(in: NSRect(x: cx - r, y: cy - r, width: r * 2, height: r * 2))
            ctx.setStrokeColor(tokens.planetRing.nsColor.cgColor)
            ctx.setLineWidth(1.4 * uiScale)
            ctx.translateBy(x: cx, y: cy)
            ctx.rotate(by: -0.35)
            ctx.strokeEllipse(in: NSRect(x: -r * 1.65, y: -r * 0.48, width: r * 3.3, height: r * 0.96))
            ctx.restoreGState()

            // Crisp dot stars
            ctx.saveGState()
            ctx.setFillColor(tokens.decorationColor.nsColor.withAlphaComponent(0.75).cgColor)
            ctx.fillEllipse(in: NSRect(x: cx - 24 * uiScale, y: headerRect.minY + 7 * uiScale, width: 2.5 * uiScale, height: 2.5 * uiScale))
            ctx.fillEllipse(in: NSRect(x: cx - 16 * uiScale, y: headerRect.maxY - 9 * uiScale, width: 2.0 * uiScale, height: 2.0 * uiScale))
            ctx.restoreGState()
        } else if tokens.skinId == 3 {
            // Ink subtle red/vermilion seal accent on right edge of header
            let sealRect = NSRect(x: headerRect.maxX - 18 * uiScale, y: headerRect.midY - 6 * uiScale, width: 10 * uiScale, height: 12 * uiScale)
            ctx.saveGState()
            ctx.setFillColor(tokens.decorationColor.nsColor.withAlphaComponent(0.32).cgColor)
            ctx.fill(sealRect)
            ctx.restoreGState()
        }
    }

    private func activeSubtitleTarget(vm: MacCandidateViewModel, tok: MacSkinTokens) -> (indexInPage: UInt32, text: String)? {
        guard tok.showClassicsSubtitle else { return nil }
        let targetIndex: UInt32 = vm.nextWordActive ? 0 : vm.selectedInPage
        guard let row = vm.rows.first(where: { $0.indexInPage == targetIndex }) ?? (vm.nextWordActive ? vm.rows.first : nil),
              let raw = row.subtitle?.trimmingCharacters(in: .whitespacesAndNewlines),
              !raw.isEmpty else {
            return nil
        }
        return (indexInPage: row.indexInPage, text: raw)
    }

    private func subtitleFont(tokens: MacSkinTokens, uiScale: CGFloat) -> NSFont {
        let size = min(max(CGFloat(tokens.candidateFontPt) * (2.0 / 3.0), 10 * uiScale), 13 * uiScale)
        return FontCatalog.resolveFont(family: tokens.fontFamily, size: size)
    }

    private func drawInlineSubtitle(
        subtitle: String,
        availableLeft: CGFloat,
        rightEdge: CGFloat,
        centerY: CGFloat,
        color: NSColor,
        tokens: MacSkinTokens,
        uiScale: CGFloat
    ) {
        let availW = rightEdge - availableLeft
        guard availW > 0 else { return }
        let subFont = subtitleFont(tokens: tokens, uiScale: uiScale)
        let naturalW = measureTextWidth(subtitle, font: subFont)
        let minNeeded = min(naturalW, 44 * uiScale)
        guard availW >= minNeeded else { return }

        let paragraph = NSMutableParagraphStyle()
        paragraph.alignment = .right
        paragraph.lineBreakMode = .byTruncatingTail
        let subAttrs: [NSAttributedString.Key: Any] = [
            .font: subFont,
            .foregroundColor: color,
            .paragraphStyle: paragraph,
        ]
        let subH = ceil((subtitle as NSString).size(withAttributes: [.font: subFont]).height)
        let drawRect = NSRect(
            x: availableLeft,
            y: centerY - subH / 2.0,
            width: availW,
            height: subH
        )
        (subtitle as NSString).draw(
            with: drawRect,
            options: [.usesLineFragmentOrigin, .truncatesLastVisibleLine],
            attributes: subAttrs
        )
    }

    private func measureTextWidth(_ text: String, font: NSFont) -> CGFloat {
        guard !text.isEmpty else { return 0 }
        return ceil((text as NSString).size(withAttributes: [.font: font]).width)
    }

    private func clampedRadius(_ r: CGFloat, for rect: NSRect) -> CGFloat {
        min(max(0, r), min(rect.width, rect.height) / 2.0)
    }
}
