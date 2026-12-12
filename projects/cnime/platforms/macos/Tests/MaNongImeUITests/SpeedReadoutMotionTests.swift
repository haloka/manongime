import AppKit
import CnimeMacosFfi
import MaNongImeShared
import MaNongImeUI
import XCTest

final class SpeedReadoutMotionTests: XCTestCase {
    func testBoostNeedsAClearRiseFromRealTyping() {
        XCTAssertTrue(SpeedReadoutMotion.isBoost(from: 40, to: 50))
        XCTAssertTrue(SpeedReadoutMotion.isBoost(from: 20, to: 25))
        XCTAssertFalse(SpeedReadoutMotion.isBoost(from: 0, to: 30), "starting from idle is not a boost")
        XCTAssertFalse(SpeedReadoutMotion.isBoost(from: 40, to: 44), "under 5 字/分")
        XCTAssertFalse(SpeedReadoutMotion.isBoost(from: 120, to: 130), "under an eighth of 120")
        XCTAssertTrue(SpeedReadoutMotion.isBoost(from: 120, to: 135))
        XCTAssertFalse(SpeedReadoutMotion.isBoost(from: 5, to: 15), "not typing yet")
        XCTAssertFalse(SpeedReadoutMotion.isBoost(from: 80, to: 60), "slowing down")
    }

    func testRecordOnlyAgainstABestWorthBeating() {
        XCTAssertTrue(SpeedReadoutMotion.isRecord(91, previousBest: 90))
        XCTAssertFalse(SpeedReadoutMotion.isRecord(90, previousBest: 90))
        XCTAssertFalse(SpeedReadoutMotion.isRecord(40, previousBest: 30), "first words of the day")
    }

    func testDigitsRollWithEaseOutAndEffectsExpire() {
        var m = SpeedReadoutMotion()
        XCTAssertFalse(m.update(cpm: 50, todayBest: 70, now: 0, reduceMotion: false), "first reading just shows")
        XCTAssertEqual(m.shownCpm, 50)

        XCTAssertTrue(m.update(cpm: 80, todayBest: 80, now: 1, reduceMotion: false))
        XCTAssertNotNil(m.boostPhase(now: 1), "50 → 80 is a boost")
        XCTAssertNotNil(m.recordPhase(now: 1), "80 beats the best of 70")
        XCTAssertEqual(m.shownCpm, 50, "starts from where it was")

        m.step(now: 1 + SpeedReadoutMotion.rollDuration / 2)
        let mid = try! XCTUnwrap(m.shownCpm)
        XCTAssertGreaterThan(mid, 65, "ease-out: past halfway at half time")
        XCTAssertLessThan(mid, 80)

        m.step(now: 1 + SpeedReadoutMotion.rollDuration)
        XCTAssertEqual(m.shownCpm, 80)
        XCTAssertTrue(m.isAnimating, "the record glow outlasts the roll")
        XCTAssertFalse(m.step(now: 1 + SpeedReadoutMotion.recordDuration + 0.01))
        XCTAssertNil(m.boostPhase(now: 3))
        XCTAssertNil(m.recordPhase(now: 3))
    }

    func testSteadyFastTypingDoesNotRepeatTheEffects() {
        var m = SpeedReadoutMotion()
        m.update(cpm: 70, todayBest: 70, now: 0, reduceMotion: false)
        m.update(cpm: 90, todayBest: 90, now: 1, reduceMotion: false)
        m.step(now: 1.6)
        XCTAssertNil(m.boostPhase(now: 1.6))
        m.update(cpm: 110, todayBest: 110, now: 1.7, reduceMotion: false)
        XCTAssertNil(m.boostPhase(now: 1.7), "within the cooldown")
        let glow = try! XCTUnwrap(m.recordPhase(now: 1.7), "the glow from 1s is still running")
        XCTAssertEqual(Double(glow), 0.7 / SpeedReadoutMotion.recordDuration, accuracy: 0.01, "not restarted")
        XCTAssertTrue(m.isAnimating, "the digits still roll")
        m.step(now: 2.5)
        m.update(cpm: 130, todayBest: 130, now: 2.5, reduceMotion: false)
        XCTAssertNotNil(m.boostPhase(now: 2.5), "after the cooldown")
    }

    func testSlowingDownOnlyRolls() {
        var m = SpeedReadoutMotion()
        m.update(cpm: 90, todayBest: 90, now: 0, reduceMotion: false)
        XCTAssertTrue(m.update(cpm: 60, todayBest: 90, now: 1, reduceMotion: false))
        XCTAssertNil(m.boostPhase(now: 1))
        XCTAssertNil(m.recordPhase(now: 1))
        XCTAssertFalse(m.step(now: 2))
        XCTAssertEqual(m.shownCpm, 60)
    }

    func testReduceMotionJustChangesTheDigits() {
        var m = SpeedReadoutMotion()
        m.update(cpm: 50, todayBest: 70, now: 0, reduceMotion: true)
        XCTAssertFalse(m.update(cpm: 120, todayBest: 120, now: 1, reduceMotion: true))
        XCTAssertEqual(m.shownCpm, 120)
        XCTAssertFalse(m.isAnimating)
    }

