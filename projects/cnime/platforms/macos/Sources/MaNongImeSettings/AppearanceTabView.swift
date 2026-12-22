import AppKit
import CnimeMacosFfi
import MaNongImeShared
import MaNongImeUI
import SwiftUI

public struct AppearanceTabView: View {
    @ObservedObject public var store: SettingsStore
    @State private var showFontPicker = false
    /// Stage-only light/dark preview override (`nil` follows current config + system theme).
    @State private var stageDarkOverride: Bool? = nil
    @Environment(\.colorScheme) private var colorScheme
    @AppStorage(GlassChrome.defaultsKey, store: GlassChrome.defaults) private var glassEffect = true
    @AppStorage(GlassChrome.speedUnitKey, store: GlassChrome.defaults) private var speedUnit = true

    public init(store: SettingsStore) {
        self.store = store
    }

    private var effectiveStageDark: Bool {
        if let override = stageDarkOverride {
            return override
        }
        switch store.config.preferences.appearance.theme {
        case 1: return false
        case 2: return true
        default: return colorScheme == .dark
        }
    }

    private static let speedStyleNames: [(UInt8, String)] = [
        (0, "色调底板"),
        (1, "灰色面板"),
        (2, "细框"),
        (3, "黑底霓虹"),
        (4, "自定义"),
        (5, "跟随皮肤"),
        (6, "点阵"),
    ]

    private static let speedColorSlotLabels: [String] = [
        "慢速", "常规", "较快", "极速", "狂飙", "底板", "边框",
    ]

    private static let preeditSizeOptions: [UInt8] = [12, 13, 14, 15, 16, 18, 20, 22, 24]
    private static let candidateSizeOptions: [UInt8] = [12, 14, 15, 16, 18, 20, 22, 24, 28]
    private static let headerHeightOptions: [UInt8] = [28, 30, 34, 38, 42, 48, 56]
    private static let rowHeightOptions: [UInt8] = [26, 30, 34, 38, 42, 48, 56]

    public var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            HStack(alignment: .firstTextBaseline) {
                VStack(alignment: .leading, spacing: 2) {
                    Text("外观与皮肤")
                        .font(.title2.bold())
                        .foregroundColor(SettingsPalette.textPrimary(for: colorScheme))
                    Text("实时预览候选框与 7 段数码管测速托盘，切换即刻生效")
                        .font(.caption)
                        .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
                }
                Spacer()
                Button("恢复本页默认") {
                    store.resetAppearanceToDefaults()
                }
                .controlSize(.small)
            }

            // 1. Dual-component Desktop Live Stage (Candidate + 7-Segment Speed Status Bar)
            SettingsCard {
                VStack(alignment: .leading, spacing: 12) {
                    HStack(spacing: 8) {
                        Text("桌面联动预览舞台")
                            .font(.system(size: 12.5, weight: .semibold))
                            .foregroundColor(SettingsPalette.textPrimary(for: colorScheme))
                        Spacer()
                        HStack(spacing: 4) {
                            stagePillButton("浅色预览", active: !effectiveStageDark) {
                                stageDarkOverride = false
                            }
                            stagePillButton("深色预览", active: effectiveStageDark) {
                                stageDarkOverride = true
                            }
                            if stageDarkOverride != nil {
                                stagePillButton("跟随", active: false) {
                                    stageDarkOverride = nil
                                }
                            }
                        }
                        Divider().frame(height: 14)
                        HStack(spacing: 4) {
                            stagePillButton("竖排", active: store.config.preferences.appearance.orientation == 0) {
                                store.config.preferences.appearance.orientation = 0
                                store.saveConfig()
                            }
                            stagePillButton("横排", active: store.config.preferences.appearance.orientation == 1 && !store.config.preferences.appearance.diagnostics) {
                                store.config.preferences.appearance.orientation = 1
                                store.config.preferences.appearance.diagnostics = false
                                store.saveConfig()
                            }
                        }
                    }

                    let isHorizontal = store.config.preferences.appearance.orientation == 1
                        && !store.config.preferences.appearance.diagnostics
                    let baseCandH: CGFloat = isHorizontal ? 86 : 196
                    let previewScale = max(1.0, Double(store.config.preferences.appearance.ui_scale) / 100.0)

                    VStack(alignment: .leading, spacing: 14) {
                        CandidatePreviewRepresentable(
                            store: store,
                            effectiveDark: effectiveStageDark,
                            glass: GlassChrome.isSupported && glassEffect
                        )
                        .frame(height: ceil(baseCandH * previewScale))

                        HStack {
                            Spacer()
                            StageStatusBarPreviewRepresentable(
                                store: store,
                                effectiveDark: effectiveStageDark,
                                glass: GlassChrome.isSupported && glassEffect,
                                showsSpeedUnit: speedUnit
                            )
                            .frame(width: 260, height: 40)
                        }
                    }
                    .padding(14)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(
                        RoundedRectangle(cornerRadius: 8)
                            .fill(
                                effectiveStageDark
                                    ? Color(red: 0x0C / 255.0, green: 0x10 / 255.0, blue: 0x18 / 255.0)
                                    : Color(red: 0xEC / 255.0, green: 0xEA / 255.0, blue: 0xE2 / 255.0)
                            )
                    )
                }
            }

