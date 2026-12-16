import AppKit
import CoreText
import Foundation

public struct FontCandidateItem: Identifiable, Hashable {
    public let id: String
    public let family: String
    public let displayName: String
    public let isRecommended: Bool

    public init(family: String, displayName: String, isRecommended: Bool) {
        self.id = family
        self.family = family
        self.displayName = displayName
        self.isRecommended = isRecommended
    }
}

public enum FontCatalog {
    public static let defaultFamily = "PingFang SC"

    public static let recommendedFamilies: [(family: String, displayName: String)] = [
        ("PingFang SC", "苹方-简 (PingFang SC)"),
        ("Hiragino Sans GB", "冬青黑体简体中文 (Hiragino Sans GB)"),
        ("Heiti SC", "黑体-简 (Heiti SC)"),
        ("Songti SC", "宋体-简 (Songti SC)"),
        ("Kaiti SC", "楷体-简 (Kaiti SC)"),
        ("Yuanti SC", "圆体-简 (Yuanti SC)"),
        ("LXGW WenKai", "霞鹜文楷 (LXGW WenKai)"),
        ("Noto Sans CJK SC", "思源黑体 (Noto Sans CJK SC)"),
        ("Noto Serif CJK SC", "思源宋体 (Noto Serif CJK SC)"),
    ]

    private static let cacheLock = NSLock()
    private static var cachedAvailableFonts: [FontCandidateItem]?
    private static var observerInstalled = false

    /// Enumerates installed font families on macOS via CoreText (cached until fonts change).
    public static func availableFonts() -> [FontCandidateItem] {
        cacheLock.lock()
        if !observerInstalled {
            observerInstalled = true
            NotificationCenter.default.addObserver(
                forName: kCTFontManagerRegisteredFontsChangedNotification as Notification.Name,
                object: nil,
                queue: nil
            ) { _ in
                cacheLock.lock()
                cachedAvailableFonts = nil
                cacheLock.unlock()
            }
        }
        if let cached = cachedAvailableFonts {
            cacheLock.unlock()
            return cached
        }
        cacheLock.unlock()

        let cfArray = CTFontManagerCopyAvailableFontFamilyNames() as NSArray
        let rawNames = (cfArray as? [String]) ?? []
        let installedSet = Set(rawNames)

        var items: [FontCandidateItem] = []
        var seen = Set<String>()

        for (family, label) in recommendedFamilies where installedSet.contains(family) {
            if seen.insert(family).inserted {
                items.append(FontCandidateItem(family: family, displayName: label, isRecommended: true))
            }
        }

        // Include installed localized/system fonts that support Simplified Chinese glyphs.
        let sampleStr = "码农输入法中文测试"
        let sorted = rawNames.sorted { $0.localizedCaseInsensitiveCompare($1) == .orderedAscending }
        for family in sorted where !seen.contains(family) && !family.hasPrefix(".") {
            let font = NSFont(name: family, size: 14) ?? NSFontManager.shared.font(
                withFamily: family,
                traits: [],
                weight: 5,
                size: 14
            )
            if let font = font, supportsChineseSample(font: font, sample: sampleStr) {
                let localized = (font.displayName ?? family)
                seen.insert(family)
                items.append(FontCandidateItem(family: family, displayName: localized, isRecommended: false))
            }
        }

        if items.isEmpty {
            items.append(FontCandidateItem(family: defaultFamily, displayName: "苹方-简 (PingFang SC)", isRecommended: true))
        }
        cacheLock.lock()
        cachedAvailableFonts = items
        cacheLock.unlock()
        return items
    }

    public static func resolveFont(family: String, size: CGFloat, weight: NSFont.Weight = .regular) -> NSFont {
        let trimmed = family.trimmingCharacters(in: .whitespacesAndNewlines)
        let candidate = (trimmed.isEmpty || trimmed == "Microsoft YaHei UI") ? defaultFamily : trimmed
        let w = (weight == .semibold) ? 7 : ((weight == .medium) ? 6 : 5)
        if let f = NSFontManager.shared.font(withFamily: candidate, traits: [], weight: w, size: size) {
            return f
        }
        if let f = NSFont(name: candidate, size: size) {
            return f
        }
        if let f = NSFont(name: defaultFamily, size: size) {
            return f
        }
        return NSFont.systemFont(ofSize: size, weight: weight)
    }

    private static func supportsChineseSample(font: NSFont, sample: String) -> Bool {
        let ctFont = font as CTFont
        for scalar in sample.unicodeScalars {
            var chars = [UniChar(scalar.value & 0xFFFF)]
            var glyphs: [CGGlyph] = [0]
            if !CTFontGetGlyphsForCharacters(ctFont, &chars, &glyphs, 1) || glyphs[0] == 0 {
                return false
            }
        }
        return true
    }
}
