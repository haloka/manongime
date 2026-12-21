import MaNongImeShared
import SwiftUI

public struct PrivacyTabView: View {
    @ObservedObject public var store: SettingsStore
    @Environment(\.colorScheme) private var colorScheme

    public init(store: SettingsStore) {
        self.store = store
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            VStack(alignment: .leading, spacing: 2) {
                Text("学习与隐私")
                    .font(.title2.bold())
                    .foregroundColor(SettingsPalette.textPrimary(for: colorScheme))
                Text("本地词频学习、统计容量上限与零云端上传承诺")
                    .font(.caption)
                    .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
            }

            // Green Zero-Cloud Local Privacy Commitment Banner (§7.3)
            HStack(alignment: .top, spacing: 10) {
                Image(systemName: "checkmark.shield.fill")
                    .font(.system(size: 16))
                    .foregroundColor(SettingsPalette.successText(for: colorScheme))
                    .padding(.top, 1)
                VStack(alignment: .leading, spacing: 3) {
                    Text("100% 本地离线 · 零云端上传")
                        .font(.subheadline.weight(.semibold))
                        .foregroundColor(SettingsPalette.successText(for: colorScheme))
                    Text("所有输入内容、个人词频与测速统计均仅留存于本机，词频文件与 P2P 凭据由 macOS 登录钥匙串 AES-256-GCM 加密保护；在密码框与终端安全输入上下文中自动禁学并静默浮卡。")
                        .font(.caption)
                        .foregroundColor(SettingsPalette.successText(for: colorScheme).opacity(0.92))
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                RoundedRectangle(cornerRadius: 10)
                    .fill(SettingsPalette.successBg(for: colorScheme))
            )
            .overlay(
                RoundedRectangle(cornerRadius: 10)
                    .stroke(SettingsPalette.successText(for: colorScheme).opacity(0.25), lineWidth: 1)
            )

            SettingsCard("个性化词频学习") {
                VStack(alignment: .leading, spacing: 12) {
                    Toggle("从输入中学习词频与常用词组", isOn: $store.config.preferences.privacy.learning)
                        .onChange(of: store.config.preferences.privacy.learning) { store.saveConfig() }

                    Text("开启后会根据你的选词习惯逐步优化本地排位；可随时撤销最近一次学习或彻底清空。")
                        .font(.caption)
                        .foregroundColor(SettingsPalette.textMuted(for: colorScheme))

                    HStack(spacing: 10) {
                        Button("撤销上次学习") {
                            store.applyDataAction(["action": "undo_learning"])
                        }
                        Button("清空已学习词条", role: .destructive) {
                            store.applyDataAction(["action": "clear_learning"])
                        }
                    }
                    .disabled(!store.serverOnline)
                }
            }

            SettingsCard("本地观察与测速统计") {
                VStack(alignment: .leading, spacing: 12) {
                    Toggle("记录打字测速与每日字数统计（仅限本机）", isOn: $store.config.preferences.privacy.observations)
                        .onChange(of: store.config.preferences.privacy.observations) { store.saveConfig() }

                    HStack {
                        Text("本地记录容量上限（\(store.config.preferences.privacy.observation_limit_mb) MB）")
                        Spacer()
                        Stepper(
                            "",
                            value: $store.config.preferences.privacy.observation_limit_mb,
                            in: 10...500,
                            step: 10
                        )
                        .labelsHidden()
                        .onChange(of: store.config.preferences.privacy.observation_limit_mb) { store.saveConfig() }
                    }

                    if !store.speedLine.isEmpty {
                        Text(store.speedLine)
                            .font(.callout)
                            .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
                    }

                    HStack(spacing: 10) {
                        Button("清空打字速度记录", role: .destructive) {
                            store.applyDataAction(["action": "clear_typing_speed"])
                        }
                        .disabled(!store.serverOnline)
                    }
                }
            }
        }
    }
}