            // 2. Four Visual Skin Swatch Cards
            SettingsCard("主题皮肤", subtitle: "四款双模皮肤同时作用于候选框与浮动托盘") {
                VStack(alignment: .leading, spacing: 12) {
                    LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible())], spacing: 10) {
                        ForEach(SkinMetadata.all) { skin in
                            let selected = store.config.preferences.appearance.skin == skin.id
                            Button {
                                store.config.preferences.appearance.setSkin(skin.id)
                                store.saveConfig()
                            } label: {
                                HStack(spacing: 10) {
                                    // Mini dual-tone skin card preview
                                    ZStack(alignment: .leading) {
                                        RoundedRectangle(cornerRadius: skin.id == 3 ? 3 : 6)
                                            .fill(skin.surfaceColor(dark: effectiveStageDark))
                                            .frame(width: 38, height: 28)
                                            .overlay(
                                                RoundedRectangle(cornerRadius: skin.id == 3 ? 3 : 6)
                                                    .stroke(SettingsPalette.border(for: colorScheme), lineWidth: 1)
                                            )
                                        RoundedRectangle(cornerRadius: 1.5)
                                            .fill(skin.accentColor(dark: effectiveStageDark))
                                            .frame(width: 3, height: 14)
                                            .padding(.leading, 6)
                                    }

                                    VStack(alignment: .leading, spacing: 2) {
                                        Text(skin.name)
                                            .font(.subheadline.weight(.semibold))
                                            .foregroundColor(SettingsPalette.textPrimary(for: colorScheme))
                                        Text(skin.subtitle)
                                            .font(.caption)
                                            .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
                                            .lineLimit(1)
                                    }
                                    Spacer()
                                    if selected {
                                        Image(systemName: "checkmark.circle.fill")
                                            .foregroundColor(SettingsPalette.accent(for: colorScheme))
                                    }
                                }
                                .padding(10)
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

                    Divider()

                    HStack {
                        Text("颜色模式")
                        Spacer()
                        Picker("", selection: $store.config.preferences.appearance.theme) {
                            Text("跟随系统").tag(UInt8(0))
                            Text("浅色").tag(UInt8(1))
                            Text("深色").tag(UInt8(2))
                        }
                        .pickerStyle(.segmented)
                        .frame(width: 240)
                        .onChange(of: store.config.preferences.appearance.theme) {
                            stageDarkOverride = nil
                            store.saveConfig()
                        }
                    }

                    if GlassChrome.isSupported {
                        Toggle("玻璃效果（macOS 26 系统毛玻璃）", isOn: $glassEffect)
                            .onChange(of: glassEffect) {
                                GlassChrome.defaults.synchronize()
                                GlassChrome.postDidChangeNotification()
                                ControlClient().notifyConfigChanged()
                            }
                    }

                    HStack {
                        Text("候选方向")
                        Spacer()
                        Picker("", selection: $store.config.preferences.appearance.orientation) {
                            Text("竖排列表").tag(UInt8(0))
                            Text("横排单行").tag(UInt8(1))
                        }
                        .pickerStyle(.segmented)
                        .frame(width: 240)
                        .onChange(of: store.config.preferences.appearance.orientation) {
                            if store.config.preferences.appearance.orientation == 1 && store.config.preferences.appearance.diagnostics {
                                store.config.preferences.appearance.diagnostics = false
                            }
                            store.saveConfig()
                        }
                    }
                }
            }

            // 3. Typography, Scale & Layout Metrics
            SettingsCard("候选框字体、缩放与排版度量") {
                VStack(alignment: .leading, spacing: 12) {
                    HStack {
                        Text("候选框字体")
                        Spacer()
                        Text(store.config.preferences.appearance.font)
                            .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
                        Button("选择字体...") {
                            showFontPicker = true
                        }
                        .popover(isPresented: $showFontPicker, arrowEdge: .trailing) {
                            FontPickerPopover(selectedFamily: $store.config.preferences.appearance.font) {
                                store.saveConfig()
                                showFontPicker = false
                            }
                        }
                    }

                    HStack(spacing: 12) {
                        Text("整体缩放 (\(store.config.preferences.appearance.ui_scale)%)")
                            .frame(width: 118, alignment: .leading)
                        Slider(
                            value: Binding(
                                get: { Double(store.config.preferences.appearance.ui_scale) },
                                set: { store.config.preferences.appearance.ui_scale = UInt8($0.rounded()) }
                            ),
                            in: 75...200,
                            step: 5,
                            label: { EmptyView() },
                            onEditingChanged: { editing in
                                if !editing {
                                    store.config.preferences.appearance.high_dpi_ui_scale = 0
                                    store.saveConfig()
                                }
                            }
                        )
                        HStack(spacing: 4) {
                            ForEach([UInt8(100), UInt8(125), UInt8(150)], id: \.self) { pct in
                                stagePillButton("\(pct)%", active: store.config.preferences.appearance.ui_scale == pct) {
                                    store.config.preferences.appearance.ui_scale = pct
                                    store.config.preferences.appearance.high_dpi_ui_scale = 0
                                    store.saveConfig()
                                }
                            }
                        }
                    }

                    LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible())], spacing: 10) {
                        metricPicker(
                            label: "拼音字号",
                            selection: $store.config.preferences.appearance.preedit_size,
                            options: Self.preeditSizeOptions,
                            defaultVal: 15,
                            defaultTag: "默认"
                        )
                        metricPicker(
                            label: "候选字号",
                            selection: $store.config.preferences.appearance.candidate_size,
                            options: Self.candidateSizeOptions,
                            defaultVal: 16,
                            defaultTag: "默认"
                        )
                        metricPicker(
                            label: "顶栏高度",
                            selection: $store.config.preferences.appearance.header_height,
                            options: Self.headerHeightOptions,
                            defaultVal: 34,
                            defaultTag: "标准"
                        )
                        metricPicker(
                            label: "候选行高",
                            selection: $store.config.preferences.appearance.row_height,
                            options: Self.rowHeightOptions,
                            defaultVal: 34,
                            defaultTag: "标准"
                        )
                    }

                    HStack {
                        Text("每页候选数 (\(store.config.preferences.appearance.page_size))")
                        Spacer()
                        Stepper("", value: $store.config.preferences.appearance.page_size, in: 3...9)
                            .labelsHidden()
                            .onChange(of: store.config.preferences.appearance.page_size) { store.saveConfig() }
                    }

                    Divider()

                    Toggle("显示古典诗词与名著出处标注", isOn: $store.config.preferences.appearance.classics_subtitle)
                        .onChange(of: store.config.preferences.appearance.classics_subtitle) { store.saveConfig() }
                    Toggle("显示候选调试信息（强制竖排）", isOn: $store.config.preferences.appearance.diagnostics)
                        .onChange(of: store.config.preferences.appearance.diagnostics) {
                            if store.config.preferences.appearance.diagnostics {
                                store.config.preferences.appearance.orientation = 0
                            }
                            store.saveConfig()
                        }
                    Toggle("候选注解", isOn: $store.config.preferences.appearance.annotations)
                        .disabled(!store.config.preferences.appearance.diagnostics)
                        .onChange(of: store.config.preferences.appearance.annotations) { store.saveConfig() }
                }
            }

            // 4. 7-Segment LED Speedometer Readout Styles & 7-Slot Custom Colors (§7.3)
            SettingsCard("测速读数板风格（7 段数码管 / 点阵）", subtitle: "支持浅色与深色托盘独立配置全部 7 种风格及 7 槽自定义色板") {
                VStack(alignment: .leading, spacing: 12) {
                    speedPanelRow(
                        title: "浅色托盘读数板",
                        dark: false,
                        panel: $store.config.preferences.appearance.speed_light
                    )

                    Divider()

                    speedPanelRow(
                        title: "深色托盘读数板",
                        dark: true,
                        panel: $store.config.preferences.appearance.speed_dark
                    )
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

    private func stagePillButton(_ title: String, active: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .font(.system(size: 11, weight: active ? .semibold : .regular))
                .padding(.horizontal, 8)
                .padding(.vertical, 3)
                .background(
                    RoundedRectangle(cornerRadius: 5)
                        .fill(
                            active
                                ? SettingsPalette.accent(for: colorScheme).opacity(colorScheme == .dark ? 0.22 : 0.14)
                                : SettingsPalette.surfaceBg(for: colorScheme)
                        )
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 5)
                        .stroke(
                            active ? SettingsPalette.accent(for: colorScheme) : SettingsPalette.border(for: colorScheme),
                            lineWidth: 0.75
                        )
                )
                .foregroundColor(active ? SettingsPalette.accent(for: colorScheme) : SettingsPalette.textPrimary(for: colorScheme))
        }
        .buttonStyle(.plain)
    }

    private func metricPicker(
        label: String,
        selection: Binding<UInt8>,
        options: [UInt8],
        defaultVal: UInt8,
        defaultTag: String
    ) -> some View {
        let allValues = options.contains(selection.wrappedValue)
            ? options
            : (options + [selection.wrappedValue]).sorted()
        return HStack {
            Text(label)
                .font(.callout)
            Spacer()
            Picker("", selection: selection) {
                ForEach(allValues, id: \.self) { val in
                    if val == defaultVal {
                        Text("\(defaultTag) (\(val))").tag(val)
                    } else {
                        Text("\(val)").tag(val)
                    }
                }
            }
            .labelsHidden()
            .frame(width: 112)
            .onChange(of: selection.wrappedValue) { store.saveConfig() }
        }
    }

    private func speedPanelRow(title: String, dark: Bool, panel: Binding<SpeedPanelModel>) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text(title)
                    .font(.callout.weight(.medium))
                Spacer()
                Picker("", selection: Binding(
                    get: { panel.wrappedValue.style },
                    set: { next in
                        var copy = panel.wrappedValue
                        copy.selectStyle(next, dark: dark)
                        panel.wrappedValue = copy
                        store.saveConfig()
                    }
                )) {
                    ForEach(Self.speedStyleNames, id: \.0) { item in
                        Text(item.1).tag(item.0)
                    }
                }
                .labelsHidden()
                .frame(width: 160)
            }

            if panel.wrappedValue.style == 4 {
                VStack(alignment: .leading, spacing: 8) {
                    HStack(spacing: 10) {
                        ForEach(0..<7, id: \.self) { idx in
                            VStack(spacing: 4) {
                                ColorPicker(
                                    "",
                                    selection: Binding(
                                        get: {
                                            let hex = idx < panel.wrappedValue.colors.count
                                                ? panel.wrappedValue.colors[idx]
                                                : SpeedPanelModel.presetHexColors(base: panel.wrappedValue.base, dark: dark)[idx]
                                            return Self.colorFromHex(hex)
                                        },
                                        set: { newColor in
                                            var copy = panel.wrappedValue
                                            if copy.colors.count != 7 {
                                                copy.colors = SpeedPanelModel.presetHexColors(base: copy.base, dark: dark)
                                            }
                                            copy.colors[idx] = Self.hexFromColor(newColor)
                                            panel.wrappedValue = copy
                                            store.saveConfig()
                                        }
                                    ),
                                    supportsOpacity: false
                                )
                                .labelsHidden()
                                Text(Self.speedColorSlotLabels[idx])
                                    .font(.caption2)
                                    .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
                            }
                        }
                        Spacer()
                        Button("恢复预设") {
                            var copy = panel.wrappedValue
                            copy.resetCustomColors(dark: dark)
                            panel.wrappedValue = copy
                            store.saveConfig()
                        }
                        .controlSize(.small)
                    }
                }
                .padding(8)
                .background(
                    RoundedRectangle(cornerRadius: 7)
                        .fill(SettingsPalette.surfaceBg(for: colorScheme))
                )
            }
        }
    }

    private static func colorFromHex(_ hex: String) -> Color {
        let clean = hex.hasPrefix("#") ? String(hex.dropFirst()) : hex
        guard clean.count == 6, let value = UInt32(clean, radix: 16) else {
            return .blue
        }
        return Color(
            .sRGB,
            red: Double((value >> 16) & 0xFF) / 255.0,
            green: Double((value >> 8) & 0xFF) / 255.0,
            blue: Double(value & 0xFF) / 255.0,
            opacity: 1.0
        )
    }

    private static func hexFromColor(_ color: Color) -> String {
        let ns = NSColor(color).usingColorSpace(.sRGB) ?? NSColor.systemBlue.usingColorSpace(.sRGB)!
        let r = Int(round(min(max(ns.redComponent, 0), 1) * 255.0))
        let g = Int(round(min(max(ns.greenComponent, 0), 1) * 255.0))
        let b = Int(round(min(max(ns.blueComponent, 0), 1) * 255.0))
        return String(format: "#%02X%02X%02X", r, g, b)
    }
}

