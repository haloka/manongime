import Foundation
import MaNongImeShared
import SwiftUI

public struct AboutTabView: View {
    @ObservedObject public var store: SettingsStore

    public init(store: SettingsStore) {
        self.store = store
    }

    /// Read from the settings bundle's Info.plist, which the packaging script stamps.
    private static var appVersion: String {
        Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "—"
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("关于")
                .font(.title2.bold())

            GroupBox("码农输入法 (MaNongIme for macOS)") {
                VStack(alignment: .leading, spacing: 8) {
                    Text("版本 \(Self.appVersion)")
                        .font(.headline)
                    Text("与 Windows 版共用同一套 Rust 输入引擎。")
                        .font(.callout)
                        .foregroundColor(.secondary)
                    Text("候选、状态栏与快捷键与 Windows 版保持一致。")
                        .font(.callout)
                        .foregroundColor(.secondary)
                }
                .padding(8)
            }

            GroupBox("开源协议与第三方声明") {
                VStack(alignment: .leading, spacing: 6) {
                    Text("本软件遵循 GNU General Public License v3.0 (GPL-3.0-only) 发布。")
                    Text("内置组件：")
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
