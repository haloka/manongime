import AppKit
import CnimeMacosFfi
import MaNongImeShared
import SwiftUI

/// Non-activating SwiftUI quick menu hosted inside a borderless `.nonactivatingPanel` NSPanel.
/// Matches Windows `status_bar_menu.rs` 1:1: top 3 status capsules, 4-skin quick switcher,
/// and 4 direct high-frequency actions with zero submenus.
public struct StatusBarQuickMenuView: View {
    public let snapshot: MacStatusBarSnapshot
    public let tokens: MacSkinTokens
    public let glassSupported: Bool
    public let glassEnabled: Bool

    public let onToggleChinese: () -> Void
    public let onToggleTraditional: () -> Void
    public let onTogglePunctuation: () -> Void
    public let onToggleFullWidth: () -> Void
    public let onToggleGlass: () -> Void
    public let onSelectSkin: (UInt8) -> Void
    public let onToggleOrientation: (Bool) -> Void
    public let onToggleCollapse: () -> Void
    public let onHideToolbar: () -> Void
    public let onOpenPhrases: () -> Void
    public let onOpenSettings: () -> Void

    @State private var hoveredRow: String?

    public init(
        snapshot: MacStatusBarSnapshot,
        tokens: MacSkinTokens,
        glassSupported: Bool,
        glassEnabled: Bool,
        onToggleChinese: @escaping () -> Void,
        onToggleTraditional: @escaping () -> Void,
        onTogglePunctuation: @escaping () -> Void,
        onToggleFullWidth: @escaping () -> Void,
        onToggleGlass: @escaping () -> Void,
        onSelectSkin: @escaping (UInt8) -> Void,
        onToggleOrientation: @escaping (Bool) -> Void,
        onToggleCollapse: @escaping () -> Void,
        onHideToolbar: @escaping () -> Void,
        onOpenPhrases: @escaping () -> Void,
        onOpenSettings: @escaping () -> Void
    ) {
        self.snapshot = snapshot
        self.tokens = tokens
        self.glassSupported = glassSupported
        self.glassEnabled = glassEnabled
        self.onToggleChinese = onToggleChinese
        self.onToggleTraditional = onToggleTraditional
        self.onTogglePunctuation = onTogglePunctuation
        self.onToggleFullWidth = onToggleFullWidth
        self.onToggleGlass = onToggleGlass
        self.onSelectSkin = onSelectSkin
        self.onToggleOrientation = onToggleOrientation
        self.onToggleCollapse = onToggleCollapse
        self.onHideToolbar = onHideToolbar
        self.onOpenPhrases = onOpenPhrases
        self.onOpenSettings = onOpenSettings
    }

    private var outerCornerRadius: CGFloat {
        tokens.windowCorner == 2 ? 4 : 12
    }

