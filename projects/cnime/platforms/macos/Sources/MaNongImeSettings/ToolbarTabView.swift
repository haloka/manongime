import AppKit
import CnimeMacosFfi
import MaNongImeShared
import MaNongImeUI
import SwiftUI

public struct ToolbarTabView: View {
    @ObservedObject public var store: SettingsStore
    @Environment(\.colorScheme) private var colorScheme

    public init(store: SettingsStore) {
        self.store = store
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("工具条")
                .font(.title2.bold())

            GroupBox("悬浮状态栏预览") {
                StatusBarPreviewRepresentable(store: store, systemDark: colorScheme == .dark)
                    .frame(height: 44)
                    .padding(8)
            }

            GroupBox("显示与停靠") {
                VStack(alignment: .leading, spacing: 12) {
                    Toggle("显示悬浮状态栏（隐藏后仍可在顶部菜单栏找回）", isOn: $store.config.preferences.toolbar.visible)
                        .onChange(of: store.config.preferences.toolbar.visible) { store.saveConfig() }
                    Toggle("折叠为紧凑徽章", isOn: $store.config.preferences.toolbar.collapsed)
                        .onChange(of: store.config.preferences.toolbar.collapsed) { store.saveConfig() }
                    Toggle("记住拖拽位置", isOn: $store.config.preferences.toolbar.remember_position)
                        .onChange(of: store.config.preferences.toolbar.remember_position) { store.saveConfig() }
                }
                .padding(8)
            }

            GroupBox("状态栏按钮与打字速度面板") {
                VStack(alignment: .leading, spacing: 12) {
                    Toggle("显示中/英模式图标", isOn: $store.config.preferences.toolbar.mode_icon)
                        .onChange(of: store.config.preferences.toolbar.mode_icon) { store.saveConfig() }
                    Toggle("显示中/英文字标签", isOn: $store.config.preferences.toolbar.mode_text)
                        .onChange(of: store.config.preferences.toolbar.mode_text) { store.saveConfig() }
                    Toggle("显示中文标点切换按钮", isOn: $store.config.preferences.toolbar.punctuation)
                        .onChange(of: store.config.preferences.toolbar.punctuation) { store.saveConfig() }
                    Toggle("显示实时打字测速面板 (字/分)", isOn: $store.config.preferences.toolbar.speedometer)
                        .onChange(of: store.config.preferences.toolbar.speedometer) { store.saveConfig() }
                    Toggle("显示设置齿轮按钮", isOn: $store.config.preferences.toolbar.settings_button)
                        .onChange(of: store.config.preferences.toolbar.settings_button) { store.saveConfig() }
                }
                .padding(8)
            }
        }
    }
}

private struct StatusBarPreviewRepresentable: NSViewRepresentable {
    @ObservedObject var store: SettingsStore
    let systemDark: Bool

    final class Coordinator {
        var lastConfig: ConfigurationModel?
    }

    func makeCoordinator() -> Coordinator {
        Coordinator()
    }

    func makeNSView(context: Context) -> StatusBarView {
        StatusBarView(frame: .zero)
    }

    func updateNSView(_ nsView: StatusBarView, context: Context) {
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
        let frame = eng.renderSpeedPanelRgba(systemDark: dark, compact: false, scaleFactor: 2.0)
        nsView.snapshot = snap
        nsView.tokens = tok
        nsView.speedPanelImage = RgbaImageHelper.cgImage(width: frame.width, height: frame.height, rgba: frame.rgba)
    }
}