    func testDayRolloverOrResetAllowsNewRecordAndMidRollUpdateContinuesSmoothly() {
        var m = SpeedReadoutMotion()
        m.update(cpm: 140, todayBest: 140, now: 0, reduceMotion: false)
        // Simulate midnight rollover or cleared stats: todayBest drops to 0.
        m.reset(todayBest: 0)
        XCTAssertFalse(m.update(cpm: 70, todayBest: 70, now: 1, reduceMotion: false))
        XCTAssertTrue(m.update(cpm: 85, todayBest: 85, now: 2, reduceMotion: false))
        XCTAssertNotNil(m.recordPhase(now: 2), "should celebrate new day's best after todayBest dropped")

        // Mid-roll update should advance from interpolated reading rather than old rollFrom.
        XCTAssertTrue(m.update(cpm: 120, todayBest: 120, now: 2 + SpeedReadoutMotion.rollDuration / 2, reduceMotion: false))
        let mid = try! XCTUnwrap(m.shownCpm)
        XCTAssertGreaterThan(mid, 77)
        XCTAssertLessThan(mid, 85)
    }

    /// Writes speed-effects.png (CNIME_SNAPSHOT_DIR): frames of the after-images (top rows, the last one without glass) and
    /// the record glow (bottom rows), light and dark, with and without 字/分.
    func testExportSpeedEffectFrames() throws {
        guard let dir = ProcessInfo.processInfo.environment["CNIME_SNAPSHOT_DIR"] else { return }
        let tmp = FileManager.default.temporaryDirectory
            .appendingPathComponent("cnime-fx-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: tmp, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmp) }
        let engine = try MacImeEngine.newInMemoryForTests(dataDir: tmp.path)

        func bar(dark: Bool, unit: Bool, glass: Bool, boost: CGFloat?, record: CGFloat?) throws -> NSImage {
            let view = StatusBarView(frame: .zero)
            view.glassMode = glass
            view.showsSpeedUnit = unit
            view.snapshot = engine.statusBarSnapshot(systemDark: dark)
            view.tokens = engine.skinTokens(systemDark: dark)
            let frame = engine.renderSpeedPanelRgba(
                systemDark: dark, compact: false, scaleFactor: 2.0, glass: glass, narrow: !unit,
                previewCpm: 128, shownCpm: nil
            )
            view.speedPanelImage = RgbaImageHelper.cgImage(width: frame.width, height: frame.height, rgba: frame.rgba)
            if !glass && boost != nil {
                let trail = engine.renderSpeedPanelRgba(
                    systemDark: dark, compact: false, scaleFactor: 2.0, glass: true, narrow: !unit,
                    previewCpm: 128, shownCpm: nil
                )
                view.speedBoostImage = RgbaImageHelper.cgImage(width: trail.width, height: trail.height, rgba: trail.rgba)
            }
            view.speedLabel = engine.speedPanelLabel(systemDark: dark, glass: glass, previewCpm: 128, shownCpm: nil)
                .map { ($0.text, $0.color.nsColor.withAlphaComponent(CGFloat($0.alpha))) }
            view.speedBoostPhase = boost
            view.speedRecordPhase = record
            let size = view.preferredSize()
            view.frame = NSRect(origin: .zero, size: size)
            let rep = try XCTUnwrap(view.bitmapImageRepForCachingDisplay(in: view.bounds))
            view.cacheDisplay(in: view.bounds, to: rep)
            let image = NSImage(size: size)
            image.addRepresentation(rep)
            return image
        }

        let phases: [CGFloat] = [0.15, 0.3, 0.45, 0.6, 0.8]
        let rows: [(dark: Bool, unit: Bool, glass: Bool, record: Bool)] = [
            (false, true, true, false), (true, true, true, false), (false, false, true, false), (false, true, false, false),
            (false, true, true, true), (true, true, true, true), (true, false, true, true),
        ]
        // Drawn at twice the size, to judge the effects.
        let zoom: CGFloat = 2
        let cellW: CGFloat = 230 * zoom, cellH: CGFloat = 48 * zoom
        let out = NSImage(size: NSSize(width: cellW * CGFloat(phases.count), height: cellH * CGFloat(rows.count)))
        out.lockFocus()
        for (r, row) in rows.enumerated() {
            for (c, p) in phases.enumerated() {
                let cell = NSRect(x: CGFloat(c) * cellW, y: out.size.height - CGFloat(r + 1) * cellH, width: cellW, height: cellH)
                NSColor(white: row.dark ? 0.13 : 0.95, alpha: 1).setFill()
                cell.fill()
                let image = try bar(dark: row.dark, unit: row.unit, glass: row.glass, boost: row.record ? nil : p, record: row.record ? p : nil)
                let size = NSSize(width: image.size.width * zoom, height: image.size.height * zoom)
                let capsule = NSRect(origin: NSPoint(x: cell.minX + 8, y: cell.midY - size.height / 2), size: size)
                NSColor(white: row.dark ? 0.42 : 0.84, alpha: 1).setFill()
                NSBezierPath(roundedRect: capsule, xRadius: capsule.height / 2, yRadius: capsule.height / 2).fill()
                image.draw(in: capsule)
            }
        }
        out.unlockFocus()
        let png = NSBitmapImageRep(data: try XCTUnwrap(out.tiffRepresentation))?
            .representation(using: .png, properties: [:])
        try XCTUnwrap(png).write(to: URL(fileURLWithPath: dir).appendingPathComponent("speed-effects.png"))
    }
}
