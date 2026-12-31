import AppKit
import CnimeMacosFfi
import MaNongImeShared
import MaNongImeUI
import XCTest

final class SnapshotGalleryTests: XCTestCase {
    override class func setUp() {
        super.setUp()
        _ = NSApplication.shared
    }

    func testAllFourSkinsRenderOffscreenWithoutCrashing() throws {
        let tmp = FileManager.default.temporaryDirectory
            .appendingPathComponent("cnime-ui-test-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: tmp, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmp) }

        let engine = try MacImeEngine.newInMemoryForTests(dataDir: tmp.path)
        _ = try engine.applyDataActionJson(
            actionJson: #"{"action":"add_phrase","code":"cnpm","text":"码农输入法"}"#
        )
        let session = engine.newSession()
        for ch in ["c", "n", "p", "m"] {
            _ = session.handleKeyEvent(event: MacKeyEvent(
                kind: .char,
                character: ch,
                shift: false,
                control: false,
                option: false,
                command: false
            ))
        }
        let vm = session.candidateViewModel()
        XCTAssertTrue(vm.visible)

        for skinId: UInt8 in 0...3 {
            for dark in [false, true] {
                for orient: UInt8 in [0, 1] {
                    let tokens = engine.skinTokensFor(
                        skinId: skinId,
                        themeMode: dark ? 2 : 1,
                        orientation: orient,
                        uiScale: 100,
                        showHeaderDiagnostics: false,
                        systemDark: dark
                    )
                    XCTAssertGreaterThan(tokens.selectionBarWidthPt, 1.5)
                    XCTAssertGreaterThan(tokens.selectionBarHeightPt, 8.0)
                    XCTAssertGreaterThan(tokens.textLeftPt, 6.0)

                    let view = CandidateCanvasView(frame: .zero)
                    view.tokens = tokens
                    view.viewModel = vm
                    let size = view.preferredPanelSize()
                    XCTAssertGreaterThan(size.width, 140)
                    XCTAssertGreaterThan(size.height, 40)

                    view.frame = NSRect(origin: .zero, size: size)
                    let w = Int(size.width)
                    let h = Int(size.height)
                    guard let rep = NSBitmapImageRep(
                        bitmapDataPlanes: nil,
                        pixelsWide: w,
                        pixelsHigh: h,
                        bitsPerSample: 8,
                        samplesPerPixel: 4,
                        hasAlpha: true,
                        isPlanar: false,
                        colorSpaceName: .deviceRGB,
                        bytesPerRow: 0,
                        bitsPerPixel: 0
                    ), let ctx = NSGraphicsContext(bitmapImageRep: rep) else {
                        XCTFail("Failed to allocate 1x offscreen NSBitmapImageRep for skin=\(skinId)")
                        continue
                    }
                    NSGraphicsContext.saveGraphicsState()
                    NSGraphicsContext.current = ctx
                    view.displayIgnoringOpacity(view.bounds, in: ctx)
                    NSGraphicsContext.restoreGraphicsState()
                    XCTAssertEqual(rep.pixelsWide, w)
                    XCTAssertEqual(rep.pixelsHigh, h)
                }
            }
        }
    }

    func testNextWordSubduedModeAndSlashAnnotationsRenderCleanly() throws {
        let preview = try MacImeEngine.newPreviewOnly()
        let nextWordVm = MacCandidateViewModel(
            visible: true,
            nextWordActive: true,
            preeditDisplay: "联想 · Tab",
            rawPinyin: "",
            pageIndex: 0,
            totalPages: 1,
            selectedInPage: 0,
            hasPrevPage: false,
            hasNextPage: false,
            rows: [
                MacCandidateRow(stableId: 1, displayText: "架构", rawText: "架构", annotation: nil, subtitle: nil, indexInPage: 0),
                MacCandidateRow(stableId: 2, displayText: "设计", rawText: "设计", annotation: nil, subtitle: nil, indexInPage: 1),
                MacCandidateRow(stableId: 3, displayText: "规范", rawText: "规范", annotation: nil, subtitle: nil, indexInPage: 2),
            ]
        )
        let slashVm = MacCandidateViewModel(
            visible: true,
            nextWordActive: false,
            preeditDisplay: "/alpha",
            rawPinyin: "/alpha",
            pageIndex: 0,
            totalPages: 1,
            selectedInPage: 0,
            hasPrevPage: false,
            hasNextPage: false,
            rows: [
                MacCandidateRow(stableId: 10, displayText: "α", rawText: "α", annotation: "希腊字母 alpha", subtitle: nil, indexInPage: 0),
                MacCandidateRow(stableId: 11, displayText: "∝", rawText: "∝", annotation: "正比于", subtitle: nil, indexInPage: 1),
            ]
        )

        let slashPlainVm = MacCandidateViewModel(
            visible: true,
            nextWordActive: false,
            preeditDisplay: "/alpha",
            rawPinyin: "/alpha",
            pageIndex: 0,
            totalPages: 1,
            selectedInPage: 0,
            hasPrevPage: false,
            hasNextPage: false,
            rows: [
                MacCandidateRow(stableId: 10, displayText: "α", rawText: "α", annotation: nil, subtitle: nil, indexInPage: 0),
                MacCandidateRow(stableId: 11, displayText: "∝", rawText: "∝", annotation: nil, subtitle: nil, indexInPage: 1),
            ]
        )

        for skinId: UInt8 in 0...3 {
            for orient: UInt8 in [0, 1] {
                let tok = preview.skinTokensFor(
                    skinId: skinId,
                    themeMode: 1,
                    orientation: orient,
                    uiScale: 100,
                    showHeaderDiagnostics: false,
                    systemDark: false
                )
                let view = CandidateCanvasView(frame: .zero)
                view.tokens = tok
                view.viewModel = nextWordVm
                let size = view.preferredPanelSize()
                XCTAssertGreaterThan(size.width, 140)
                XCTAssertGreaterThan(size.height, 40)
                view.frame = NSRect(origin: .zero, size: size)
                let rep = try XCTUnwrap(view.bitmapImageRepForCachingDisplay(in: view.bounds))
                view.cacheDisplay(in: view.bounds, to: rep)
                XCTAssertNotNil(rep.tiffRepresentation)
            }

            // Diagnostics enabled (vertical) activates `showAnnotations == true` so right-aligned
            // slash annotations are exercised and produce distinct rendered pixels.
            let annTok = preview.skinTokensFor(
                skinId: skinId,
                themeMode: 1,
                orientation: 0,
                uiScale: 100,
                showHeaderDiagnostics: true,
                systemDark: false
            )
            XCTAssertTrue(annTok.showAnnotations)
            let plainView = CandidateCanvasView(frame: .zero)
            plainView.tokens = annTok
            plainView.viewModel = slashPlainVm
            let plainSize = plainView.preferredPanelSize()
            plainView.frame = NSRect(origin: .zero, size: plainSize)
            let repPlain = try XCTUnwrap(plainView.bitmapImageRepForCachingDisplay(in: plainView.bounds))
            plainView.cacheDisplay(in: plainView.bounds, to: repPlain)

            let annView = CandidateCanvasView(frame: .zero)
            annView.tokens = annTok
            annView.viewModel = slashVm
            let annSize = annView.preferredPanelSize()
            XCTAssertGreaterThan(annSize.width, 140)
            annView.frame = NSRect(origin: .zero, size: annSize)
            let repAnn = try XCTUnwrap(annView.bitmapImageRepForCachingDisplay(in: annView.bounds))
            annView.cacheDisplay(in: annView.bounds, to: repAnn)
            XCTAssertNotEqual(repPlain.tiffRepresentation, repAnn.tiffRepresentation)
        }
    }

    func testCaretLocatorFlipAboveAndHorizontalClamp() {
        let fakeVisible = NSRect(x: 0, y: 0, width: 1440, height: 875)
        let panelSize = NSSize(width: 300, height: 220)

        // Near bottom-right edge -> must flip above caret and clamp inside right edge
        let bottomRightCaret = NSRect(x: 1300, y: 40, width: 2, height: 18)
        let flipped = CaretLocator.panelOrigin(
            caretRect: bottomRightCaret,
            panelSize: panelSize,
            visibleFrame: fakeVisible
        )
        XCTAssertGreaterThan(flipped.y, bottomRightCaret.maxY)
        XCTAssertLessThanOrEqual(flipped.x + panelSize.width, fakeVisible.maxX - 4)

        // Normal mid-screen caret -> must place panel below caret
        let midCaret = NSRect(x: 400, y: 500, width: 2, height: 18)
        let below = CaretLocator.panelOrigin(
            caretRect: midCaret,
            panelSize: panelSize,
            visibleFrame: fakeVisible
        )
        XCTAssertLessThan(below.y + panelSize.height, midCaret.minY)
    }

    func testGlassCandidatesKeepTheSkinLayout() throws {
        let tmp = FileManager.default.temporaryDirectory
            .appendingPathComponent("cnime-glass-test-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: tmp, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmp) }

        let engine = try MacImeEngine.newInMemoryForTests(dataDir: tmp.path)
        for text in ["码农输入法", "码农", "马", "吗", "妈妈"] {
            _ = try engine.applyDataActionJson(
                actionJson: #"{"action":"add_phrase","code":"mn","text":"\#(text)"}"#
            )
        }
        let session = engine.newSession()
        for ch in ["m", "n"] {
            _ = session.handleKeyEvent(event: MacKeyEvent(
                kind: .char, character: ch, shift: false, control: false, option: false, command: false
            ))
        }
        let vm = session.candidateViewModel()
        XCTAssertFalse(vm.rows.isEmpty)

        // Glass only changes the chrome: every skin keeps its own size (header, rows, pager) in
        // both orientations, with corners at least as round as the status bar's items.
        var gallery: [(NSImage, NSSize, CGFloat)] = []
        for skinId: UInt8 in 0...3 {
            for orient: UInt8 in [0, 1] {
                let tokens = engine.skinTokensFor(
                    skinId: skinId, themeMode: 1, orientation: orient, uiScale: 100,
                    showHeaderDiagnostics: false, systemDark: false
                )
                let plain = CandidateCanvasView(frame: .zero)
                plain.tokens = tokens
                plain.viewModel = vm
                let glass = CandidateCanvasView(frame: .zero)
                glass.glassMode = true
                glass.tokens = tokens
                glass.viewModel = vm
                let size = glass.preferredPanelSize()
                XCTAssertEqual(size, plain.preferredPanelSize(), "skin=\(skinId) orientation=\(orient)")
                let radius = glass.glassCornerRadius(for: size)
                XCTAssertGreaterThanOrEqual(radius, min(14, size.height / 2))
                XCTAssertGreaterThanOrEqual(radius, min(CGFloat(tokens.cornerRadiusPt), size.height / 2))
                XCTAssertLessThanOrEqual(radius, size.height / 2)

                glass.frame = NSRect(origin: .zero, size: size)
                let rep = try XCTUnwrap(glass.bitmapImageRepForCachingDisplay(in: glass.bounds))
                glass.cacheDisplay(in: glass.bounds, to: rep)
                let image = NSImage(size: size)
                image.addRepresentation(rep)
                gallery.append((image, size, radius))
            }
        }

        // Optional preview for eyeballing: CNIME_SNAPSHOT_DIR=/some/dir swift test
        if let dir = ProcessInfo.processInfo.environment["CNIME_SNAPSHOT_DIR"] {
            let cellW = (gallery.map(\.1.width).max() ?? 300) + 32
            let cellH = (gallery.map(\.1.height).max() ?? 200) + 32
            let out = NSImage(size: NSSize(width: cellW * 2, height: cellH * 4))
            out.lockFocus()
            NSColor(white: 0.95, alpha: 1).setFill()
            NSRect(origin: .zero, size: out.size).fill()
            for (i, (image, size, radius)) in gallery.enumerated() {
                let origin = NSPoint(x: CGFloat(i % 2) * cellW + 16, y: out.size.height - CGFloat(i / 2 + 1) * cellH + 16)
                let rect = NSRect(origin: origin, size: size)
                NSColor(white: 0.84, alpha: 1).setFill()
                NSBezierPath(roundedRect: rect, xRadius: radius, yRadius: radius).fill()
                image.draw(in: rect)
            }
            out.unlockFocus()
            let png = NSBitmapImageRep(data: try XCTUnwrap(out.tiffRepresentation))?
                .representation(using: .png, properties: [:])
            try XCTUnwrap(png).write(to: URL(fileURLWithPath: dir).appendingPathComponent("glass-candidates.png"))
        }
    }

    /// Writes status-bar-preview.png (CNIME_SNAPSHOT_DIR): the glass status bar, expanded and
    /// folded, over light and dark stand-ins for the glass.
    func testExportStatusBarPreview() throws {
        guard let dir = ProcessInfo.processInfo.environment["CNIME_SNAPSHOT_DIR"] else { return }
        let tmp = FileManager.default.temporaryDirectory
            .appendingPathComponent("cnime-bar-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: tmp, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmp) }
        let engine = try MacImeEngine.newInMemoryForTests(dataDir: tmp.path)

        func bar(dark: Bool, unit: Bool) throws -> NSImage {
            let tok = engine.skinTokens(systemDark: dark)
            let view = StatusBarView(frame: .zero)
            view.glassMode = true
            view.showsSpeedUnit = unit
            view.snapshot = engine.statusBarSnapshot(systemDark: dark)
            view.tokens = tok
            let frame = engine.renderSpeedPanelRgba(
                systemDark: dark, compact: false, scaleFactor: 2.0, glass: true, narrow: !unit, previewCpm: 86, shownCpm: nil)
            view.speedPanelImage = RgbaImageHelper.cgImage(width: frame.width, height: frame.height, rgba: frame.rgba)
            view.speedLabel = engine.speedPanelLabel(systemDark: dark, glass: true, previewCpm: 86, shownCpm: nil)
                .map { ($0.text, $0.color.nsColor.withAlphaComponent(CGFloat($0.alpha))) }
            let size = view.preferredSize()
            view.frame = NSRect(origin: .zero, size: size)
            let rep = try XCTUnwrap(view.bitmapImageRepForCachingDisplay(in: view.bounds))
            view.cacheDisplay(in: view.bounds, to: rep)
            let image = NSImage(size: size)
            image.addRepresentation(rep)
            return image
        }

        let cellW: CGFloat = 320, cellH: CGFloat = 64
        let out = NSImage(size: NSSize(width: cellW * 2, height: cellH * 2))
        out.lockFocus()
        for (col, dark) in [false, true].enumerated() {
            for (row, unit) in [false, true].enumerated() {
                let cell = NSRect(x: CGFloat(col) * cellW, y: CGFloat(row) * cellH, width: cellW, height: cellH)
                NSColor(white: dark ? 0.13 : 0.95, alpha: 1).setFill()
                cell.fill()
                let image = try bar(dark: dark, unit: unit)
                let capsule = NSRect(origin: NSPoint(x: cell.minX + 16, y: cell.midY - image.size.height / 2), size: image.size)
                NSColor(white: dark ? 0.42 : 0.84, alpha: 1).setFill()
                NSBezierPath(roundedRect: capsule, xRadius: capsule.height / 2, yRadius: capsule.height / 2).fill()
                image.draw(in: capsule)
            }
        }
        out.unlockFocus()
        let png = NSBitmapImageRep(data: try XCTUnwrap(out.tiffRepresentation))?
            .representation(using: .png, properties: [:])
        try XCTUnwrap(png).write(to: URL(fileURLWithPath: dir).appendingPathComponent("status-bar-preview.png"))
    }

    func testStatusBarPreferredSizesAndRgbaImages() throws {
        let tmp = FileManager.default.temporaryDirectory
            .appendingPathComponent("cnime-sb-test-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: tmp, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmp) }

        let engine = try MacImeEngine.newInMemoryForTests(dataDir: tmp.path)
        let snap = engine.statusBarSnapshot(systemDark: false)
        let tokens = engine.skinTokens(systemDark: false)
        XCTAssertEqual(snap.recentCpmSamples.count, 15)
        XCTAssertFalse(snap.horizontalCandidates)

        // Verify orientation toggle over UniFFI (`set_status_field("orientation", ...)`)
        try engine.setStatusField(field: "orientation", value: true, intValue: 1)
        XCTAssertTrue(engine.statusBarSnapshot(systemDark: false).horizontalCandidates)
        try engine.setStatusField(field: "orientation", value: false, intValue: 0)
        XCTAssertFalse(engine.statusBarSnapshot(systemDark: false).horizontalCandidates)

        let bar = StatusBarView(frame: .zero)
        bar.snapshot = snap
        bar.tokens = tokens
        let size = bar.preferredSize()
        XCTAssertEqual(size.height, StatusBarView.expandedHeight)
        XCTAssertGreaterThan(size.width, 150)

        let panel = engine.renderSpeedPanelRgba(systemDark: false, compact: false, scaleFactor: 2.0, glass: false, narrow: false, previewCpm: nil, shownCpm: nil)
        XCTAssertNotNil(RgbaImageHelper.cgImage(width: panel.width, height: panel.height, rgba: panel.rgba))

        // Expanded capsule width matches exact layout:
        // [8 pad] [24 panda] [6 gap] [28 mode] [11 sep] [80 meter] [11 sep] [28 punct] [optional 26 menu] [8 pad]
        let hasMode = snap.showModeIcon || snap.showModeText
        let hasTools = snap.showPunctuation || snap.showSettingsButton
        var expected: CGFloat = 8 + 24 // padding + panda brand emblem
        if hasMode {
            expected += 6 + (snap.showModeText ? 44 : 28)
            if snap.speedometer || hasTools { expected += 11 }
        } else if snap.speedometer || hasTools {
            expected += 2
        }
        if snap.speedometer {
            expected += (hasMode ? 0 : 4) + 80
            if hasTools { expected += 11 }
        }
        let afterSeparator = hasMode || snap.speedometer
        if snap.showPunctuation { expected += (afterSeparator ? 0 : 4) + 28 }
        if snap.showSettingsButton { expected += ((afterSeparator && !snap.showPunctuation) ? 0 : 4) + 26 }
        expected += 8
        XCTAssertEqual(size.width, ceil(expected))

        bar.glassMode = true
        XCTAssertEqual(bar.preferredSize(), size, "glass chrome must not change the layout")

        // Morph A · 极简微豆 (`102 × 34pt` with compact speedometer, `56 × 34pt` without speedometer,
        // `36 × 34pt` icon-only without mode or speedometer)
        var collapsedSnap = snap
        collapsedSnap.collapsed = true
        collapsedSnap.showModeIcon = true
        collapsedSnap.speedometer = true
        collapsedSnap.speedIsMatrix = false
        bar.snapshot = collapsedSnap
        XCTAssertEqual(bar.preferredSize(), NSSize(width: 102, height: 34))

        collapsedSnap.speedometer = false
        bar.snapshot = collapsedSnap
        XCTAssertEqual(bar.preferredSize(), NSSize(width: 56, height: 34))
        bar.frame = NSRect(origin: .zero, size: bar.preferredSize())
        let beanRep = try XCTUnwrap(bar.bitmapImageRepForCachingDisplay(in: bar.bounds))
        bar.cacheDisplay(in: bar.bounds, to: beanRep)
        XCTAssertGreaterThanOrEqual(beanRep.pixelsWide, 56)
        XCTAssertEqual(beanRep.size.width, 56, accuracy: 0.5)
        XCTAssertNotNil(beanRep.tiffRepresentation)

        collapsedSnap.showModeIcon = false
        collapsedSnap.showModeText = false
        bar.snapshot = collapsedSnap
        XCTAssertEqual(bar.preferredSize(), NSSize(width: 36, height: 34))

        // Restore expanded snapshot for narrow-meter and dot-matrix assertions
        bar.snapshot = snap
        bar.glassMode = false

        // Without 字/分 the meter keeps only its digits: 30 pt narrower, and so is its image.
        bar.showsSpeedUnit = false
        XCTAssertEqual(bar.preferredSize().width, size.width - (snap.speedometer ? 30 : 0))
        let narrow = engine.renderSpeedPanelRgba(systemDark: false, compact: false, scaleFactor: 2.0, glass: true, narrow: true, previewCpm: nil, shownCpm: nil)
        XCTAssertEqual(narrow.width, 100, "50 pt at 2x")
        bar.showsSpeedUnit = true

        // The seven-segment meter carries its 字/分 label on both chromes, as on Windows.
        let glassPanel = engine.renderSpeedPanelRgba(systemDark: false, compact: false, scaleFactor: 2.0, glass: true, narrow: false, previewCpm: nil, shownCpm: nil)
        XCTAssertEqual(glassPanel.width, 160, "80 pt at 2x")
        if snap.speedometer {
            XCTAssertEqual(engine.speedPanelLabel(systemDark: false, glass: true, previewCpm: nil, shownCpm: nil)?.text, "字/分")
            XCTAssertEqual(engine.speedPanelLabel(systemDark: false, glass: false, previewCpm: nil, shownCpm: nil)?.text, "字/分")
        }

        // Dot matrix stays 80 pt wide even when 字/分 is switched off.
        if let jsonData = engine.configJson().data(using: .utf8),
           var cfg = try JSONSerialization.jsonObject(with: jsonData) as? [String: Any],
           var prefs = cfg["preferences"] as? [String: Any],
           var app = prefs["appearance"] as? [String: Any],
           var speedLight = app["speed_light"] as? [String: Any] {
            speedLight["style"] = 6 // ime_preferences::SPEED_STYLE_MATRIX
            app["speed_light"] = speedLight
            prefs["appearance"] = app
            cfg["preferences"] = prefs
            let updatedData = try JSONSerialization.data(withJSONObject: cfg)
            let updatedJson = try XCTUnwrap(String(data: updatedData, encoding: .utf8))
            try engine.updateConfigJson(json: updatedJson)
            let matrixSnap = engine.statusBarSnapshot(systemDark: false)
            XCTAssertTrue(matrixSnap.speedIsMatrix)
            bar.snapshot = matrixSnap
            let matrixFull = bar.preferredSize()
            bar.showsSpeedUnit = false
            XCTAssertEqual(bar.preferredSize(), matrixFull, "dot matrix keeps full width when 字/分 is off")
        }

        // ui_scale scales candidate fonts, row heights, and selection indicator bars proportionally up to 200%.
        let tokens100 = engine.skinTokensFor(
            skinId: 0, themeMode: 1, orientation: 0, uiScale: 100,
            showHeaderDiagnostics: false, systemDark: false
        )
        let tokens150 = engine.skinTokensFor(
            skinId: 0, themeMode: 1, orientation: 0, uiScale: 150,
            showHeaderDiagnostics: false, systemDark: false
        )
        XCTAssertEqual(tokens150.candidateFontPt, tokens100.candidateFontPt * 1.5, accuracy: 0.01)
        XCTAssertEqual(tokens150.rowHeightPt, tokens100.rowHeightPt * 1.5, accuracy: 0.01)
        XCTAssertEqual(tokens150.selectionBarWidthPt, tokens100.selectionBarWidthPt * 1.5, accuracy: 0.01)
        XCTAssertEqual(tokens150.selectionBarHeightPt, tokens100.selectionBarHeightPt * 1.5, accuracy: 0.01)
    }

    func testDockedOriginPreservesNearEdgesAcrossResolutionChange() {
        let size = NSSize(width: 220, height: 36)
        let savedWork = NSRect(x: 0, y: 0, width: 2560, height: 1415)
        let targetWork = NSRect(x: 0, y: 0, width: 1440, height: 875)

        // Bottom-right anchored (28 pt from right, 42 pt from bottom)
        let savedBottomRight = NSPoint(x: 2560 - size.width - 28, y: 42)
        let restoredBottomRight = StatusBarPanelController.resolveDockedOrigin(
            savedOrigin: savedBottomRight,
            savedWorkArea: savedWork,
            targetWorkArea: targetWork,
            size: size
        )
        XCTAssertEqual(restoredBottomRight.x, 1440 - size.width - 28, accuracy: 0.5)
        XCTAssertEqual(restoredBottomRight.y, 42, accuracy: 0.5)

        // Top-left anchored (16 pt from left, 20 pt from top)
        let savedTopLeft = NSPoint(x: 16, y: 1415 - size.height - 20)
        let restoredTopLeft = StatusBarPanelController.resolveDockedOrigin(
            savedOrigin: savedTopLeft,
            savedWorkArea: savedWork,
            targetWorkArea: targetWork,
            size: size
        )
        XCTAssertEqual(restoredTopLeft.x, 16, accuracy: 0.5)
        XCTAssertEqual(restoredTopLeft.y, 875 - size.height - 20, accuracy: 0.5)
    }

    func testPreviewOnlyEngineAndMaxScaleCandidateRender() throws {
        let preview = try MacImeEngine.newPreviewOnly()
        let tok200 = preview.skinTokensFor(
            skinId: 0,
            themeMode: 1,
            orientation: 1,
            uiScale: 200,
            showHeaderDiagnostics: false,
            systemDark: false
        )
        XCTAssertEqual(tok200.uiScalePct, 200)
        let view = CandidateCanvasView(frame: .zero)
        view.tokens = tok200
        view.viewModel = MacCandidateViewModel(
            visible: true,
            nextWordActive: false,
            preeditDisplay: "manongshurufaceshichangdu",
            rawPinyin: "manongshurufaceshichangdu",
            pageIndex: 0,
            totalPages: 2,
            selectedInPage: 0,
            hasPrevPage: false,
            hasNextPage: true,
            rows: [
                MacCandidateRow(stableId: 1, displayText: "码农输入法", rawText: "码农输入法", annotation: "组合 #1", subtitle: nil, indexInPage: 0),
                MacCandidateRow(stableId: 2, displayText: "测试", rawText: "测试", annotation: nil, subtitle: nil, indexInPage: 1),
            ]
        )
        let size = view.preferredPanelSize()
        XCTAssertGreaterThan(size.width, 300)
        XCTAssertGreaterThan(size.height, 80)
    }

    func testClassicsInlineSubtitleKeepsZeroPanelSizeDeltaAndPaints() throws {
        let preview = try MacImeEngine.newPreviewOnly()
        let plainRows: [MacCandidateRow] = [
            MacCandidateRow(stableId: 1, displayText: "芝麻开门", rawText: "芝麻开门", annotation: nil, subtitle: nil, indexInPage: 0),
            MacCandidateRow(stableId: 2, displayText: "芝麻", rawText: "芝麻", annotation: nil, subtitle: nil, indexInPage: 1),
            MacCandidateRow(stableId: 3, displayText: "只", rawText: "只", annotation: nil, subtitle: nil, indexInPage: 2),
            MacCandidateRow(stableId: 4, displayText: "知", rawText: "知", annotation: nil, subtitle: nil, indexInPage: 3),
            MacCandidateRow(stableId: 5, displayText: "直", rawText: "直", annotation: nil, subtitle: nil, indexInPage: 4),
        ]
        let subRows: [MacCandidateRow] = [
            MacCandidateRow(stableId: 1, displayText: "芝麻开门", rawText: "芝麻开门", annotation: nil, subtitle: "一千零一夜", indexInPage: 0),
            plainRows[1],
            plainRows[2],
            plainRows[3],
            plainRows[4],
        ]
        let plainVm = MacCandidateViewModel(
            visible: true,
            nextWordActive: false,
            preeditDisplay: "zhima",
            rawPinyin: "zhima",
            pageIndex: 0,
            totalPages: 1,
            selectedInPage: 0,
            hasPrevPage: false,
            hasNextPage: false,
            rows: plainRows
        )
        let subVm = MacCandidateViewModel(
            visible: true,
            nextWordActive: false,
            preeditDisplay: "zhima",
            rawPinyin: "zhima",
            pageIndex: 0,
            totalPages: 1,
            selectedInPage: 0,
            hasPrevPage: false,
            hasNextPage: false,
            rows: subRows
        )

        for skinId: UInt8 in 0...3 {
            for orient: UInt8 in [0, 1] {
                let tok = preview.skinTokensFor(
                    skinId: skinId,
                    themeMode: 1,
                    orientation: orient,
                    uiScale: 100,
                    showHeaderDiagnostics: false,
                    systemDark: false
                )
                let plainView = CandidateCanvasView(frame: .zero)
                plainView.tokens = tok
                plainView.viewModel = plainVm

                let subView = CandidateCanvasView(frame: .zero)
                subView.tokens = tok
                subView.viewModel = subVm

                let plainSize = plainView.preferredPanelSize()
                let subSize = subView.preferredPanelSize()
                XCTAssertEqual(
                    plainSize,
                    subSize,
                    "inline classics subtitle must cause 0pt panel size delta (skin=\(skinId), orient=\(orient))"
                )

                plainView.frame = NSRect(origin: .zero, size: plainSize)
                subView.frame = NSRect(origin: .zero, size: subSize)
                let repPlain = try XCTUnwrap(plainView.bitmapImageRepForCachingDisplay(in: plainView.bounds))
                plainView.cacheDisplay(in: plainView.bounds, to: repPlain)
                let repSub = try XCTUnwrap(subView.bitmapImageRepForCachingDisplay(in: subView.bounds))
                subView.cacheDisplay(in: subView.bounds, to: repSub)
                XCTAssertNotEqual(
                    repPlain.tiffRepresentation,
                    repSub.tiffRepresentation,
                    "inline classics subtitle must render visible pixels (skin=\(skinId), orient=\(orient))"
                )

                var disabledTok = tok
                disabledTok.showClassicsSubtitle = false
                let disabledView = CandidateCanvasView(frame: .zero)
                disabledView.tokens = disabledTok
                disabledView.viewModel = subVm
                disabledView.frame = NSRect(origin: .zero, size: subSize)
                let repDisabled = try XCTUnwrap(disabledView.bitmapImageRepForCachingDisplay(in: disabledView.bounds))
                disabledView.cacheDisplay(in: disabledView.bounds, to: repDisabled)
                XCTAssertEqual(
                    repPlain.tiffRepresentation,
                    repDisabled.tiffRepresentation,
                    "disabling showClassicsSubtitle must suppress inline subtitle cleanly (skin=\(skinId), orient=\(orient))"
                )
            }
        }
    }

    func testNetProtocolV2ExportsAndQrVersionInspection() {
        XCTAssertEqual(localNetProtocolVersion(), 2)

        let validFp = String(repeating: "A", count: 64)
        let validNonce = String(repeating: "A", count: 43)
        let validQr = inspectPairingQrVersion(
            uri: "cnime://pair?v=3&pv=2&fp=\(validFp)&addr=192.168.1.2:41890&nonce=\(validNonce)"
        )
        XCTAssertEqual(validQr, .compatibleV2)

        let oldQr = inspectPairingQrVersion(uri: "cnime://pair?v=2&fp=abc&addr=192.168.1.2:41890&nonce=xyz")
        XCTAssertEqual(oldQr, .remoteTooOld(localPv: 2, remotePv: 1))

        let futureQr = inspectPairingQrVersion(uri: "cnime://pair?v=4&pv=3&extra=1")
        XCTAssertEqual(futureQr, .localTooOld(localPv: 2, remotePv: 3))

        let malformed = inspectPairingQrVersion(uri: "https://example.com/pair")
        if case .malformed(let reason) = malformed {
            XCTAssertFalse(reason.isEmpty)
        } else {
            XCTFail("expected .malformed for non-cnime URI, got \(malformed)")
        }
    }
}
