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

        let panel = engine.renderSpeedPanelRgba(systemDark: false, compact: false, scaleFactor: 2.0)
        XCTAssertNotNil(RgbaImageHelper.cgImage(width: panel.width, height: panel.height, rgba: panel.rgba))
    }
}
