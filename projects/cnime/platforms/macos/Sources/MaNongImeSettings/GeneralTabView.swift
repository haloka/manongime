import MaNongImeShared
import SwiftUI

public struct GeneralTabView: View {
    @ObservedObject public var store: SettingsStore

    public init(store: SettingsStore) {
        self.store = store
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("常规")
                .font(.title2.bold())

            GroupBox("输入模式与快捷键") {
                VStack(alignment: .leading, spacing: 12) {
                    Toggle("默认中文模式", isOn: $store.config.chinese_mode)
                        .onChange(of: store.config.chinese_mode) { store.saveConfig() }
                    Toggle("使用中文标点", isOn: $store.config.full_width_punctuation)
                        .onChange(of: store.config.full_width_punctuation) { store.saveConfig() }
                    Toggle("繁体中文", isOn: $store.config.traditional)
                        .onChange(of: store.config.traditional) { store.saveConfig() }
                    Toggle("按应用记住中英文", isOn: $store.config.preferences.general.remember_app_mode)
                        .onChange(of: store.config.preferences.general.remember_app_mode) { store.saveConfig() }

                    Divider()

                    Toggle("轻按 Shift 切换中英文", isOn: $store.config.shift_toggle)
                        .onChange(of: store.config.shift_toggle) { store.saveConfig() }
                    HStack {
                        Text("Shift 键位")
                        Spacer()
                        Picker("", selection: $store.config.preferences.general.shift_keys) {
                            Text("左右均可").tag(UInt8(0))
                            Text("仅左侧").tag(UInt8(1))
                            Text("仅右侧").tag(UInt8(2))
                        }
                        .pickerStyle(.segmented)
                        .frame(width: 240)
                        .onChange(of: store.config.preferences.general.shift_keys) { store.saveConfig() }
                    }
                    Toggle("输入中按 Shift 上屏拼音并切英文", isOn: $store.config.preferences.general.shift_raw)
                        .onChange(of: store.config.preferences.general.shift_raw) { store.saveConfig() }

                    HStack {
                        Text("翻页按键")
                        Spacer()
                        Picker("", selection: $store.config.preferences.general.page_keys) {
                            Text("- = 与 PageUp/Down").tag(UInt8(0))
                            Text("仅 PageUp/Down").tag(UInt8(1))
                            Text("仅 - =").tag(UInt8(2))
                        }
                        .frame(width: 260)
                        .onChange(of: store.config.preferences.general.page_keys) { store.saveConfig() }
                    }

                    Toggle("Ctrl+Shift+R 回退重选刚上屏词", isOn: $store.config.preferences.general.reconvert_shortcut)
                        .onChange(of: store.config.preferences.general.reconvert_shortcut) { store.saveConfig() }
                }
                .padding(8)
            }

            GroupBox("纠错与语言模型") {
                VStack(alignment: .leading, spacing: 12) {
                    Toggle("拼写纠错", isOn: $store.config.preferences.general.correction)
                        .onChange(of: store.config.preferences.general.correction) { store.saveConfig() }
                    Toggle("模糊声母 z/zh c/ch s/sh", isOn: $store.config.preferences.general.fuzzy_initials)
                        .onChange(of: store.config.preferences.general.fuzzy_initials) { store.saveConfig() }
                    Toggle("模糊韵母 an/ang en/eng in/ing", isOn: $store.config.preferences.general.fuzzy_finals)
                        .onChange(of: store.config.preferences.general.fuzzy_finals) { store.saveConfig() }
                    Toggle("神经网络重排", isOn: $store.config.preferences.general.enhanced_model)
                        .onChange(of: store.config.preferences.general.enhanced_model) { store.saveConfig() }
                    Toggle("下一词联想", isOn: $store.config.preferences.general.next_word_prediction)
                        .onChange(of: store.config.preferences.general.next_word_prediction) { store.saveConfig() }
                    Toggle("拼音候选附带符号与表情", isOn: $store.config.preferences.general.symbol_candidates)
                        .onChange(of: store.config.preferences.general.symbol_candidates) { store.saveConfig() }
                    Toggle("斜杠 / 快捷输入理科符号与表情", isOn: $store.config.preferences.general.slash_symbols)
                        .onChange(of: store.config.preferences.general.slash_symbols) { store.saveConfig() }
                    Toggle("诗词名著与民俗候选", isOn: $store.config.preferences.general.classics_candidates)
                        .onChange(of: store.config.preferences.general.classics_candidates) { store.saveConfig() }
                    Toggle("候选底部出处脚标", isOn: $store.config.preferences.appearance.classics_subtitle)
                        .onChange(of: store.config.preferences.appearance.classics_subtitle) { store.saveConfig() }
                }
                .padding(8)
            }
        }
    }
}
