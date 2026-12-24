import AppKit
import CnimeMacosFfi
import CoreGraphics
import Foundation
import SwiftUI

public enum SettingsPalette {
    // Light Paper & Ink tokens (§2.3) matching Windows settings_window.rs
    public static let lightSidebarBg = Color(red: 0xF3 / 255.0, green: 0xF2 / 255.0, blue: 0xED / 255.0)
    public static let lightSurfaceBg = Color(red: 0xFF / 255.0, green: 0xFF / 255.0, blue: 0xFF / 255.0)
    public static let lightWindowBg = lightSurfaceBg
    public static let lightCardBg = Color(red: 0xF9 / 255.0, green: 0xF8 / 255.0, blue: 0xF6 / 255.0)
    public static let lightBorder = Color(red: 0xE2 / 255.0, green: 0xDF / 255.0, blue: 0xD8 / 255.0)
    public static let lightTextPrimary = Color(red: 0x18 / 255.0, green: 0x18 / 255.0, blue: 0x1B / 255.0)
    public static let lightTextMuted = Color(red: 0x57 / 255.0, green: 0x53 / 255.0, blue: 0x4E / 255.0)
    public static let lightAccent = Color(red: 0xB9 / 255.0, green: 0x44 / 255.0, blue: 0x20 / 255.0)
    public static let lightAccentFill = lightAccent
    public static let lightSuccessBg = Color(red: 0xEB / 255.0, green: 0xF7 / 255.0, blue: 0xEE / 255.0)
    public static let lightSuccessText = Color(red: 0x15 / 255.0, green: 0x80 / 255.0, blue: 0x3D / 255.0)

    // Dark Linear Graphite tokens (§2.3) matching Windows settings_window.rs
    public static let darkSidebarBg = Color(red: 0x0F / 255.0, green: 0x12 / 255.0, blue: 0x18 / 255.0)
    public static let darkSurfaceBg = Color(red: 0x15 / 255.0, green: 0x18 / 255.0, blue: 0x20 / 255.0)
    public static let darkWindowBg = darkSurfaceBg
    public static let darkCardBg = Color(red: 0x1B / 255.0, green: 0x1F / 255.0, blue: 0x2A / 255.0)
    public static let darkBorder = Color(red: 0x2A / 255.0, green: 0x30 / 255.0, blue: 0x3E / 255.0)
    public static let darkTextPrimary = Color(red: 0xF1 / 255.0, green: 0xF4 / 255.0, blue: 0xF9 / 255.0)
    public static let darkTextMuted = Color(red: 0x98 / 255.0, green: 0xA2 / 255.0, blue: 0xB6 / 255.0)
    public static let darkAccent = Color(red: 0xE0 / 255.0, green: 0x6C / 255.0, blue: 0x4A / 255.0)
    public static let darkAccentFill = Color(red: 0xC4 / 255.0, green: 0x4B / 255.0, blue: 0x26 / 255.0)
    public static let darkSuccessBg = Color(red: 0x13 / 255.0, green: 0x2B / 255.0, blue: 0x1E / 255.0)
    public static let darkSuccessText = Color(red: 0x4A / 255.0, green: 0xDE / 255.0, blue: 0x80 / 255.0)

    public static func sidebarBg(for scheme: ColorScheme) -> Color {
        scheme == .dark ? darkSidebarBg : lightSidebarBg
    }

    public static func surfaceBg(for scheme: ColorScheme) -> Color {
        scheme == .dark ? darkSurfaceBg : lightSurfaceBg
    }

    public static func windowBg(for scheme: ColorScheme) -> Color {
        surfaceBg(for: scheme)
    }

    public static func cardBg(for scheme: ColorScheme) -> Color {
        scheme == .dark ? darkCardBg : lightCardBg
    }

    public static func border(for scheme: ColorScheme) -> Color {
        scheme == .dark ? darkBorder : lightBorder
    }

    public static func textPrimary(for scheme: ColorScheme) -> Color {
        scheme == .dark ? darkTextPrimary : lightTextPrimary
    }

    public static func textMuted(for scheme: ColorScheme) -> Color {
        scheme == .dark ? darkTextMuted : lightTextMuted
    }

    public static func accent(for scheme: ColorScheme) -> Color {
        scheme == .dark ? darkAccent : lightAccent
    }

    public static func accentFill(for scheme: ColorScheme) -> Color {
        scheme == .dark ? darkAccentFill : lightAccentFill
    }

    /// Desktop-like backdrop behind the candidate and toolbar previews.
    public static func previewStage(dark: Bool) -> Color {
        dark
            ? Color(red: 0x0C / 255.0, green: 0x10 / 255.0, blue: 0x18 / 255.0)
            : Color(red: 0xEC / 255.0, green: 0xEA / 255.0, blue: 0xE2 / 255.0)
    }

    public static func successBg(for scheme: ColorScheme) -> Color {
        scheme == .dark ? darkSuccessBg : lightSuccessBg
    }

    public static func successText(for scheme: ColorScheme) -> Color {
        scheme == .dark ? darkSuccessText : lightSuccessText
    }
}

public extension MacRgb {
    var nsColor: NSColor {
        NSColor(
            srgbRed: CGFloat(r) / 255.0,
            green: CGFloat(g) / 255.0,
            blue: CGFloat(b) / 255.0,
            alpha: 1.0
        )
    }