    private var itemCornerRadius: CGFloat {
        tokens.windowCorner == 2 ? 3 : 8
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            // 1. Top 3 status capsules (1 row x 3 columns)
            HStack(spacing: 6) {
                statusCapsule(
                    title: snapshot.chineseMode ? "中文" : "EN",
                    subtitle: "Shift",
                    active: snapshot.chineseMode,
                    fill: snapshot.chineseMode ? tokens.toolbarBadgeFill.swiftUIColor : tokens.toolbarBadgeEnFill.swiftUIColor,
                    foreground: snapshot.chineseMode ? tokens.toolbarBadgeText.swiftUIColor : tokens.toolbarBadgeEnText.swiftUIColor,
                    action: onToggleChinese
                )
                statusCapsule(
                    title: snapshot.traditional ? "繁體" : "简体",
                    subtitle: "字形",
                    active: snapshot.traditional,
                    fill: snapshot.traditional ? tokens.selectedStart.swiftUIColor : tokens.text.swiftUIColor.opacity(0.06),
                    foreground: snapshot.traditional ? tokens.selectedText.swiftUIColor : tokens.text.swiftUIColor,
                    action: onToggleTraditional
                )
                statusCapsule(
                    title: snapshot.chinesePunctuation ? "中文标点" : "英文标点",
                    subtitle: snapshot.chinesePunctuation ? "，。" : ",.",
                    active: snapshot.chinesePunctuation,
                    fill: snapshot.chinesePunctuation ? tokens.selectedStart.swiftUIColor : tokens.text.swiftUIColor.opacity(0.06),
                    foreground: snapshot.chinesePunctuation ? tokens.selectedText.swiftUIColor : tokens.text.swiftUIColor,
                    action: onTogglePunctuation
                )
            }

            // Secondary macOS session chips (full-width characters + optional macOS 26 glass)
            HStack(spacing: 6) {
                secondaryChip(
                    title: snapshot.fullWidth ? "全角字符 · 开" : "全角字符 · 关",
                    active: snapshot.fullWidth,
                    action: onToggleFullWidth
                )
                if glassSupported {
                    secondaryChip(
                        title: glassEnabled ? "玻璃效果 · 开" : "玻璃效果 · 关",
                        active: glassEnabled,
                        action: onToggleGlass
                    )
                }
            }

            hairlineDivider

            // 2. Middle 4-skin quick switcher bar
            VStack(alignment: .leading, spacing: 6) {
                Text("外观皮肤")
                    .font(.system(size: 10.5, weight: .medium))
                    .foregroundColor(tokens.mutedText.swiftUIColor)

                HStack(spacing: 6) {
                    ForEach(SkinMetadata.all) { skin in
                        let selected = snapshot.skinId == skin.id
                        Button {
                            onSelectSkin(skin.id)
                        } label: {
                            VStack(spacing: 4) {
                                ZStack {
                                    Circle()
                                        .fill(skin.surfaceColor(dark: tokens.dark))
                                        .frame(width: 24, height: 24)
                                        .overlay(
                                            Circle()
                                                .stroke(
                                                    selected ? tokens.selectionIndicator.swiftUIColor : tokens.border.swiftUIColor,
                                                    lineWidth: selected ? 2 : 1
                                                )
                                        )
                                    Circle()
                                        .fill(skin.accentColor(dark: tokens.dark))
                                        .frame(width: 9, height: 9)
                                }
                                Text(skin.shortName)
                                    .font(.system(size: 10.5, weight: selected ? .semibold : .regular))
                                    .foregroundColor(selected ? tokens.text.swiftUIColor : tokens.mutedText.swiftUIColor)
                            }
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 5)
                            .background(
                                RoundedRectangle(cornerRadius: itemCornerRadius)
                                    .fill(selected ? tokens.selectedStart.swiftUIColor.opacity(0.65) : Color.clear)
                            )
                            .contentShape(RoundedRectangle(cornerRadius: itemCornerRadius))
                        }
                        .buttonStyle(.plain)
                    }
                }
            }

            hairlineDivider

            // 3. Bottom 4 high-frequency direct commands (zero submenus)
            VStack(spacing: 2) {
                commandRow(
                    id: "orientation",
                    icon: snapshot.horizontalCandidates ? "list.bullet" : "rectangle.split.3x1",
                    title: snapshot.horizontalCandidates ? "切换为竖排候选" : "切换为横排候选",
                    trailing: snapshot.horizontalCandidates ? "横排" : "竖排",
                    action: { onToggleOrientation(!snapshot.horizontalCandidates) }
                )
                commandRow(
                    id: "collapse",
                    icon: snapshot.collapsed ? "arrow.up.left.and.arrow.down.right" : "arrow.down.right.and.arrow.up.left",
                    title: snapshot.collapsed ? "展开浮动托盘" : "收起为极简微豆",
                    trailing: nil,
                    action: onToggleCollapse
                )
                commandRow(
                    id: "phrases",
                    icon: "text.book.closed",
                    title: "自定义短语库",
                    trailing: nil,
                    action: onOpenPhrases
                )
                commandRow(
                    id: "settings",
                    icon: "slider.horizontal.3",
                    title: "打开设置中心…",
                    trailing: "⌘,",
                    action: onOpenSettings
                )
            }

            hairlineDivider

