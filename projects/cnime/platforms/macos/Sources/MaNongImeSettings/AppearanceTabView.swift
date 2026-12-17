import AppKit
import CnimeMacosFfi
import MaNongImeShared
import MaNongImeUI
import SwiftUI

public struct AppearanceTabView: View {
    @ObservedObject public var store: SettingsStore
    @State private var showFontPicker = false
    @Environment(\.colorScheme) private var colorScheme
    @AppStorage(GlassChrome.defaultsKey, store: GlassChrome.defaults) private var glassEffect = true

    public init(store: SettingsStore) {
        self.store = store
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("外观与候选")
                .font(.title2.bold())

            // Live CandidateCanvasView preview backed by real Rust skin tokens
            GroupBox("实时候选效果预览") {
                let isHorizontal = store.config.preferences.appearance.orientation == 1
                    && !store.config.preferences.appearance.diagnostics
                let baseH: CGFloat = isHorizontal ? 96 : 210
                let previewScale = max(1.0, Double(store.config.preferences.appearance.ui_scale) / 100.0)
                CandidatePreviewRepresentable(
                    store: store,
                    systemDark: colorScheme == .dark,
                    glass: GlassChrome.isSupported && glassEffect
                )
                    .frame(height: ceil(baseH * previewScale))
                    .padding(6)
            }

            GroupBox("主题与皮肤") {
                VStack(alignment: .leading, spacing: 12) {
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
                        .onChange(of: store.config.preferences.appearance.theme) { store.saveConfig() }
                    }

                    if GlassChrome.isSupported {
                        Toggle("玻璃效果", isOn: $glassEffect)
                            .onChange(of: glassEffect) { ControlClient().notifyConfigChanged() }
                    }

                    HStack {
                        Text("候选布局")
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

                    LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible())], spacing: 10) {
                        ForEach(SkinMetadata.all) { skin in
                            let selected = store.config.preferences.appearance.skin == skin.id
                            Button {
                                store.config.preferences.appearance.setSkin(skin.id)
                                store.saveConfig()
                            } label: {
                                VStack(alignment: .leading, spacing: 3) {
                                    Text(skin.name)
                                        .font(.subheadline.weight(.semibold))
                                    Text(skin.subtitle)
                                        .font(.caption)
                                        .foregroundColor(.secondary)
                                }
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .padding(10)
                                .background(
                                    RoundedRectangle(cornerRadius: 8)
                                        .fill(selected ? SettingsPalette.accent(for: colorScheme).opacity(0.12) : SettingsPalette.cardBg(for: colorScheme))
                                )
                                .overlay(
                                    RoundedRectangle(cornerRadius: 8)
                                        .stroke(selected ? SettingsPalette.accent(for: colorScheme) : SettingsPalette.border(for: colorScheme), lineWidth: selected ? 1.5 : 1)
                                )
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }
                .padding(8)
            }

            GroupBox("字体与尺寸") {
                VStack(alignment: .leading, spacing: 12) {
                    HStack {
                        Text("候选字体")
                        Spacer()
                        Text(store.config.preferences.appearance.font)
                            .foregroundColor(.secondary)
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

                    HStack {
                        Text("每页候选数 (\(store.config.preferences.appearance.page_size))")
                        Spacer()
                        Stepper("", value: $store.config.preferences.appearance.page_size, in: 3...9)
                            .labelsHidden()
                            .onChange(of: store.config.preferences.appearance.page_size) { store.saveConfig() }
                    }

                    HStack {
                        Text("整体缩放 (\(store.config.preferences.appearance.ui_scale)%)")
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
                    }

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
                .padding(8)
            }
        }
        .onReceive(DistributedNotificationCenter.default().publisher(for: GlassChrome.didChangeNotification)) { _ in
            GlassChrome.defaults.synchronize()
            let updated = GlassChrome.defaults.object(forKey: GlassChrome.defaultsKey) as? Bool ?? true
            if glassEffect != updated {
                glassEffect = updated
            }
        }
    }
}

private struct CandidatePreviewRepresentable: NSViewRepresentable {
    @ObservedObject var store: SettingsStore
    let systemDark: Bool
    let glass: Bool

    final class Coordinator {
        var lastConfig: ConfigurationModel?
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
        if context.coordinator.lastConfig != store.config {
            context.coordinator.lastConfig = store.config
            if let jsonData = try? JSONEncoder().encode(store.config),
               let json = String(data: jsonData, encoding: .utf8) {
                try? eng.updateConfigJson(json: json)
            }
        }
        let app = store.config.preferences.appearance
        let tok = eng.skinTokensFor(
            skinId: app.skin,
            themeMode: app.theme,
            orientation: app.orientation,
            uiScale: app.ui_scale,
            showHeaderDiagnostics: app.diagnostics,
            systemDark: systemDark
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
                MacCandidateRow(stableId: 1, displayText: "码农", rawText: "码农", annotation: (app.diagnostics && app.annotations) ? "组合 #1 w9.20" : nil, subtitle: nil, indexInPage: 0),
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
