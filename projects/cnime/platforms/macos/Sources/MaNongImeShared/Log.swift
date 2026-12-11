import Foundation
import os

/// Unified logging for the input method. View with:
///   log stream --predicate 'subsystem == "com.manongime.inputmethod"' --level debug
///
/// Never log what the user types: no keys, pinyin, candidates, committed text or clipboard
/// contents — only timings, states, counts and app bundle identifiers. An input method's log
/// that held text would be a keylogger.
public enum Log {
    public static let subsystem = "com.manongime.inputmethod"

    /// Engine startup, dictionaries and models.
    public static let engine = Logger(subsystem: subsystem, category: "engine")
    /// Key handling latency and input-state transitions.
    public static let input = Logger(subsystem: subsystem, category: "input")
    /// Candidate window and status bar placement.
    public static let ui = Logger(subsystem: subsystem, category: "ui")
    /// Phone clipboard sync state (never the contents).
    public static let clipboard = Logger(subsystem: subsystem, category: "clipboard")

    /// Milliseconds since `start` (from `DispatchTime.now().uptimeNanoseconds`).
    public static func elapsedMs(since start: UInt64) -> Double {
        Double(DispatchTime.now().uptimeNanoseconds &- start) / 1_000_000
    }
}