private struct CandidatePreviewRepresentable: NSViewRepresentable {
    @ObservedObject var store: SettingsStore
    let effectiveDark: Bool
    let glass: Bool

    final class Coordinator {
        var lastConfig: ConfigurationModel?
        var lastEffectiveDark: Bool?
    }

    func makeCoordinator() -> Coordinator {
        Coordinator()
    }

    func makeNSView(context: Context) -> GlassPreviewHost {
        GlassPreviewHost(content: CandidateCanvasView(frame: .zero))
    }

    func updateNSView(_ host: GlassPreviewHost, context: Context) {
        guard let nsView = host.content as? CandidateCanvasView else { return }
        guard let eng = store.previewEngine else { return }
        if context.coordinator.lastConfig != store.config || context.coordinator.lastEffectiveDark != effectiveDark {
            context.coordinator.lastConfig = store.config
            context.coordinator.lastEffectiveDark = effectiveDark
            var previewCfg = store.config
            previewCfg.preferences.appearance.theme = effectiveDark ? 2 : 1
            previewCfg.preferences.toolbar.speedometer = true
            previewCfg.preferences.toolbar.collapsed = false
            previewCfg.preferences.privacy.observations = true
            if let jsonData = try? JSONEncoder().encode(previewCfg),
               let json = String(data: jsonData, encoding: .utf8) {
                try? eng.updateConfigJson(json: json)
            }
        }
        let app = store.config.preferences.appearance
        let tok = eng.skinTokensFor(
            skinId: app.skin,
            themeMode: effectiveDark ? 2 : 1,
            orientation: app.orientation,
            uiScale: app.ui_scale,
            showHeaderDiagnostics: app.diagnostics,
            systemDark: effectiveDark
        )
        let vm = MacCandidateViewModel(
            visible: true,
            nextWordActive: false,
            preeditDisplay: "manong",
            rawPinyin: "manong",
            pageIndex: 0,
            totalPages: 2,
            selectedInPage: 0,
            hasPrevPage: false,
            hasNextPage: true,
            rows: [
                MacCandidateRow(
                    stableId: 1,
                    displayText: "码农",
                    rawText: "码农",
                    annotation: (app.diagnostics && app.annotations) ? "组合 #1 w9.20" : nil,
                    subtitle: app.classics_subtitle ? "暖纸与墨" : nil,
                    indexInPage: 0
                ),
                MacCandidateRow(stableId: 2, displayText: "马龙", rawText: "马龙", annotation: nil, subtitle: nil, indexInPage: 1),
                MacCandidateRow(stableId: 3, displayText: "玛瑙", rawText: "玛瑙", annotation: nil, subtitle: nil, indexInPage: 2),
                MacCandidateRow(stableId: 4, displayText: "麻绳", rawText: "麻绳", annotation: nil, subtitle: nil, indexInPage: 3),
                MacCandidateRow(stableId: 5, displayText: "码", rawText: "码", annotation: nil, subtitle: nil, indexInPage: 4),
            ]
        )
        nsView.glassMode = glass
        nsView.tokens = tok
        host.appearance = NSAppearance(named: tok.dark ? .darkAqua : .aqua)
        nsView.viewModel = vm
        let size = nsView.preferredPanelSize()
        host.update(glass: glass, contentSize: size, cornerRadius: nsView.glassCornerRadius(for: size))
    }
}

