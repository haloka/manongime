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
                    Toggle("输出繁体中文 (OpenCC)", isOn: $store.config.traditional)
                        .onChange(of: store.config.traditional) { store.saveConfig() }
                    Toggle("按应用记住中英文状态（Terminal/iTerm 等自动英文）", isOn: $store.config.preferences.general.remember_app_mode)
                        .onChange(of: store.config.preferences.general.remember_app_mode) { store.saveConfig() }

                    Divider()

                    Toggle("轻按 Shift 切换中英文 (< 300ms)", isOn: $store.config.shift_toggle)
                        .onChange(of: store.config.shift_toggle) { store.saveConfig() }
                    HStack {
                        Text("Shift 键位")
                        Spacer()
                        Picker("", selection: $store.config.preferences.general.shift_keys) {
                            Text("左 / 右 Shift").tag(UInt8(0))
                            Text("仅左 Shift").tag(UInt8(1))
                            Text("仅右 Shift").tag(UInt8(2))
                        }
                        .pickerStyle(.segmented)
                        .frame(width: 240)
                        .onChange(of: store.config.preferences.general.shift_keys) { store.saveConfig() }
                    }
                    Toggle("候选时按 Shift 直接上屏原始拼音并切英文", isOn: $store.config.preferences.general.shift_raw)
                        .onChange(of: store.config.preferences.general.shift_raw) { store.saveConfig() }

                    HStack {
                        Text("翻页按键")
                        Spacer()
                        Picker("", selection: $store.config.preferences.general.page_keys) {
                            Text("- / = 与 PageUp / PageDown").tag(UInt8(0))
                            Text("仅 [ ] / PageUp / Down").tag(UInt8(1))
                            Text("仅 - / =").tag(UInt8(2))
                        }
                        .frame(width: 260)
                        .onChange(of: store.config.preferences.general.page_keys) { store.saveConfig() }
                    }
                }
                .padding(8)
            }

            GroupBox("拼音纠错与智能语言模型") {
                VStack(alignment: .leading, spacing: 12) {
                    Toggle("启用智能拼写纠错", isOn: $store.config.preferences.general.correction)
                        .onChange(of: store.config.preferences.general.correction) { store.saveConfig() }
                    Toggle("模糊声母 (z/zh, c/ch, s/sh)", isOn: $store.config.preferences.general.fuzzy_initials)
                        .onChange(of: store.config.preferences.general.fuzzy_initials) { store.saveConfig() }
                    Toggle("模糊韵母 (an/ang, en/eng, in/ing)", isOn: $store.config.preferences.general.fuzzy_finals)
                        .onChange(of: store.config.preferences.general.fuzzy_finals) { store.saveConfig() }
                    Toggle("启用神经语言模型 (ONNX Runtime) 重排", isOn: $store.config.preferences.general.enhanced_model)
                        .onChange(of: store.config.preferences.general.enhanced_model) { store.saveConfig() }
                    Toggle("上屏后展示下一词预测（数字键直接上屏）", isOn: $store.config.preferences.general.next_word_prediction)
                        .onChange(of: store.config.preferences.general.next_word_prediction) { store.saveConfig() }
                }
                .padding(8)
            }
        }
    }
}
