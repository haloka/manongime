import AppKit
import CnimeMacosFfi
import MaNongImeShared
import MaNongImeUI
import SwiftUI

public struct ToolbarTabView: View {
    @ObservedObject public var store: SettingsStore
    @Environment(\.colorScheme) private var colorScheme
    @AppStorage(GlassChrome.defaultsKey, store: GlassChrome.defaults) private var glassEffect = true
    @AppStorage(GlassChrome.speedUnitKey, store: GlassChrome.defaults) private var speedUnit = true

    public init(store: SettingsStore) {
        self.store = store
    }

    private enum MorphPreset: Int, CaseIterable, Identifiable {
        case microBean = 0
        case streamlined = 1
        case speedometer = 2

        var id: Int { rawValue }

        var title: String {
            switch self {
            case .microBean: return "极简微豆"
            case .streamlined: return "日常精简胶囊"
            case .speedometer: return "特色测速胶囊"
            }
        }

        var badge: String {
            switch self {
            case .microBean: return "迷你测速"
            case .streamlined: return "轻量"
            case .speedometer: return "推荐默认"
            }
        }

        var summary: String {
            switch self {
            case .microBean: return "保留熊猫、中/EN 与迷你测速；关闭测速可缩为纯微豆"
            case .streamlined: return "中/EN 徽章、标点与 ⋯ 快捷菜单，简洁无干扰"
            case .speedometer: return "完整保留招牌 7 段数码管测速读数板与悬停曲线"
            }
        }

        var symbol: String {
            switch self {
            case .microBean: return "capsule.portrait"
            case .streamlined: return "capsule"
            case .speedometer: return "speedometer"
            }
        }
    }

    /// The preview resolves 浅色/深色 from the config, so its backdrop has to as well.
    private var stageDark: Bool {
        switch store.config.preferences.appearance.theme {
        case 1: return false
        case 2: return true
        default: return colorScheme == .dark
        }
    }

    private var activePreset: MorphPreset? {
        let tb = store.config.preferences.toolbar
        guard tb.visible else { return nil }
        if tb.collapsed {
            return .microBean
        }
        return tb.speedometer ? .speedometer : .streamlined
    }

    private func applyPreset(_ preset: MorphPreset) {
        switch preset {
        case .microBean:
            store.config.preferences.toolbar.visible = true
            store.config.preferences.toolbar.collapsed = true
            store.config.preferences.toolbar.mode_icon = true
        case .streamlined:
            store.config.preferences.toolbar.visible = true
            store.config.preferences.toolbar.collapsed = false
            store.config.preferences.toolbar.speedometer = false
            store.config.preferences.toolbar.mode_icon = true
            store.config.preferences.toolbar.punctuation = true
            store.config.preferences.toolbar.settings_button = true
        case .speedometer:
            store.config.preferences.toolbar.visible = true
            store.config.preferences.toolbar.collapsed = false
            store.config.preferences.toolbar.speedometer = true
            store.config.preferences.toolbar.mode_icon = true
            store.config.preferences.toolbar.punctuation = true
            store.config.preferences.toolbar.settings_button = true
        }
        store.saveConfig()
    }