    var swiftUIColor: Color {
        Color(.sRGB, red: Double(r) / 255.0, green: Double(g) / 255.0, blue: Double(b) / 255.0, opacity: 1.0)
    }
}

public enum RgbaImageHelper {
    public static func cgImage(width: UInt32, height: UInt32, rgba: Data) -> CGImage? {
        let w = Int(width)
        let h = Int(height)
        guard w > 0, h > 0, rgba.count >= w * h * 4 else {
            return nil
        }
        guard let provider = CGDataProvider(data: rgba as CFData) else {
            return nil
        }
        let colorSpace = CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB()
        return CGImage(
            width: w,
            height: h,
            bitsPerComponent: 8,
            bitsPerPixel: 32,
            bytesPerRow: w * 4,
            space: colorSpace,
            bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedLast.rawValue),
            provider: provider,
            decode: nil,
            shouldInterpolate: false,
            intent: .defaultIntent
        )
    }
}

public enum SkinMetadata {
    public struct Entry: Identifiable, Sendable {
        public let id: UInt8
        public let name: String
        public let shortName: String
        public let subtitle: String
        public let lightSurfaceHex: UInt32
        public let lightAccentHex: UInt32
        public let darkSurfaceHex: UInt32
        public let darkAccentHex: UInt32

        public func surfaceColor(dark: Bool) -> Color {
            Self.color(from: dark ? darkSurfaceHex : lightSurfaceHex)
        }

        public func accentColor(dark: Bool) -> Color {
            Self.color(from: dark ? darkAccentHex : lightAccentHex)
        }

        private static func color(from hex: UInt32) -> Color {
            Color(
                .sRGB,
                red: Double((hex >> 16) & 0xFF) / 255.0,
                green: Double((hex >> 8) & 0xFF) / 255.0,
                blue: Double(hex & 0xFF) / 255.0,
                opacity: 1.0
            )
        }
    }

    public static let all: [Entry] = [
        Entry(
            id: 0,
            name: "奶油宇宙",
            shortName: "奶油",
            subtitle: "奶油宇宙 2.0 · 暖纸夜空星环（默认）",
            lightSurfaceHex: 0xFDFAF2,
            lightAccentHex: 0x2B5B9E,
            darkSurfaceHex: 0x181D2B,
            darkAccentHex: 0xF2CE86
        ),
        Entry(
            id: 1,
            name: "素色",
            shortName: "素色",
            subtitle: "素色原生 · 极简中性浅白 / 暗石墨",
            lightSurfaceHex: 0xFFFFFF,
            lightAccentHex: 0x71717A,
            darkSurfaceHex: 0x1A1C21,
            darkAccentHex: 0x9CA3AF
        ),
        Entry(
            id: 2,
            name: "霜蓝",
            shortName: "霜蓝",
            subtitle: "霜蓝清透 · 冷白湛蓝与行间发丝线",
            lightSurfaceHex: 0xF5F9FF,
            lightAccentHex: 0x1D5FD6,
            darkSurfaceHex: 0x111827,
            darkAccentHex: 0x60A5FA
        ),
        Entry(
            id: 3,
            name: "墨白",
            shortName: "墨白",
            subtitle: "墨白方角 · 宣白玄墨朱砂指示条",
            lightSurfaceHex: 0xFAF8F4,
            lightAccentHex: 0xD4552B,
            darkSurfaceHex: 0x151514,
            darkAccentHex: 0xD4552B
        ),
    ]

    public static func name(for id: UInt8) -> String {
        all.first(where: { $0.id == id })?.name ?? "奶油宇宙"
    }
}

/// Cross-process navigation helper so the floating status bar quick menu can open
/// `MaNongImeSettings.app` directly onto a specific tab (cold start or already running).
public enum SettingsNavigation {
    public static let openTabNotification = Notification.Name("com.manongime.inputmethod.MaNongIme.OpenSettingsTab")
    public static let tabUserInfoKey = "tab"
    public static let pendingTabDefaultsKey = "MaNongImePendingSettingsTab"
    public static let sharedSuiteName = "com.manongime.inputmethod.shared"

    public static func requestOpenTab(_ tabId: String) {
        let shared = UserDefaults(suiteName: sharedSuiteName) ?? .standard
        shared.set(tabId, forKey: pendingTabDefaultsKey)
        shared.synchronize()
        DistributedNotificationCenter.default().postNotificationName(
            openTabNotification,
            object: tabId,
            userInfo: [tabUserInfoKey: tabId],
            deliverImmediately: true
        )
    }

    public static func consumePendingTab() -> String? {
        let shared = UserDefaults(suiteName: sharedSuiteName) ?? .standard
        shared.synchronize()
        guard let tabId = shared.string(forKey: pendingTabDefaultsKey), !tabId.isEmpty else {
            return nil
        }
        shared.removeObject(forKey: pendingTabDefaultsKey)
        shared.synchronize()
        return tabId
    }
}

public func isSystemDarkAppearance() -> Bool {
    let best = NSApp?.effectiveAppearance.bestMatch(from: [.darkAqua, .aqua])
    return best == .darkAqua
}
