import AppKit
import CnimeMacosFfi
import MaNongImeShared
import MaNongImeUI
import SwiftUI

public struct ToolbarTabView: View {
    @ObservedObject public var store: SettingsStore
    @Environment(\.colorScheme) private var colorScheme
    @AppStorage(GlassChrome.defaultsKey, store: GlassChrome.defaults) private var glassEffect = true

    public init(store: SettingsStore) {
        self.store = store
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("工具条")
                .font(.title2.bold())

            GroupBox("悬浮状态栏预览") {
                StatusBarPreviewRepresentable(
                    store: store,
                    systemDark: colorScheme == .dark,
                    glass: GlassChrome.isSupported && glassEffect
                )
                    .frame(height: 44)
                    .padding(8)
            }

            GroupBox("显示与停靠") {
                VStack(alignment: .leading, spacing: 12) {
                    Toggle("显示悬浮状态栏", isOn: $store.config.preferences.toolbar.visible)
                        .onChange(of: store.config.preferences.toolbar.visible) { store.saveConfig() }
                    Toggle("折叠为徽章", isOn: $store.config.preferences.toolbar.collapsed)
                        .onChange(of: store.config.preferences.toolbar.collapsed) { store.saveConfig() }
                    Toggle("记住拖拽位置", isOn: $store.config.preferences.toolbar.remember_position)
                        .onChange(of: store.config.preferences.toolbar.remember_position) { store.saveConfig() }
                }
                .padding(8)
            }

            GroupBox("显示内容") {
                VStack(alignment: .leading, spacing: 12) {
                    Toggle("中/英图标", isOn: $store.config.preferences.toolbar.mode_icon)
                        .onChange(of: store.config.preferences.toolbar.mode_icon) { store.saveConfig() }
                    Toggle("中/英文字", isOn: $store.config.preferences.toolbar.mode_text)
                        .onChange(of: store.config.preferences.toolbar.mode_text) { store.saveConfig() }
                    Toggle("标点切换", isOn: $store.config.preferences.toolbar.punctuation)
                        .onChange(of: store.config.preferences.toolbar.punctuation) { store.saveConfig() }
                    Toggle("打字速度", isOn: $store.config.preferences.toolbar.speedometer)
                        .onChange(of: store.config.preferences.toolbar.speedometer) { store.saveConfig() }
                    Toggle("设置按钮", isOn: $store.config.preferences.toolbar.settings_button)
                        .onChange(of: store.config.preferences.toolbar.settings_button) { store.saveConfig() }
                }
                .padding(8)
            }
        }
    }
}

private struct StatusBarPreviewRepresentable: NSViewRepresentable {
    /// A sample speed for the preview, as in the Windows settings window.
    static let previewCpm: UInt32 = 86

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
        let frame = eng.renderSpeedPanelRgba(
            systemDark: dark,
            compact: false,
            scaleFactor: 2.0,
            glass: glass,
            previewCpm: Self.previewCpm
        )
        nsView.glassMode = glass
        nsView.snapshot = snap
        nsView.tokens = tok
        nsView.speedPanelImage = RgbaImageHelper.cgImage(width: frame.width, height: frame.height, rgba: frame.rgba)
        nsView.speedLabel = eng.speedPanelLabel(systemDark: dark, glass: glass, previewCpm: Self.previewCpm)
            .map { ($0.text, $0.color.nsColor.withAlphaComponent(CGFloat($0.alpha))) }
        let size = nsView.preferredSize()
        host.update(glass: glass, contentSize: size, cornerRadius: size.height / 2)
    }
}