    private var formattedActiveDuration: String {
        let secs = store.speedTodayActiveMs / 1000
        let mins = secs / 60
        if mins == 0 {
            return secs > 0 ? "< 1 分钟" : "0 分钟"
        }
        if mins < 60 {
            return "\(mins) 分钟"
        }
        let h = mins / 60
        let m = mins % 60
        return m == 0 ? "\(h) 小时" : "\(h)h \(m)m"
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            VStack(alignment: .leading, spacing: 2) {
                Text("浮动托盘与测速")
                    .font(.title2.bold())
                    .foregroundColor(SettingsPalette.textPrimary(for: colorScheme))
                Text("三档渐进胶囊形态、招牌 7 段数码管测速与今日统计")
                    .font(.caption)
                    .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
            }

            // 1. Live Status Bar Preview
            SettingsCard("悬浮托盘实时预览") {
                HStack {
                    Spacer()
                    StatusBarPreviewRepresentable(
                        store: store,
                        systemDark: colorScheme == .dark,
                        glass: GlassChrome.isSupported && glassEffect,
                        showsSpeedUnit: speedUnit
                    )
                    .frame(width: 280, height: 42)
                    Spacer()
                }
                .padding(.vertical, 8)
                .background(
                    RoundedRectangle(cornerRadius: 8)
                        .fill(SettingsPalette.previewStage(dark: stageDark))
                )
            }

            // 2. Three-Tier Morph Preset Cards (§2.4 & §7.3)
            SettingsCard("三档胶囊形态快选", subtitle: "一键切换常用布局，下方所有子开关仍可独立微调") {
                HStack(spacing: 10) {
                    ForEach(MorphPreset.allCases) { preset in
                        let selected = activePreset == preset
                        Button {
                            applyPreset(preset)
                        } label: {
                            VStack(alignment: .leading, spacing: 6) {
                                HStack {
                                    Image(systemName: preset.symbol)
                                        .font(.system(size: 14, weight: .semibold))
                                        .foregroundColor(
                                            selected
                                                ? SettingsPalette.accent(for: colorScheme)
                                                : SettingsPalette.textMuted(for: colorScheme)
                                        )
                                    Spacer()
                                    Text(preset.badge)
                                        .font(.system(size: 10, weight: .medium))
                                        .padding(.horizontal, 6)
                                        .padding(.vertical, 2)
                                        .background(
                                            Capsule()
                                                .fill(
                                                    selected
                                                        ? SettingsPalette.accent(for: colorScheme).opacity(0.16)
                                                        : SettingsPalette.border(for: colorScheme).opacity(0.6)
                                                )
                                        )
                                        .foregroundColor(
                                            selected
                                                ? SettingsPalette.accent(for: colorScheme)
                                                : SettingsPalette.textMuted(for: colorScheme)
                                        )
                                }
                                Text(preset.title)
                                    .font(.subheadline.weight(.semibold))
                                    .foregroundColor(SettingsPalette.textPrimary(for: colorScheme))
                                Text(preset.summary)
                                    .font(.caption)
                                    .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
                                    .fixedSize(horizontal: false, vertical: true)
                                Spacer(minLength: 0)
                            }
                            .padding(10)
                            .frame(maxWidth: .infinity, minHeight: 96, alignment: .topLeading)
                            .background(
                                RoundedRectangle(cornerRadius: 8)
                                    .fill(
                                        selected
                                            ? SettingsPalette.accent(for: colorScheme).opacity(colorScheme == .dark ? 0.14 : 0.08)
                                            : SettingsPalette.surfaceBg(for: colorScheme)
                                    )
                            )
                            .overlay(
                                RoundedRectangle(cornerRadius: 8)
                                    .stroke(
                                        selected ? SettingsPalette.accent(for: colorScheme) : SettingsPalette.border(for: colorScheme),
                                        lineWidth: selected ? 1.5 : 1
                                    )
                            )
                            .contentShape(RoundedRectangle(cornerRadius: 8))
                        }
                        .buttonStyle(.plain)
                    }
                }
            }

            // 3. Display, Docking & Slot Switches
            SettingsCard("显示、停靠与子项开关") {
                VStack(alignment: .leading, spacing: 11) {
                    Toggle("显示悬浮状态栏", isOn: $store.config.preferences.toolbar.visible)
                        .onChange(of: store.config.preferences.toolbar.visible) { store.saveConfig() }
                    Toggle("无焦点或全屏时自动隐藏", isOn: $store.config.preferences.toolbar.auto_hide)
                        .onChange(of: store.config.preferences.toolbar.auto_hide) { store.saveConfig() }
                    Toggle("记住拖拽位置", isOn: $store.config.preferences.toolbar.remember_position)
                        .onChange(of: store.config.preferences.toolbar.remember_position) { store.saveConfig() }
                    Toggle("收起为极简微豆（单击切中英，双击展开）", isOn: $store.config.preferences.toolbar.collapsed)
                        .onChange(of: store.config.preferences.toolbar.collapsed) { store.saveConfig() }

                    Divider()

                    Toggle("中/EN 徽章", isOn: $store.config.preferences.toolbar.mode_icon)
                        .onChange(of: store.config.preferences.toolbar.mode_icon) { store.saveConfig() }
                    Toggle("展开态显示完整文字（拼音 / 英文）", isOn: $store.config.preferences.toolbar.mode_text)
                        .onChange(of: store.config.preferences.toolbar.mode_text) { store.saveConfig() }
                    Toggle("标点切换按钮", isOn: $store.config.preferences.toolbar.punctuation)
                        .onChange(of: store.config.preferences.toolbar.punctuation) { store.saveConfig() }
                    Toggle("7 段数码管打字测速", isOn: $store.config.preferences.toolbar.speedometer)
                        .onChange(of: store.config.preferences.toolbar.speedometer) { store.saveConfig() }
                    // Mac-only, like 玻璃效果: kept outside the config shared with Windows.
                    Toggle("测速框内显示“字/分”单位", isOn: $speedUnit)
                        .disabled(!store.config.preferences.toolbar.speedometer)
                        .padding(.leading, 20)
                        .onChange(of: speedUnit) {
                            GlassChrome.defaults.synchronize()
                            GlassChrome.postDidChangeNotification()
                            ControlClient().notifyConfigChanged()
                        }
                    Toggle("尾部 ⋯ 快捷菜单按钮", isOn: $store.config.preferences.toolbar.settings_button)
                        .onChange(of: store.config.preferences.toolbar.settings_button) { store.saveConfig() }
                }
            }

            // 4. Today's Typing Speed Stats & Reset Actions (§7.3)
            SettingsCard("今日打字测速统计", subtitle: "统计仅在本机计算与保存，密码框自动暂停计数") {
                VStack(alignment: .leading, spacing: 12) {
                    HStack(spacing: 10) {
                        statTile(label: "今日字数", value: "\(store.speedTodayUnits)")
                        statTile(label: "有效时长", value: formattedActiveDuration)
                        statTile(label: "今日峰值", value: "\(store.speedTodayBestCpm) 字/分")
                        statTile(label: "历史峰值", value: "\(store.speedAllTimeBestCpm) 字/分")
                    }

                    if !store.speedLine.isEmpty {
                        Text(store.speedLine)
                            .font(.caption)
                            .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
                    }

                    HStack(spacing: 10) {
                        Button("恢复默认位置") {
                            store.resetToolbarPosition()
                        }
                        Button("清空测速记录", role: .destructive) {
                            store.applyDataAction(["action": "clear_typing_speed"])
                        }
                        .disabled(!store.serverOnline)
                    }
                }
            }
        }
        .onReceive(DistributedNotificationCenter.default().publisher(for: GlassChrome.didChangeNotification)) { _ in
            GlassChrome.defaults.synchronize()
            let updatedGlass = GlassChrome.defaults.object(forKey: GlassChrome.defaultsKey) as? Bool ?? true
            if glassEffect != updatedGlass {
                glassEffect = updatedGlass
            }
            let updatedUnit = GlassChrome.defaults.object(forKey: GlassChrome.speedUnitKey) as? Bool ?? true
            if speedUnit != updatedUnit {
                speedUnit = updatedUnit
            }
        }
    }

    private func statTile(label: String, value: String) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(label)
                .font(.caption2)
                .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
            Text(value)
                .font(.system(size: 13.5, weight: .semibold, design: .monospaced))
                .foregroundColor(SettingsPalette.textPrimary(for: colorScheme))
                .lineLimit(1)
                .minimumScaleFactor(0.85)
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            RoundedRectangle(cornerRadius: 7)
                .fill(SettingsPalette.surfaceBg(for: colorScheme))
        )
        .overlay(
            RoundedRectangle(cornerRadius: 7)
                .stroke(SettingsPalette.border(for: colorScheme), lineWidth: 0.75)
        )
    }
}