private struct StageStatusBarPreviewRepresentable: NSViewRepresentable {
    static let previewCpm: UInt32 = 86

    @ObservedObject var store: SettingsStore
    let effectiveDark: Bool
    let glass: Bool
    let showsSpeedUnit: Bool

    final class Coordinator {
        var lastConfig: ConfigurationModel?
        var lastEffectiveDark: Bool?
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
        if context.coordinator.lastConfig != store.config || context.coordinator.lastEffectiveDark != effectiveDark {
            context.coordinator.lastConfig = store.config
            context.coordinator.lastEffectiveDark = effectiveDark
            var previewCfg = store.config
            previewCfg.preferences.appearance.theme = effectiveDark ? 2 : 1
            previewCfg.preferences.toolbar.speedometer = true
            previewCfg.preferences.toolbar.collapsed = false
            previewCfg.preferences.privacy.observations = true
            if let data = try? JSONEncoder().encode(previewCfg),
               let json = String(data: data, encoding: .utf8) {
                try? eng.updateConfigJson(json: json)
            }
        }
        var snap = eng.statusBarSnapshot(systemDark: effectiveDark)
        // Always preview the expanded speedometer capsule on the Appearance stage so users
        // immediately see skin + 7-segment speed readout style changes.
        snap.collapsed = false
        snap.speedometer = true
        snap.showModeIcon = true
        snap.showPunctuation = true
        let app = store.config.preferences.appearance
        let tok = eng.skinTokensFor(
            skinId: app.skin,
            themeMode: effectiveDark ? 2 : 1,
            orientation: app.orientation,
            uiScale: 100,
            showHeaderDiagnostics: false,
            systemDark: effectiveDark
        )
        let compact = snap.collapsed
        let frame = eng.renderSpeedPanelRgba(
            systemDark: effectiveDark,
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
            : eng.speedPanelLabel(systemDark: effectiveDark, glass: glass, previewCpm: Self.previewCpm, shownCpm: nil)
                .map { ($0.text, $0.color.nsColor.withAlphaComponent(CGFloat($0.alpha))) }
        let size = nsView.preferredSize()
        host.update(glass: glass, contentSize: size, cornerRadius: size.height / 2)
    }
}
