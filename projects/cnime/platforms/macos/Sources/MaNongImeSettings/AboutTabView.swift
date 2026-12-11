import Foundation
import MaNongImeShared
import SwiftUI

public struct AboutTabView: View {
    @ObservedObject public var store: SettingsStore

    public init(store: SettingsStore) {
        self.store = store
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("关于")
                .font(.title2.bold())

            GroupBox("码农输入法 (MaNongIme for macOS)") {
                VStack(alignment: .leading, spacing: 8) {
                    Text("版本：0.5.0 (macOS 14+ InputMethodKit 原生架构)")
                        .font(.headline)
                    Text("共享 Rust Core：`ime-desktop-engine` + `ime-lexicon` + `ime-model-ort` (ONNX Runtime 1.24.4) + `ime-p2p-quic`")
                        .font(.callout)
                        .foregroundColor(.secondary)
                    Text("设计目标：候选窗、悬浮工具条、快捷键逻辑、OpenCC 简繁转换与后量子跨设备协同与 Windows 版本保持一致。")
                        .font(.callout)
                        .foregroundColor(.secondary)
                }
                .padding(8)
            }

            GroupBox("开源协议与第三方声明") {
                VStack(alignment: .leading, spacing: 6) {
                    Text("本软件遵循 GNU General Public License v3.0 (GPL-3.0-only) 发布。")
                    Text("内置组件声明（随安装包分发在 Contents/Resources/Licenses/）：")
                        .font(.callout)
                        .foregroundColor(.secondary)
                    Text("• Microsoft ONNX Runtime 1.24.4 (MIT License)")
                    Text("• OpenCC / ferrous-opencc 简繁转换词典 (Apache-2.0)")
                    Text("• aws-lc-rs / quinn / uniffi")
                }
                .font(.callout)
                .padding(8)
            }
        }
    }
}
