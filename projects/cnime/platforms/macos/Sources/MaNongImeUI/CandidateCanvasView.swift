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
        let inset = CGFloat(tok.selectionInsetPt)
        let barW = max(2.0, CGFloat(tok.selectionBarWidthPt))
        let headerH = tok.showHeader ? CGFloat(tok.headerHeightPt) : 0
        let candFont = FontCatalog.resolveFont(family: tok.fontFamily, size: CGFloat(tok.candidateFontPt))
        let numFont = NSFont.monospacedDigitSystemFont(
            ofSize: max(10.5 * uiScale, CGFloat(tok.candidateFontPt) * 0.78),
            weight: .semibold
        )
        let annFont = FontCatalog.resolveFont(
            family: tok.fontFamily,
            size: max(9 * uiScale, CGFloat(tok.annotationFontPt))
        )
        let preFont = FontCatalog.resolveFont(family: tok.fontFamily, size: CGFloat(tok.preeditFontPt), weight: .medium)
        let headerRightReserve = headerRightReservePt(tokens: tok, uiScale: uiScale)
        let preW = measureTextWidth(vm.preeditDisplay, font: preFont)
            + headerRightReserve
            + CGFloat(tok.textLeftPt)
            + 8 * uiScale

        if tok.orientation == 1 {
            // Horizontal single-row strip using the exact pill metrics as `draw()`
            let edge = max(pad, inset) + 2 * uiScale
            var rowW: CGFloat = edge * 2
            for (idx, row) in vm.rows.enumerated() {
                let textW = measureTextWidth(row.displayText, font: candFont)
                if vm.nextWordActive {
                    rowW += textW + 20 * uiScale
                } else {
                    let numText = "\(row.indexInPage + 1)."
                    let isSelected = row.indexInPage == vm.selectedInPage
                    let barExtra: CGFloat = isSelected ? (barW + 4 * uiScale) : 0
                    rowW += barExtra + measureTextWidth(numText, font: numFont) + textW + 20 * uiScale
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
            // Vertical list (default): align width calculation with inlaid bar + index + word geometry.
            // Note: classics inline subtitle is deliberately excluded so it causes 0pt size delta.
            let numColW = vm.nextWordActive ? 0 : measureTextWidth("9.", font: numFont)
            let rowContentLeft: CGFloat = vm.nextWordActive
                ? (inset + 10 * uiScale)
                : (inset + 4 * uiScale + barW + 5 * uiScale + numColW + 6 * uiScale)
            var maxRowW: CGFloat = 0
            for row in vm.rows {
                let itemW = rowContentLeft
                    + measureTextWidth(row.displayText, font: candFont)
                    + inset
                    + 16 * uiScale
                let annExtra: CGFloat = (tok.showAnnotations && !(row.annotation ?? "").isEmpty)
                    ? min(measureTextWidth(row.annotation ?? "", font: annFont) + 14 * uiScale, 150 * uiScale)
                    : 0
                maxRowW = max(maxRowW, itemW + annExtra)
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

        // 2. Lightweight Preedit Header + Skin Micro-Decorations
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

            // Preedit text flush-left at `tok.textLeftPt` (14pt logical, eliminating legacy 40px void)
            let preFont = FontCatalog.resolveFont(family: tok.fontFamily, size: CGFloat(tok.preeditFontPt), weight: .medium)
            let preAttrs: [NSAttributedString.Key: Any] = [
                .font: preFont,
                .foregroundColor: vm.nextWordActive ? tok.mutedText.nsColor : tok.preeditText.nsColor,
            ]
            let preStr = NSAttributedString(string: vm.preeditDisplay.isEmpty ? " " : vm.preeditDisplay, attributes: preAttrs)
            let preSize = preStr.size()
            let preX = rect.minX + CGFloat(tok.textLeftPt)
            let preY = headerRect.minY + (headerRect.height - preSize.height) / 2.0
            let headerRightReserve = headerRightReservePt(tokens: tok, uiScale: uiScale)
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

            // Crisp hairline divider under header
            ctx.setFillColor(tok.separator.nsColor.cgColor)
            let sepH = max(0.5, CGFloat(tok.separatorWidthPt))
            ctx.fill(NSRect(x: rect.minX + 6 * uiScale, y: headerRect.maxY - sepH, width: rect.width - 12 * uiScale, height: sepH))
            cursorY = headerRect.maxY + 2 * uiScale
        } else {
            cursorY += pad
        }

        // 3. Candidates (Horizontal vs Vertical)
        let candFont = FontCatalog.resolveFont(family: tok.fontFamily, size: CGFloat(tok.candidateFontPt))
        let numFont = NSFont.monospacedDigitSystemFont(ofSize: max(10.5 * uiScale, CGFloat(tok.candidateFontPt) * 0.78), weight: .semibold)
        let annFont = FontCatalog.resolveFont(family: tok.fontFamily, size: max(9 * uiScale, CGFloat(tok.annotationFontPt)))
        let inset = CGFloat(tok.selectionInsetPt)
        let selRadius = CGFloat(tok.selectionRadiusPt)
        let barW = max(2.0, CGFloat(tok.selectionBarWidthPt))
        let barHMax = CGFloat(tok.selectionBarHeightPt)

        if tok.orientation == 1 {
            // Horizontal single-row strip
            let rowH = CGFloat(tok.rowHeightPt)
            let edge = max(pad, inset) + 2 * uiScale
            var x = rect.minX + edge
            let availableRight = vm.totalPages > 1 ? rect.maxX - edge - 50 * uiScale : rect.maxX - edge

            for row in vm.rows {
                let isSelected = !vm.nextWordActive && row.indexInPage == vm.selectedInPage
                let isHovered = hoveredRowIndex == row.indexInPage
                let wordText = row.displayText
                let wordSize = (wordText as NSString).size(withAttributes: [.font: candFont])
                let numText = "\(row.indexInPage + 1)."
                let numSize = vm.nextWordActive
                    ? .zero
                    : (numText as NSString).size(withAttributes: [.font: numFont])
                let barExtra: CGFloat = isSelected ? (barW + 4 * uiScale) : 0
                let pillW = barExtra + numSize.width + wordSize.width + 20 * uiScale
                if x + pillW > availableRight + 2 && x > rect.minX + edge + 12 * uiScale {
                    break
                }
                let pillRect = NSRect(x: x, y: cursorY + 2 * uiScale, width: pillW, height: rowH - 4 * uiScale)
                rowHitRects.append((index: row.indexInPage, rect: pillRect))

                if vm.nextWordActive {
                    if row.indexInPage == 0 || isHovered {
                        drawNextWordSubduedFill(
                            ctx: ctx,
                            rect: pillRect,
                            radius: selRadius,
                            tokens: tok,
                            emphasized: isHovered
                        )
                    }
                } else if isSelected {
                    drawSelectionFill(ctx: ctx, rect: pillRect, radius: selRadius, tokens: tok)
                    drawSelectionIndicatorBar(
                        ctx: ctx,
                        in: pillRect,
                        barWidth: barW,
                        barHeight: min(barHMax * 0.85, max(6.0, pillRect.height - 6.0 * uiScale)),
                        tokens: tok,
                        uiScale: uiScale
                    )
                } else if isHovered {
                    drawHoverFill(ctx: ctx, rect: pillRect, radius: selRadius, tokens: tok)
                }

                let textColor = isSelected ? tok.selectedText.nsColor : tok.text.nsColor
                let wordX: CGFloat
                if vm.nextWordActive {
                    wordX = pillRect.minX + 10 * uiScale
                } else {
                    let numColor = isSelected ? tok.selectionIndex.nsColor : tok.mutedText.nsColor
                    let numX = pillRect.minX + 7 * uiScale + barExtra
                    (numText as NSString).draw(
                        at: NSPoint(x: numX, y: pillRect.midY - numSize.height / 2.0),
                        withAttributes: [.font: numFont, .foregroundColor: numColor]
                    )
                    wordX = numX + numSize.width + 4 * uiScale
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
            let numColW = vm.nextWordActive ? 0 : measureTextWidth("9.", font: numFont)
            for (idx, row) in vm.rows.enumerated() {
                let rowRect = NSRect(x: rect.minX + inset, y: cursorY, width: rect.width - inset * 2, height: rowH - 2 * uiScale)
                rowHitRects.append((index: row.indexInPage, rect: rowRect))

                let isSelected = !vm.nextWordActive && row.indexInPage == vm.selectedInPage
                let isHovered = hoveredRowIndex == row.indexInPage

                if vm.nextWordActive {
                    // Low-disturbance subdued surface for passive next-word predictions (no strong 3px bar)
                    if row.indexInPage == 0 || isHovered {
                        drawNextWordSubduedFill(
                            ctx: ctx,
                            rect: rowRect,
                            radius: selRadius,
                            tokens: tok,
                            emphasized: isHovered
                        )
                    } else if tok.showSeparators && idx > 0 {
                        ctx.setFillColor(tok.rowSeparator.nsColor.cgColor)
                        ctx.fill(NSRect(x: rowRect.minX + 6 * uiScale, y: rowRect.minY, width: rowRect.width - 12 * uiScale, height: 0.5))
                    }
                } else if isSelected {
                    drawSelectionFill(ctx: ctx, rect: rowRect, radius: selRadius, tokens: tok)
                    drawSelectionIndicatorBar(
                        ctx: ctx,
                        in: rowRect,
                        barWidth: barW,
                        barHeight: min(barHMax, max(6.0, rowRect.height - 6.0 * uiScale)),
                        tokens: tok,
                        uiScale: uiScale
                    )
                } else if isHovered {
                    drawHoverFill(ctx: ctx, rect: rowRect, radius: selRadius, tokens: tok)
                } else if tok.showSeparators && idx > 0 {
                    ctx.setFillColor(tok.rowSeparator.nsColor.cgColor)
                    ctx.fill(NSRect(x: rowRect.minX + 6 * uiScale, y: rowRect.minY, width: rowRect.width - 12 * uiScale, height: 0.5))
                }

                let textColor = isSelected ? tok.selectedText.nsColor : tok.text.nsColor
                let wordSize = (row.displayText as NSString).size(withAttributes: [.font: candFont])
                let wordX: CGFloat
                if vm.nextWordActive {
                    wordX = rowRect.minX + 10 * uiScale
                } else {
                    // Ordered columns: [rowRect.minX + 4*uiScale] [3pt bar] [5pt gap] [index] [6pt gap] [word]
                    let numX = rowRect.minX + 4 * uiScale + barW + 5 * uiScale
                    let numColor = isSelected ? tok.selectionIndex.nsColor : tok.mutedText.nsColor
                    let numText = "\(row.indexInPage + 1)."
                    let numSize = (numText as NSString).size(withAttributes: [.font: numFont])
                    (numText as NSString).draw(
                        at: NSPoint(x: numX, y: rowRect.midY - numSize.height / 2.0),
                        withAttributes: [.font: numFont, .foregroundColor: numColor]
                    )
                    wordX = numX + max(numColW, numSize.width) + 6 * uiScale
                }

                let hasVisibleAnnotation = tok.showAnnotations && !(row.annotation ?? "").isEmpty
                let inlineSubtitle: String? = (!hasVisibleAnnotation && activeSub?.indexInPage == row.indexInPage)
                    ? activeSub?.text
                    : nil

                var rightEdge = rowRect.maxX - 10 * uiScale
                if tok.showAnnotations, let ann = row.annotation, !ann.isEmpty {
                    let annColor = isSelected ? tok.selectedText.nsColor.withAlphaComponent(0.76) : tok.mutedText.nsColor
                    let annSize = (ann as NSString).size(withAttributes: [.font: annFont])
                    let maxAnnW = min(annSize.width, max(48 * uiScale, rowRect.width * 0.42))
                    let annParagraph = NSMutableParagraphStyle()
                    annParagraph.alignment = .right
                    annParagraph.lineBreakMode = .byTruncatingTail
                    let annRect = NSRect(
                        x: rightEdge - maxAnnW,
                        y: rowRect.midY - annSize.height / 2.0,
                        width: maxAnnW,
                        height: annSize.height
                    )
                    (ann as NSString).draw(
                        with: annRect,
                        options: [.usesLineFragmentOrigin, .truncatesLastVisibleLine],
                        attributes: [
                            .font: annFont,
                            .foregroundColor: annColor,
                            .paragraphStyle: annParagraph,
                        ]
                    )
                    rightEdge = annRect.minX - 6 * uiScale
                }

                let maxWordW = max(12, rightEdge - wordX)
                let wordRect = NSRect(x: wordX, y: rowRect.midY - wordSize.height / 2.0, width: maxWordW, height: wordSize.height)
                (row.displayText as NSString).draw(
                    with: wordRect,
                    options: [.usesLineFragmentOrigin, .truncatesLastVisibleLine],
                    attributes: [.font: candFont, .foregroundColor: textColor]
                )
                if let sub = inlineSubtitle {
                    let subColor = isSelected ? tok.selectedText.nsColor.withAlphaComponent(0.68) : tok.mutedText.nsColor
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

    private func headerRightReservePt(tokens: MacSkinTokens, uiScale: CGFloat) -> CGFloat {
        if tokens.decoration == "cosmic" || tokens.skinId == 0 {
            return max(CGFloat(tokens.planetReservePt), 36 * uiScale)
        }
        return tokens.skinId == 3 ? 20 * uiScale : 12 * uiScale
    }

    private func drawSelectionFill(ctx: CGContext, rect: NSRect, radius: CGFloat, tokens: MacSkinTokens) {
        let safeR = clampedRadius(radius, for: rect)
        let path = CGPath(roundedRect: rect, cornerWidth: safeR, cornerHeight: safeR, transform: nil)
        ctx.saveGState()
        ctx.addPath(path)
        ctx.clip()
        let fillAlpha: CGFloat = glassMode ? 0.84 : 1.0
        if tokens.selectionGradient,
           let grad = CGGradient(
               colorsSpace: CGColorSpaceCreateDeviceRGB(),
               colors: [
                   tokens.selectedStart.nsColor.withAlphaComponent(fillAlpha).cgColor,
                   tokens.selectedEnd.nsColor.withAlphaComponent(fillAlpha).cgColor,
               ] as CFArray,
               locations: [0.0, 1.0]
           ) {
            ctx.drawLinearGradient(
                grad,
                start: CGPoint(x: rect.minX, y: rect.minY),
                end: CGPoint(x: rect.maxX, y: rect.maxY),
                options: []
            )
        } else {
            ctx.setFillColor(tokens.selectedStart.nsColor.withAlphaComponent(fillAlpha).cgColor)
            ctx.fill(rect)
        }
        ctx.restoreGState()
    }

    /// Inlaid 3pt × 16pt rounded vertical accent bar inside the selected candidate capsule (§2.2).
    private func drawSelectionIndicatorBar(
        ctx: CGContext,
        in container: NSRect,
        barWidth: CGFloat,
        barHeight: CGFloat,
        tokens: MacSkinTokens,
        uiScale: CGFloat
    ) {
        let barRect = NSRect(
            x: container.minX + 4.0 * uiScale,
            y: container.midY - barHeight / 2.0,
            width: barWidth,
            height: barHeight
        )
        // Square Ink skin (`windowCorner == 2`) uses crisp 1pt radius; rounded skins use full pill ends.
        let barRadius = tokens.windowCorner == 2
            ? clampedRadius(1.0, for: barRect)
            : clampedRadius(barWidth / 2.0, for: barRect)
        let barPath = CGPath(roundedRect: barRect, cornerWidth: barRadius, cornerHeight: barRadius, transform: nil)
        ctx.saveGState()
        ctx.addPath(barPath)
        ctx.setFillColor(tokens.selectionIndicator.nsColor.cgColor)
        ctx.fillPath()
        ctx.restoreGState()
    }

    private func drawNextWordSubduedFill(
        ctx: CGContext,
        rect: NSRect,
        radius: CGFloat,
        tokens: MacSkinTokens,
        emphasized: Bool
    ) {
        let safeR = clampedRadius(radius, for: rect)
        let path = CGPath(roundedRect: rect, cornerWidth: safeR, cornerHeight: safeR, transform: nil)
        ctx.saveGState()
        ctx.addPath(path)
        let alpha: CGFloat = emphasized ? 0.11 : 0.06
        ctx.setFillColor(tokens.text.nsColor.withAlphaComponent(alpha).cgColor)
        ctx.fillPath()
        ctx.restoreGState()
    }

    private func drawHoverFill(ctx: CGContext, rect: NSRect, radius: CGFloat, tokens: MacSkinTokens) {
        let safeR = clampedRadius(radius, for: rect)
        let path = CGPath(roundedRect: rect, cornerWidth: safeR, cornerHeight: safeR, transform: nil)
        ctx.saveGState()
        ctx.addPath(path)
        ctx.setFillColor(tokens.text.nsColor.withAlphaComponent(0.07).cgColor)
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
            // Subtle ringed micro-planet + geometric stars scaled cleanly for the 34pt light header
            let cx = headerRect.maxX - 20 * uiScale
            let cy = headerRect.midY
            let r = min(CGFloat(5.6 * tokens.planetScale), max(3.4, headerRect.height * 0.21))
            ctx.saveGState()
            ctx.setFillColor(tokens.planet.nsColor.cgColor)
            ctx.fillEllipse(in: NSRect(x: cx - r, y: cy - r, width: r * 2, height: r * 2))
            ctx.setStrokeColor(tokens.planetRing.nsColor.cgColor)
            ctx.setLineWidth(1.2 * uiScale)
            ctx.translateBy(x: cx, y: cy)
            ctx.rotate(by: -0.35)
            ctx.strokeEllipse(in: NSRect(x: -r * 1.65, y: -r * 0.46, width: r * 3.3, height: r * 0.92))
            ctx.restoreGState()

            // Crisp micro-star dots
            ctx.saveGState()
            ctx.setFillColor(tokens.decorationColor.nsColor.withAlphaComponent(0.75).cgColor)
            ctx.fillEllipse(in: NSRect(x: cx - 19 * uiScale, y: headerRect.minY + 6 * uiScale, width: 2.2 * uiScale, height: 2.2 * uiScale))
            ctx.fillEllipse(in: NSRect(x: cx - 12 * uiScale, y: headerRect.maxY - 8 * uiScale, width: 1.8 * uiScale, height: 1.8 * uiScale))
            ctx.restoreGState()
        } else if tokens.skinId == 3 {
            // Ink subtle vermilion seal accent on right edge of header
            let h = min(10 * uiScale, max(6, headerRect.height * 0.36))
            let sealRect = NSRect(x: headerRect.maxX - 15 * uiScale, y: headerRect.midY - h / 2, width: 6 * uiScale, height: h)
            ctx.saveGState()
            ctx.setFillColor(tokens.selectionIndicator.nsColor.withAlphaComponent(0.55).cgColor)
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
