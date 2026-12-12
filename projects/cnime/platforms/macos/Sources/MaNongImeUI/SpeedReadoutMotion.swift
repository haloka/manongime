import AppKit
import QuartzCore

/// When the status bar's speed readout animates, and how far along each effect is.
///
/// Three effects, all short and only for the seven-segment readout:
/// - the digits roll to a new reading instead of jumping (up or down);
/// - a clear rise in speed leaves fading after-images behind the digits ("加速");
/// - beating today's best lights up the bar once.
/// With "减少动态效果" (Reduce Motion) on, nothing animates and the digits just change.
public struct SpeedReadoutMotion {
    public static let rollDuration: CFTimeInterval = 0.35
    public static let boostDuration: CFTimeInterval = 0.5
    public static let recordDuration: CFTimeInterval = 0.9
    /// So steady fast typing does not keep the after-images running.
    public static let boostCooldown: CFTimeInterval = 1.2
    public static let recordCooldown: CFTimeInterval = 8

    /// A rise counts as speeding up when it is at least 5 字/分 and an eighth of the old speed,
    /// from a reading that already means typing (20 字/分 or more).
    public static func isBoost(from old: UInt32, to new: UInt32) -> Bool {
        guard old >= 20, new > old else { return false }
        return new - old >= max(5, old / 8)
    }

    /// Beating a best worth celebrating: not the first few words of the day.
    public static func isRecord(_ cpm: UInt32, previousBest: UInt32) -> Bool {
        previousBest >= 60 && cpm > previousBest
    }

    public static func easeOut(_ t: Double) -> Double {
        let c = min(max(t, 0), 1)
        return 1 - pow(1 - c, 3)
    }

    // MARK: State

    /// The value the digits show right now (between readings while rolling).
    public private(set) var shown: Double?
    private var rollFrom: Double = 0
    private var rollTo: Double = 0
    private var rollStart: CFTimeInterval?
    private var boostStart: CFTimeInterval?
    private var recordStart: CFTimeInterval?
    private var lastBoost: CFTimeInterval = -.infinity
    private var lastRecord: CFTimeInterval = -.infinity
    private var lastBest: UInt32?

    public init() {}

    /// A new live reading. Returns whether something is now animating.
    @discardableResult
    public mutating func update(cpm: UInt32, todayBest: UInt32, now: CFTimeInterval, reduceMotion: Bool) -> Bool {
        defer { lastBest = todayBest }
        guard shown != nil, !reduceMotion else {
            shown = Double(cpm)
            rollStart = nil
            boostStart = nil
            recordStart = nil
            return false
        }
        if let start = rollStart {
            let t = (now - start) / Self.rollDuration
            if t >= 1 {
                shown = rollTo
                rollStart = nil
            } else if t > 0 {
                shown = rollFrom + (rollTo - rollFrom) * Self.easeOut(t)
            }
        }
        let current = shown ?? Double(cpm)
        let previousTarget = UInt32(max(0, rollTo.rounded()))
        if rollStart == nil, UInt32(max(0, current.rounded())) == cpm { return isAnimating }
        if rollStart != nil, previousTarget == cpm { return isAnimating }
        let from = UInt32(max(0, current.rounded()))
        if Self.isBoost(from: from, to: cpm), now - lastBoost >= Self.boostCooldown {
            boostStart = now
            lastBoost = now
        }
        if let best = lastBest, Self.isRecord(cpm, previousBest: best), now - lastRecord >= Self.recordCooldown {
            recordStart = now
            lastRecord = now
        }
        rollFrom = current
        rollTo = Double(cpm)
        rollStart = now
        return true
    }

    /// Advances to `now`; returns whether anything is still animating.
    @discardableResult
    public mutating func step(now: CFTimeInterval) -> Bool {
        if let start = rollStart {
            let t = (now - start) / Self.rollDuration
            if t >= 1 {
                shown = rollTo
                rollStart = nil
            } else {
                shown = rollFrom + (rollTo - rollFrom) * Self.easeOut(t)
            }
        }
        if let start = boostStart, now - start >= Self.boostDuration { boostStart = nil }
        if let start = recordStart, now - start >= Self.recordDuration { recordStart = nil }
        return isAnimating
    }

    public var isAnimating: Bool { rollStart != nil || boostStart != nil || recordStart != nil }

    /// The digits to draw now.
    public var shownCpm: UInt32? { shown.map { UInt32(max(0, $0.rounded())) } }

    /// 0...1 through the after-images, nil when none.
    public func boostPhase(now: CFTimeInterval) -> CGFloat? {
        boostStart.map { CGFloat(min(max((now - $0) / Self.boostDuration, 0), 1)) }
    }

    /// 0...1 through the record glow, nil when none.
    public func recordPhase(now: CFTimeInterval) -> CGFloat? {
        recordStart.map { CGFloat(min(max((now - $0) / Self.recordDuration, 0), 1)) }
    }

    /// Back to no reading, e.g. when the meter is switched off.
    public mutating func reset(todayBest: UInt32? = nil) {
        self = SpeedReadoutMotion()
        lastBest = todayBest
    }
}