            commandRow(
                id: "hide",
                icon: "eye.slash",
                title: "隐藏悬浮状态栏",
                trailing: nil,
                muted: true,
                action: onHideToolbar
            )
        }
        .padding(12)
        .frame(width: 268)
        .background(
            RoundedRectangle(cornerRadius: outerCornerRadius)
                .fill(tokens.surface.swiftUIColor)
        )
        .overlay(
            RoundedRectangle(cornerRadius: outerCornerRadius)
                .stroke(tokens.border.swiftUIColor, lineWidth: 1)
        )
        .clipShape(RoundedRectangle(cornerRadius: outerCornerRadius))
    }

    private var hairlineDivider: some View {
        Rectangle()
            .fill(tokens.separator.swiftUIColor)
            .frame(height: 1)
    }

    private func statusCapsule(
        title: String,
        subtitle: String,
        active: Bool,
        fill: Color,
        foreground: Color,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            VStack(spacing: 2) {
                Text(title)
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundColor(foreground)
                    .lineLimit(1)
                    .minimumScaleFactor(0.85)
                Text(subtitle)
                    .font(.system(size: 9.5, weight: .medium))
                    .foregroundColor(foreground.opacity(0.78))
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 7)
            .padding(.horizontal, 4)
            .background(
                RoundedRectangle(cornerRadius: itemCornerRadius)
                    .fill(fill)
            )
            .overlay(
                RoundedRectangle(cornerRadius: itemCornerRadius)
                    .stroke(
                        active ? tokens.selectionIndicator.swiftUIColor.opacity(0.45) : tokens.border.swiftUIColor.opacity(0.65),
                        lineWidth: 0.75
                    )
            )
            .contentShape(RoundedRectangle(cornerRadius: itemCornerRadius))
        }
        .buttonStyle(.plain)
    }

    private func secondaryChip(title: String, active: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .font(.system(size: 10.5, weight: active ? .semibold : .regular))
                .foregroundColor(active ? tokens.selectedText.swiftUIColor : tokens.mutedText.swiftUIColor)
                .frame(maxWidth: .infinity)
                .padding(.vertical, 4)
                .background(
                    RoundedRectangle(cornerRadius: itemCornerRadius)
                        .fill(active ? tokens.selectedStart.swiftUIColor : tokens.text.swiftUIColor.opacity(0.05))
                )
                .contentShape(RoundedRectangle(cornerRadius: itemCornerRadius))
        }
        .buttonStyle(.plain)
    }

    private func commandRow(
        id: String,
        icon: String,
        title: String,
        trailing: String?,
        muted: Bool = false,
        action: @escaping () -> Void
    ) -> some View {
        let hovered = hoveredRow == id
        return Button(action: action) {
            HStack(spacing: 8) {
                Image(systemName: icon)
                    .font(.system(size: 12, weight: .medium))
                    .frame(width: 16)
                    .foregroundColor(muted ? tokens.mutedText.swiftUIColor : tokens.selectionIndicator.swiftUIColor)
                Text(title)
                    .font(.system(size: 12.5, weight: .regular))
                    .foregroundColor(muted ? tokens.mutedText.swiftUIColor : tokens.text.swiftUIColor)
                Spacer()
                if let trailing {
                    Text(trailing)
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundColor(tokens.mutedText.swiftUIColor)
                }
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 6)
            .background(
                RoundedRectangle(cornerRadius: itemCornerRadius)
                    .fill(hovered ? tokens.text.swiftUIColor.opacity(0.08) : Color.clear)
            )
            .contentShape(RoundedRectangle(cornerRadius: itemCornerRadius))
        }
        .buttonStyle(.plain)
        .onHover { inside in
            if inside {
                hoveredRow = id
            } else if hoveredRow == id {
                hoveredRow = nil
            }
        }
    }
}

/// Non-activating hover micro-card displaying local typing speed statistics and 1-minute sparkline.
/// Strictly obeys SAFE-001: shows only aggregate numeric metrics, never any typed text, and is
/// suppressed while macOS SecureEventInput is enabled.
public struct SpeedHoverCardView: View {
    public let snapshot: MacStatusBarSnapshot
    public let tokens: MacSkinTokens

    public init(snapshot: MacStatusBarSnapshot, tokens: MacSkinTokens) {
        self.snapshot = snapshot
        self.tokens = tokens
    }

    private var outerCornerRadius: CGFloat {
        tokens.windowCorner == 2 ? 4 : 12
    }

    private var formattedActiveDuration: String {
        let totalSecs = snapshot.todayActiveMs / 1000
        let minutes = totalSecs / 60
        if minutes == 0 {
            return totalSecs > 0 ? "< 1 分钟" : "0 分钟"
        }
        if minutes < 60 {
            return "\(minutes) 分钟"
        }
        let hours = minutes / 60
        let rem = minutes % 60
        return rem == 0 ? "\(hours) 小时" : "\(hours)h \(rem)m"
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .firstTextBaseline) {
                Text("打字测速统计")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundColor(tokens.text.swiftUIColor)
                Spacer()
                Text("\(snapshot.cpm) 字/分")
                    .font(.system(size: 12, weight: .bold, design: .monospaced))
                    .foregroundColor(tokens.selectionIndicator.swiftUIColor)
            }

