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

    func testGlassCandidateStripIsOneCapsuleRow() throws {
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

        // Glass follows the skin's layout: one capsule row for horizontal, a rounded list for vertical.
        let tokens = engine.skinTokensFor(
            skinId: 0, themeMode: 1, orientation: 1, uiScale: 100,
            showHeaderDiagnostics: false, systemDark: false
        )
        let view = CandidateCanvasView(frame: .zero)
        view.glassMode = true
        view.tokens = tokens
        view.viewModel = vm
        let size = view.preferredPanelSize()
        XCTAssertLessThan(size.height, 60, "one row, no pinyin header")
        XCTAssertGreaterThan(size.width, size.height * 2)
        XCTAssertEqual(view.glassCornerRadius(for: size), size.height / 2)

        let list = CandidateCanvasView(frame: .zero)
        list.glassMode = true
        list.tokens = engine.skinTokensFor(
            skinId: 0, themeMode: 1, orientation: 0, uiScale: 100,
            showHeaderDiagnostics: false, systemDark: false
        )
        list.viewModel = vm
        let listSize = list.preferredPanelSize()
        if vm.rows.count > 1 {
            XCTAssertGreaterThan(listSize.height, size.height * 1.5, "one row per candidate")
        }
        XCTAssertEqual(list.glassCornerRadius(for: listSize), 14)

        // Optional preview for eyeballing the layout: CNIME_SNAPSHOT_DIR=/some/dir swift test
        if let dir = ProcessInfo.processInfo.environment["CNIME_SNAPSHOT_DIR"] {
            view.frame = NSRect(origin: .zero, size: size)
            let strip = try XCTUnwrap(view.bitmapImageRepForCachingDisplay(in: view.bounds))
            view.cacheDisplay(in: view.bounds, to: strip)
            let image = NSImage(size: size)
            image.addRepresentation(strip)
            let out = NSImage(size: size)
            out.lockFocus()
            // Stand-in for the glass, which only the window server can draw.
            NSColor(white: 0.62, alpha: 1).setFill()
            NSBezierPath(roundedRect: NSRect(origin: .zero, size: size), xRadius: size.height / 2, yRadius: size.height / 2).fill()
            image.draw(in: NSRect(origin: .zero, size: size))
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

        func bar(dark: Bool) throws -> NSImage {
            let tok = engine.skinTokens(systemDark: dark)
            let view = StatusBarView(frame: .zero)
            view.glassMode = true
            view.snapshot = engine.statusBarSnapshot(systemDark: dark)
            view.tokens = tok
            let frame = engine.renderSpeedPanelRgba(
                systemDark: dark, compact: false, scaleFactor: 2.0, glass: true, previewCpm: 86
            )
            view.speedPanelImage = RgbaImageHelper.cgImage(width: frame.width, height: frame.height, rgba: frame.rgba)
            view.speedLabel = engine.speedPanelLabel(systemDark: dark, glass: true, previewCpm: 86)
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
        let out = NSImage(size: NSSize(width: cellW * 2, height: cellH))
        out.lockFocus()
        for (col, dark) in [false, true].enumerated() {
            let cell = NSRect(x: CGFloat(col) * cellW, y: 0, width: cellW, height: cellH)
            NSColor(white: dark ? 0.13 : 0.95, alpha: 1).setFill()
            cell.fill()
            let image = try bar(dark: dark)
            let capsule = NSRect(origin: NSPoint(x: cell.minX + 16, y: cell.midY - image.size.height / 2), size: image.size)
            // Stand-in for the glass, which only the window server can draw.
            NSColor(white: dark ? 0.42 : 0.84, alpha: 1).setFill()
            NSBezierPath(roundedRect: capsule, xRadius: capsule.height / 2, yRadius: capsule.height / 2).fill()
            image.draw(in: capsule)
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
        let bar = StatusBarView(frame: .zero)
        bar.snapshot = snap
        bar.tokens = tokens
        let size = bar.preferredSize()
        XCTAssertEqual(size.height, 34)
        XCTAssertGreaterThan(size.width, 150)

        let panel = engine.renderSpeedPanelRgba(systemDark: false, compact: false, scaleFactor: 2.0, glass: false, previewCpm: nil)
        XCTAssertNotNil(RgbaImageHelper.cgImage(width: panel.width, height: panel.height, rgba: panel.rgba))

        // The width is exactly the drawn items plus the same 8 pt padding on both sides:
        // 码 | 中 | meter | ，。 ⚙, with a 1 pt line and 5 pt either side between groups.
        let hasMode = snap.showModeIcon || snap.showModeText
        let hasTools = snap.showPunctuation || snap.showSettingsButton
        var expected: CGFloat = 8 + 26 // padding + brand badge
        if hasMode {
            expected += 6 + (snap.showModeText ? 44 : 28)
            if snap.speedometer || hasTools { expected += 11 }
        } else {
            expected += 2
        }
        if snap.speedometer {
            expected += (hasMode ? 0 : 4) + 80
            if hasTools { expected += 11 }
        }
        let afterSeparator = hasMode || snap.speedometer
        if snap.showPunctuation { expected += (afterSeparator ? 0 : 4) + 36 }
        if snap.showSettingsButton { expected += ((afterSeparator && !snap.showPunctuation) ? 0 : 4) + 26 }
        expected += 8
        XCTAssertEqual(size.width, ceil(expected))

        bar.glassMode = true
        XCTAssertEqual(bar.preferredSize(), size, "glass chrome must not change the layout")

        // The seven-segment meter carries its 字/分 label on both chromes, as on Windows.
        let glassPanel = engine.renderSpeedPanelRgba(systemDark: false, compact: false, scaleFactor: 2.0, glass: true, previewCpm: nil)
        XCTAssertEqual(glassPanel.width, 160, "80 pt at 2x")
        if snap.speedometer {
            XCTAssertEqual(engine.speedPanelLabel(systemDark: false, glass: true, previewCpm: nil)?.text, "字/分")
            XCTAssertEqual(engine.speedPanelLabel(systemDark: false, glass: false, previewCpm: nil)?.text, "字/分")
        }
    }
}
