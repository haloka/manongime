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

    /// Drawn inside an `NSGlassEffectView` (macOS 26+) in the system input method style; see
    /// "Glass: system input method style" below.
    public var glassMode = false {
        didSet { needsDisplay = true }
    }

    // MARK: - Glass: system input method style (macOS 26+)
    //
    // On glass the window follows the built-in Pinyin input method rather than the skin: small
    // grey numbers, the selection as an accent-colour capsule, no pinyin header (the pinyin is
    // already marked in the text field) and system label colours, which adapt to whatever is
    // behind the glass. The skin still supplies the layout (a horizontal capsule or a vertical
    // list), the font family and the size.

    private struct GlassLayout {
        var items: [(index: UInt32, rect: NSRect, number: String, word: String, numberWidth: CGFloat)]
        var separatorX: CGFloat?
        var prevRect: NSRect?
        var nextRect: NSRect?
        var size: NSSize
        var vertical: Bool
    }

    private static let glassInset: CGFloat = 4       // capsule edge to the selection capsule
    private static let glassItemGap: CGFloat = 2
    private static let glassItemLead: CGFloat = 9    // selection capsule edge to the number
    private static let glassItemTrail: CGFloat = 12  // word to the selection capsule edge
    private static let glassNumberGap: CGFloat = 5
    private static let glassPagerButton: CGFloat = 20
    /// Corner radius of the vertical list; its rows follow it, `glassInset` further in.
    private static let glassListCornerRadius: CGFloat = 14

    private static func glassNumberFont(for candidateFont: NSFont) -> NSFont {
        NSFont.monospacedDigitSystemFont(ofSize: max(10, candidateFont.pointSize * 0.62), weight: .regular)
    }

    private func glassLayout(vm: MacCandidateViewModel, tok: MacSkinTokens) -> GlassLayout {
        let candFont = FontCatalog.resolveFont(family: tok.fontFamily, size: CGFloat(tok.candidateFontPt))
        let numFont = Self.glassNumberFont(for: candFont)
        let itemH = ceil(candFont.ascender - candFont.descender + candFont.leading) + 10
        let vertical = tok.orientation != 1
        let inset = Self.glassInset
        var items: [(index: UInt32, rect: NSRect, number: String, word: String, numberWidth: CGFloat)] = []
        var widths: [CGFloat] = []
        for row in vm.rows {
            let number = "\(row.indexInPage + 1)"
            let numberWidth = measureTextWidth(number, font: numFont)
            let wordWidth = measureTextWidth(row.displayText, font: candFont)
            widths.append(Self.glassItemLead + numberWidth + Self.glassNumberGap + wordWidth + Self.glassItemTrail)
            items.append((row.indexInPage, .zero, number, row.displayText, numberWidth))
        }
        let b = Self.glassPagerButton
        let paged = vm.totalPages > 1

        if vertical {
            // One row per candidate, all as wide as the widest; the pager sits in a footer.
            let rowW = max(widths.max() ?? 0, paged ? (b * 2 + 2 + 8) : 0, 120)
            var y = inset
            for i in items.indices {
                if i > 0 { y += Self.glassItemGap }
                items[i].rect = NSRect(x: inset, y: y, width: rowW, height: itemH)
                y += itemH
            }
            var prevRect: NSRect?
            var nextRect: NSRect?
            if paged {
                y += 2
                nextRect = NSRect(x: inset + rowW - b - 4, y: y, width: b, height: b)
                prevRect = NSRect(x: nextRect!.minX - b - 2, y: y, width: b, height: b)
                y += b
            }
            let size = NSSize(width: ceil(rowW + inset * 2), height: ceil(y + inset))
            return GlassLayout(items: items, separatorX: nil, prevRect: prevRect, nextRect: nextRect, size: size, vertical: true)
        }

        let height = itemH + inset * 2
        var x = inset
        for i in items.indices {
            if i > 0 { x += Self.glassItemGap }
            items[i].rect = NSRect(x: x, y: inset, width: widths[i], height: itemH)
            x += widths[i]
        }
        var separatorX: CGFloat?
        var prevRect: NSRect?
        var nextRect: NSRect?
        if paged {
            x += 6
            separatorX = x
            x += 6
            prevRect = NSRect(x: x, y: (height - b) / 2, width: b, height: b)
            nextRect = NSRect(x: x + b + 2, y: (height - b) / 2, width: b, height: b)
            x = nextRect!.maxX + 4
        }
        x += inset
        return GlassLayout(
            items: items,
            separatorX: separatorX,
            prevRect: prevRect,
            nextRect: nextRect,
            size: NSSize(width: ceil(max(x, height * 2)), height: ceil(height)),
            vertical: false
        )
    }

    /// Corner radius of the glass behind the window: a full capsule for the horizontal strip,
    /// a rounded rectangle for the vertical list.
    public func glassCornerRadius(for size: NSSize) -> CGFloat {
        tokens?.orientation == 1 ? size.height / 2 : min(Self.glassListCornerRadius, size.height / 2)
    }

    private func drawGlass(ctx: CGContext, vm: MacCandidateViewModel, tok: MacSkinTokens) {
        let layout = glassLayout(vm: vm, tok: tok)
        let candFont = FontCatalog.resolveFont(family: tok.fontFamily, size: CGFloat(tok.candidateFontPt))
        let numFont = Self.glassNumberFont(for: candFont)
        let accent = NSColor.controlAccentColor
        prevPageRect = layout.prevRect
        nextPageRect = layout.nextRect

        for item in layout.items {
            rowHitRects.append((index: item.index, rect: item.rect))
            let isSelected = item.index == vm.selectedInPage
            let isHovered = hoveredRowIndex == item.index
            if isSelected || isHovered {
                // Concentric with the window's corners: a capsule in the strip, the list's radius
                // minus the inset in the vertical list.
                let r = layout.vertical
                    ? min(Self.glassListCornerRadius - Self.glassInset, item.rect.height / 2)
                    : item.rect.height / 2
                ctx.saveGState()
                ctx.addPath(CGPath(roundedRect: item.rect, cornerWidth: r, cornerHeight: r, transform: nil))
                ctx.setFillColor((isSelected ? accent : NSColor.labelColor.withAlphaComponent(0.08)).cgColor)
                ctx.fillPath()
                ctx.restoreGState()
            }
            let numColor = isSelected ? NSColor.white.withAlphaComponent(0.85) : NSColor.secondaryLabelColor
            let wordColor = isSelected ? NSColor.white : NSColor.labelColor
            let wordSize = (item.word as NSString).size(withAttributes: [.font: candFont])
            // Numbers sit on the word's baseline, as in the system panel.
            let wordY = item.rect.midY - wordSize.height / 2
            let numY = wordY + (candFont.ascender - numFont.ascender)
            let numX = item.rect.minX + Self.glassItemLead
            (item.number as NSString).draw(
                at: NSPoint(x: numX, y: numY),
                withAttributes: [.font: numFont, .foregroundColor: numColor]
            )
            (item.word as NSString).draw(
                at: NSPoint(x: numX + item.numberWidth + Self.glassNumberGap, y: wordY),
                withAttributes: [.font: candFont, .foregroundColor: wordColor]
            )
        }

        if let sx = layout.separatorX {
            let h = layout.size.height * 0.5
            ctx.setFillColor(NSColor.separatorColor.cgColor)
            ctx.fill(NSRect(x: sx - 0.5, y: (layout.size.height - h) / 2, width: 1, height: h))
        }
        let chevronFont = NSFont.systemFont(ofSize: 15, weight: .semibold)
        for (rect, glyph, enabled) in [
            (layout.prevRect, "‹", vm.hasPrevPage),
            (layout.nextRect, "›", vm.hasNextPage),
        ] {
            guard let rect else { continue }
            let color = enabled ? NSColor.secondaryLabelColor : NSColor.tertiaryLabelColor
            let size = (glyph as NSString).size(withAttributes: [.font: chevronFont])
            (glyph as NSString).draw(
                at: NSPoint(x: rect.midX - size.width / 2, y: rect.midY - size.height / 2),
                withAttributes: [.font: chevronFont, .foregroundColor: color]
            )
        }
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
        if glassMode {
            return glassLayout(vm: vm, tok: tok).size
        }
        let pad = CGFloat(tok.paddingPt)
        let headerH = tok.showHeader ? CGFloat(tok.headerHeightPt) : 0
        let candFont = FontCatalog.resolveFont(family: tok.fontFamily, size: CGFloat(tok.candidateFontPt))
        let preFont = FontCatalog.resolveFont(family: tok.fontFamily, size: CGFloat(tok.preeditFontPt))
        let preW = measureTextWidth(vm.preeditDisplay, font: preFont) + CGFloat(tok.planetReservePt) + pad * 2 + 24

        if tok.orientation == 1 {
            // Horizontal single-row strip
            var rowW: CGFloat = pad * 2 + 8
            for row in vm.rows {
                let item = "\(row.indexInPage + 1). \(row.displayText)"
                rowW += measureTextWidth(item, font: candFont) + 22
            }
            if vm.totalPages > 1 {
                rowW += 48
            }
            let minW = max(CGFloat(tok.widthPt), 220)
            let maxW = max(CGFloat(tok.maxWidthPt), 480)
            let w = min(max(max(preW, rowW), minW), maxW)
            let h = headerH + CGFloat(tok.rowHeightPt) + pad * 2 + 6
            return NSSize(width: ceil(w), height: ceil(h))
        } else {
            // Vertical list (default)
            var maxRowW: CGFloat = 0
            for row in vm.rows {
                let item = "\(row.indexInPage + 1). \(row.displayText)"
                maxRowW = max(maxRowW, measureTextWidth(item, font: candFont) + CGFloat(tok.textLeftPt) + 46)
            }
            let minW = CGFloat(tok.widthPt)
            let maxW = CGFloat(tok.maxWidthPt)
            let w = min(max(max(minW, preW), maxRowW), maxW)
            let rowsH = CGFloat(max(vm.rows.count, 1)) * CGFloat(tok.rowHeightPt)
            let footerH: CGFloat = vm.totalPages > 1 ? 22 : 0
            let h = headerH + rowsH + footerH + pad * 2 + 4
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

        if glassMode {
            drawGlass(ctx: ctx, vm: vm, tok: tok)
            return
        }

        let rect = bounds.insetBy(dx: 0.5, dy: 0.5)
        let corner = clampedRadius(CGFloat(tok.cornerRadiusPt), for: rect)
        let outerPath = CGPath(
            roundedRect: rect,
            cornerWidth: corner,
            cornerHeight: corner,
            transform: nil
        )

        ctx.saveGState()
        ctx.addPath(outerPath)
        ctx.clip()

        // 1. Background surface
        ctx.setFillColor(tok.surface.nsColor.cgColor)
        ctx.fill(rect)

        let pad = CGFloat(tok.paddingPt)
        var cursorY = rect.minY

        // 2. Preedit Header + Skin Decorations
        if tok.showHeader {
            let headerRect = NSRect(x: rect.minX, y: rect.minY, width: rect.width, height: CGFloat(tok.headerHeightPt))
            if let grad = CGGradient(
                colorsSpace: CGColorSpaceCreateDeviceRGB(),
                colors: [tok.headerSurface.nsColor.cgColor, tok.headerEnd.nsColor.cgColor] as CFArray,
                locations: [0.0, 1.0]
            ) {
                ctx.drawLinearGradient(
                    grad,
                    start: CGPoint(x: headerRect.minX, y: headerRect.minY),
                    end: CGPoint(x: headerRect.maxX, y: headerRect.maxY),
                    options: []
                )
            } else {
                ctx.setFillColor(tok.headerSurface.nsColor.cgColor)
                ctx.fill(headerRect)
            }

            drawSkinDecoration(in: ctx, headerRect: headerRect, tokens: tok)

            // Preedit text
            let preFont = FontCatalog.resolveFont(family: tok.fontFamily, size: CGFloat(tok.preeditFontPt), weight: .medium)
            let preAttrs: [NSAttributedString.Key: Any] = [
                .font: preFont,
                .foregroundColor: tok.preeditText.nsColor,
            ]
            let preStr = NSAttributedString(string: vm.preeditDisplay.isEmpty ? " " : vm.preeditDisplay, attributes: preAttrs)
            let preSize = preStr.size()
            let preY = headerRect.minY + (headerRect.height - preSize.height) / 2.0
            preStr.draw(at: NSPoint(x: rect.minX + CGFloat(tok.textLeftPt), y: preY))

            // Divider line under header
            ctx.setFillColor(tok.separator.nsColor.cgColor)
            ctx.fill(NSRect(x: rect.minX + 6, y: headerRect.maxY - CGFloat(tok.separatorWidthPt), width: rect.width - 12, height: max(0.5, CGFloat(tok.separatorWidthPt))))
            cursorY = headerRect.maxY + 2
        } else {
            cursorY += pad
        }

        // 3. Candidates (Horizontal vs Vertical)
        let candFont = FontCatalog.resolveFont(family: tok.fontFamily, size: CGFloat(tok.candidateFontPt))
        let numFont = NSFont.monospacedDigitSystemFont(ofSize: max(11, CGFloat(tok.candidateFontPt) * 0.78), weight: .semibold)
        let inset = CGFloat(tok.selectionInsetPt)
        let selRadius = CGFloat(tok.selectionRadiusPt)
        let mutedNumber = tok.mutedText.nsColor

        if tok.orientation == 1 {
            // Horizontal single-row strip
            let rowH = CGFloat(tok.rowHeightPt)
            var x = rect.minX + pad + 4
            let availableRight = vm.totalPages > 1 ? rect.maxX - 54 : rect.maxX - pad - 4

            for row in vm.rows {
                let isSelected = row.indexInPage == vm.selectedInPage
                let isHovered = hoveredRowIndex == row.indexInPage
                let numText = "\(row.indexInPage + 1)."
                let wordText = row.displayText
                let numSize = (numText as NSString).size(withAttributes: [.font: numFont])
                let wordSize = (wordText as NSString).size(withAttributes: [.font: candFont])
                let pillW = numSize.width + wordSize.width + 20
                if x + pillW > availableRight && x > rect.minX + pad + 12 {
                    break
                }
                let pillRect = NSRect(x: x, y: cursorY + 2, width: pillW, height: rowH - 4)
                rowHitRects.append((index: row.indexInPage, rect: pillRect))

                if isSelected {
                    drawSelectionFill(ctx: ctx, rect: pillRect, radius: selRadius, tokens: tok)
                } else if isHovered {
                    drawHoverFill(ctx: ctx, rect: pillRect, radius: selRadius, tokens: tok)
                }

                let textColor = isSelected ? tok.selectedText.nsColor : tok.text.nsColor
                let numColor = isSelected ? tok.selectedText.nsColor.withAlphaComponent(0.88) : mutedNumber
                (numText as NSString).draw(
                    at: NSPoint(x: pillRect.minX + 7, y: pillRect.midY - numSize.height / 2.0),
                    withAttributes: [.font: numFont, .foregroundColor: numColor]
                )
                (wordText as NSString).draw(
                    at: NSPoint(x: pillRect.minX + 11 + numSize.width, y: pillRect.midY - wordSize.height / 2.0),
                    withAttributes: [.font: candFont, .foregroundColor: textColor]
                )
                x += pillW + 4
            }

            if vm.totalPages > 1 {
                drawPagerChevrons(ctx: ctx, rightX: rect.maxX - 8, centerY: cursorY + rowH / 2.0, vm: vm, tokens: tok)
            }
        } else {
            // Vertical list
            let rowH = CGFloat(tok.rowHeightPt)
            for (idx, row) in vm.rows.enumerated() {
                let rowRect = NSRect(x: rect.minX + inset, y: cursorY, width: rect.width - inset * 2, height: rowH - 2)
                rowHitRects.append((index: row.indexInPage, rect: rowRect))

                let isSelected = row.indexInPage == vm.selectedInPage
                let isHovered = hoveredRowIndex == row.indexInPage

                if isSelected {
                    drawSelectionFill(ctx: ctx, rect: rowRect, radius: selRadius, tokens: tok)
                } else if isHovered {
                    drawHoverFill(ctx: ctx, rect: rowRect, radius: selRadius, tokens: tok)
                } else if tok.showSeparators && idx > 0 {
                    ctx.setFillColor(tok.rowSeparator.nsColor.cgColor)
                    ctx.fill(NSRect(x: rowRect.minX + 6, y: rowRect.minY, width: rowRect.width - 12, height: 0.5))
                }

                let textColor = isSelected ? tok.selectedText.nsColor : tok.text.nsColor
                let numColor = isSelected ? tok.selectedText.nsColor.withAlphaComponent(0.90) : mutedNumber
                let numText = "\(row.indexInPage + 1)."
                let numSize = (numText as NSString).size(withAttributes: [.font: numFont])
                let wordSize = (row.displayText as NSString).size(withAttributes: [.font: candFont])

                (numText as NSString).draw(
                    at: NSPoint(x: rect.minX + CGFloat(tok.textLeftPt), y: rowRect.midY - numSize.height / 2.0),
                    withAttributes: [.font: numFont, .foregroundColor: numColor]
                )
                let showBadge = isSelected && (tok.skinId == 0 || tok.skinId == 3) && vm.pageIndex == 0 && row.indexInPage == 0
                let wordX = rect.minX + CGFloat(tok.textLeftPt) + numSize.width + 8
                let badgeReserve: CGFloat = showBadge ? 44 : 10
                let maxWordW = max(12, rowRect.maxX - badgeReserve - wordX)
                let wordRect = NSRect(x: wordX, y: rowRect.midY - wordSize.height / 2.0, width: maxWordW, height: wordSize.height)
                (row.displayText as NSString).draw(
                    with: wordRect,
                    options: [.usesLineFragmentOrigin, .truncatesLastVisibleLine],
                    attributes: [.font: candFont, .foregroundColor: textColor]
                )

                // Top-1 badge when Cosmic or Ink skin and selected
                if showBadge {
                    let badge = "首选"
                    let bFont = NSFont.systemFont(ofSize: 9.5, weight: .semibold)
                    let bSize = (badge as NSString).size(withAttributes: [.font: bFont])
                    let bRect = NSRect(x: rowRect.maxX - bSize.width - 14, y: rowRect.midY - (bSize.height + 4) / 2.0, width: bSize.width + 10, height: bSize.height + 4)
                    let bRadius = clampedRadius(4, for: bRect)
                    let bPath = CGPath(roundedRect: bRect, cornerWidth: bRadius, cornerHeight: bRadius, transform: nil)
                    ctx.saveGState()
                    ctx.addPath(bPath)
                    ctx.setFillColor(tok.selectedText.nsColor.withAlphaComponent(0.22).cgColor)
                    ctx.fillPath()
                    ctx.restoreGState()
                    (badge as NSString).draw(
                        at: NSPoint(x: bRect.minX + 5, y: bRect.minY + 2),
                        withAttributes: [.font: bFont, .foregroundColor: tok.selectedText.nsColor]
                    )
                }

                cursorY += rowH
            }

            if vm.totalPages > 1 {
                drawPagerChevrons(ctx: ctx, rightX: rect.maxX - 10, centerY: cursorY + 10, vm: vm, tokens: tok)
            }
        }

        ctx.restoreGState()

        // 4. Outer crisp border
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

    private func drawPagerChevrons(ctx: CGContext, rightX: CGFloat, centerY: CGFloat, vm: MacCandidateViewModel, tokens: MacSkinTokens) {
        let btnW: CGFloat = 18
        let btnH: CGFloat = 18
        let nextR = NSRect(x: rightX - btnW, y: centerY - btnH / 2.0, width: btnW, height: btnH)
        let prevR = NSRect(x: nextR.minX - btnW - 4, y: centerY - btnH / 2.0, width: btnW, height: btnH)
        prevPageRect = prevR
        nextPageRect = nextR

        let font = NSFont.systemFont(ofSize: 12, weight: .bold)
        let prevColor = vm.hasPrevPage ? tokens.text.nsColor : tokens.mutedText.nsColor.withAlphaComponent(0.45)
        let nextColor = vm.hasNextPage ? tokens.text.nsColor : tokens.mutedText.nsColor.withAlphaComponent(0.45)

        let prevStr = "‹" as NSString
        let nextStr = "›" as NSString
        let pSize = prevStr.size(withAttributes: [.font: font])
        let nSize = nextStr.size(withAttributes: [.font: font])
        prevStr.draw(at: NSPoint(x: prevR.midX - pSize.width / 2, y: prevR.midY - pSize.height / 2), withAttributes: [.font: font, .foregroundColor: prevColor])
        nextStr.draw(at: NSPoint(x: nextR.midX - nSize.width / 2, y: nextR.midY - nSize.height / 2), withAttributes: [.font: font, .foregroundColor: nextColor])
    }

    private func drawSkinDecoration(in ctx: CGContext, headerRect: NSRect, tokens: MacSkinTokens) {
        if tokens.decoration == "cosmic" || tokens.skinId == 0 {
            // Subtle ringed planet + 3 geometric stars matching Windows Cosmic banner
            let cx = headerRect.maxX - 24
            let cy = headerRect.midY
            let r = CGFloat(7.5 * tokens.planetScale)
            ctx.saveGState()
            ctx.setFillColor(tokens.planet.nsColor.cgColor)
            ctx.fillEllipse(in: NSRect(x: cx - r, y: cy - r, width: r * 2, height: r * 2))
            ctx.setStrokeColor(tokens.planetRing.nsColor.cgColor)
            ctx.setLineWidth(1.4)
            ctx.translateBy(x: cx, y: cy)
            ctx.rotate(by: -0.35)
            ctx.strokeEllipse(in: NSRect(x: -r * 1.65, y: -r * 0.48, width: r * 3.3, height: r * 0.96))
            ctx.restoreGState()

            // Crisp dot stars
            ctx.saveGState()
            ctx.setFillColor(tokens.decorationColor.nsColor.withAlphaComponent(0.75).cgColor)
            ctx.fillEllipse(in: NSRect(x: cx - 24, y: headerRect.minY + 7, width: 2.5, height: 2.5))
            ctx.fillEllipse(in: NSRect(x: cx - 16, y: headerRect.maxY - 9, width: 2.0, height: 2.0))
            ctx.restoreGState()
        } else if tokens.skinId == 3 {
            // Ink subtle red/vermilion seal accent on right edge of header
            let sealRect = NSRect(x: headerRect.maxX - 18, y: headerRect.midY - 6, width: 10, height: 12)
            ctx.saveGState()
            ctx.setFillColor(tokens.decorationColor.nsColor.withAlphaComponent(0.32).cgColor)
            ctx.fill(sealRect)
            ctx.restoreGState()
        }
    }

    private func measureTextWidth(_ text: String, font: NSFont) -> CGFloat {
        guard !text.isEmpty else { return 0 }
        return ceil((text as NSString).size(withAttributes: [.font: font]).width)
    }

    private func clampedRadius(_ r: CGFloat, for rect: NSRect) -> CGFloat {
        min(max(0, r), min(rect.width, rect.height) / 2.0)
    }
}
