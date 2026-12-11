import AppKit
import CnimeMacosFfi
import CoreGraphics
import Foundation
import SwiftUI

public enum SettingsPalette {
    // Light neutral Fluent/Aqua tokens matching Windows settings_window.rs
    public static let lightWindowBg = Color(red: 0xF4 / 255.0, green: 0xF5 / 255.0, blue: 0xF7 / 255.0)
    public static let lightCardBg = Color.white
    public static let lightAccent = Color(red: 0x24 / 255.0, green: 0x63 / 255.0, blue: 0xD6 / 255.0)
    public static let lightBorder = Color(red: 0xDC / 255.0, green: 0xE1 / 255.0, blue: 0xEA / 255.0)

    // Dark neutral tokens matching Windows settings_window.rs
    public static let darkWindowBg = Color(red: 0x1A / 255.0, green: 0x1D / 255.0, blue: 0x23 / 255.0)
    public static let darkCardBg = Color(red: 0x23 / 255.0, green: 0x27 / 255.0, blue: 0x2F / 255.0)
    public static let darkAccent = Color(red: 0x63 / 255.0, green: 0x9B / 255.0, blue: 0xFF / 255.0)
    public static let darkBorder = Color(red: 0x35 / 255.0, green: 0x3B / 255.0, blue: 0x47 / 255.0)

    public static func windowBg(for scheme: ColorScheme) -> Color {
        scheme == .dark ? darkWindowBg : lightWindowBg
    }

    public static func cardBg(for scheme: ColorScheme) -> Color {
        scheme == .dark ? darkCardBg : lightCardBg
    }

    public static func accent(for scheme: ColorScheme) -> Color {
        scheme == .dark ? darkAccent : lightAccent
    }

    public static func border(for scheme: ColorScheme) -> Color {
        scheme == .dark ? darkBorder : lightBorder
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
    public struct Entry: Identifiable {
        public let id: UInt8
        public let name: String
        public let subtitle: String
    }

    public static let all: [Entry] = [
        Entry(id: 0, name: "奶油宇宙", subtitle: "暖纸与夜空星环质感（默认）"),
        Entry(id: 1, name: "素色", subtitle: "极简纯粹浅白 / 深灰外观"),
        Entry(id: 2, name: "霜蓝", subtitle: "冷白霜蓝与细微行间分割线"),
        Entry(id: 3, name: "墨白", subtitle: "纸白玄墨方角高对比徽章"),
    ]

    public static func name(for id: UInt8) -> String {
        all.first(where: { $0.id == id })?.name ?? "奶油宇宙"
    }
}

public func isSystemDarkAppearance() -> Bool {
    let best = NSApp?.effectiveAppearance.bestMatch(from: [.darkAqua, .aqua])
    return best == .darkAqua
}