            HStack(spacing: 8) {
                metricCell(label: "今日字数", value: "\(snapshot.todayUnits)")
                metricCell(label: "有效时长", value: formattedActiveDuration)
            }

            HStack(spacing: 8) {
                metricCell(label: "今日峰值", value: "\(snapshot.todayBestCpm) 字/分")
                metricCell(label: "历史峰值", value: "\(snapshot.allTimeBestCpm) 字/分")
            }

            VStack(alignment: .leading, spacing: 4) {
                Text("近 1 分钟速率曲线")
                    .font(.system(size: 10, weight: .medium))
                    .foregroundColor(tokens.mutedText.swiftUIColor)

                SparklineChart(
                    samples: snapshot.recentCpmSamples,
                    strokeColor: tokens.selectionIndicator.swiftUIColor,
                    gridColor: tokens.separator.swiftUIColor
                )
                .frame(height: 36)
            }
        }
        .padding(12)
        .frame(width: 248)
        .background(
            RoundedRectangle(cornerRadius: outerCornerRadius)
                .fill(tokens.surface.swiftUIColor)
        )
        .overlay(
            RoundedRectangle(cornerRadius: outerCornerRadius)
                .stroke(tokens.border.swiftUIColor, lineWidth: 1)
        )
        .clipShape(RoundedRectangle(cornerRadius: outerCornerRadius))
    }

    private func metricCell(label: String, value: String) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(label)
                .font(.system(size: 10))
                .foregroundColor(tokens.mutedText.swiftUIColor)
            Text(value)
                .font(.system(size: 12.5, weight: .semibold, design: .monospaced))
                .foregroundColor(tokens.text.swiftUIColor)
                .lineLimit(1)
                .minimumScaleFactor(0.85)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 8)
        .padding(.vertical, 6)
        .background(
            RoundedRectangle(cornerRadius: tokens.windowCorner == 2 ? 2 : 7)
                .fill(tokens.text.swiftUIColor.opacity(0.04))
        )
    }
}

private struct SparklineChart: View {
    let samples: [UInt32]
    let strokeColor: Color
    let gridColor: Color

    var body: some View {
        Canvas { ctx, size in
            guard size.width > 4, size.height > 4 else { return }
            let pts = samples.isEmpty ? [UInt32](repeating: 0, count: 15) : samples
            let maxVal = max(Double(pts.max() ?? 0), 60.0)

            // Subtle baseline & midpoint gridlines
            var baseline = Path()
            baseline.move(to: CGPoint(x: 0, y: size.height - 1))
            baseline.addLine(to: CGPoint(x: size.width, y: size.height - 1))
            ctx.stroke(baseline, with: .color(gridColor.opacity(0.8)), lineWidth: 0.75)

            guard pts.count >= 2 else { return }
            let stepX = size.width / CGFloat(pts.count - 1)
            let padTop: CGFloat = 3
            let usableH = max(4, size.height - padTop - 2)

            var line = Path()
            var area = Path()
            for (i, sample) in pts.enumerated() {
                let x = CGFloat(i) * stepX
                let norm = CGFloat(Double(sample) / maxVal)
                let y = padTop + usableH * (1.0 - norm)
                if i == 0 {
                    line.move(to: CGPoint(x: x, y: y))
                    area.move(to: CGPoint(x: x, y: size.height - 1))
                    area.addLine(to: CGPoint(x: x, y: y))
                } else {
                    line.addLine(to: CGPoint(x: x, y: y))
                    area.addLine(to: CGPoint(x: x, y: y))
                }
            }
            area.addLine(to: CGPoint(x: size.width, y: size.height - 1))
            area.closeSubpath()

            ctx.fill(
                area,
                with: .linearGradient(
                    Gradient(colors: [strokeColor.opacity(0.26), strokeColor.opacity(0.02)]),
                    startPoint: CGPoint(x: 0, y: 0),
                    endPoint: CGPoint(x: 0, y: size.height)
                )
            )
            ctx.stroke(
                line,
                with: .color(strokeColor),
                style: StrokeStyle(lineWidth: 1.75, lineCap: .round, lineJoin: .round)
            )
        }
    }
}