private struct StatusBarPreviewRepresentable: NSViewRepresentable {
    /// A sample speed for the preview, as in the Windows settings window.
    static let previewCpm: UInt32 = 86

    @ObservedObject var store: SettingsStore
    let systemDark: Bool
    let glass: Bool
    let showsSpeedUnit: Bool

    final class Coordinator {
        var lastConfig: ConfigurationModel?
    }

    func makeCoordinator() -> Coordinator {
        Coordinator()
    }

    func makeNSView(context: Context) -> GlassPreviewHost {
        GlassPreviewHost(content: StatusBarView(frame: .zero))
    }

    func updateNSView(_ host: GlassPreviewHost, context: Context) {
        guard let nsView = host.content as? StatusBarView else { return }
        guard let eng = store.previewEngine else { return }
        if context.coordinator.lastConfig != store.config {
            context.coordinator.lastConfig = store.config
            if let data = try? JSONEncoder().encode(store.config),
               let json = String(data: data, encoding: .utf8) {
                try? eng.updateConfigJson(json: json)
            }
        }
        let dark = systemDark
        let snap = eng.statusBarSnapshot(systemDark: dark)
        let tok = eng.skinTokens(systemDark: dark)
        let compact = snap.collapsed
        let frame = eng.renderSpeedPanelRgba(
            systemDark: dark,
            compact: compact,
            scaleFactor: 2.0,
            glass: glass,
            narrow: !showsSpeedUnit,
            previewCpm: Self.previewCpm,
            shownCpm: nil
        )
        nsView.glassMode = glass
        host.appearance = NSAppearance(named: tok.dark ? .darkAqua : .aqua)
        nsView.showsSpeedUnit = showsSpeedUnit
        nsView.snapshot = snap
        nsView.tokens = tok
        nsView.speedPanelImage = RgbaImageHelper.cgImage(width: frame.width, height: frame.height, rgba: frame.rgba)
        nsView.speedLabel = compact
            ? nil
            : eng.speedPanelLabel(systemDark: dark, glass: glass, previewCpm: Self.previewCpm, shownCpm: nil)
                .map { ($0.text, $0.color.nsColor.withAlphaComponent(CGFloat($0.alpha))) }
        let size = nsView.preferredSize()
        host.update(glass: glass, contentSize: size, cornerRadius: size.height / 2)
    }
}
