import MaNongImeShared
import SwiftUI

public struct PrivacyTabView: View {
    @ObservedObject public var store: SettingsStore
    @State private var showPairingSheet = false
    @State private var showHubSheet = false
    @State private var showLuaReviewSheet = false

    public init(store: SettingsStore) {
        self.store = store
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("学习与记录")
                .font(.title2.bold())

            GroupBox("本地个性化学习与统计") {
                VStack(alignment: .leading, spacing: 12) {
                    Toggle("从输入中学习词频", isOn: $store.config.preferences.privacy.learning)
                        .onChange(of: store.config.preferences.privacy.learning) { store.saveConfig() }
                    Toggle("记录打字测速与每日字数统计（仅限本机）", isOn: $store.config.preferences.privacy.observations)
                        .onChange(of: store.config.preferences.privacy.observations) { store.saveConfig() }
                    Text("个人词频与 P2P 凭据均通过 macOS 登录钥匙串 AES-256-GCM 加密保存；所有数据仅保留在本机。")
                        .font(.caption)
                        .foregroundColor(.secondary)

                    if !store.speedLine.isEmpty {
                        Text(store.speedLine)
                            .font(.callout)
                            .foregroundColor(.secondary)
                    }

                    HStack(spacing: 10) {
                        Button("撤销上次学习") {
                            store.applyDataAction(["action": "undo_learning"])
                        }
                        Button("清空已学习词条", role: .destructive) {
                            store.applyDataAction(["action": "clear_learning"])
                        }
                        Button("清空打字速度记录") {
                            store.applyDataAction(["action": "clear_typing_speed"])
                        }
                    }
                    .disabled(!store.serverOnline)
                }
                .padding(8)
            }

            GroupBox("手机协同") {
                VStack(alignment: .leading, spacing: 12) {
                    Toggle("允许已配对的手机连接", isOn: $store.config.preferences.collaboration.listen)
                        .onChange(of: store.config.preferences.collaboration.listen) {
                            store.saveConfig()
                            store.refreshP2pState()
                        }
                    Toggle("同步剪贴板（端到端加密）", isOn: $store.config.preferences.collaboration.clipboard_sync)
                        .onChange(of: store.config.preferences.collaboration.clipboard_sync) {
                            store.saveConfig()
                            store.refreshP2pState()
                        }
                        .disabled(!store.config.preferences.collaboration.listen)

                    Text("状态：\(store.p2pStatusLine)")
                        .font(.callout)
                        .foregroundColor(.secondary)

                    if store.pendingLuaScript != nil {
                        HStack {
                            Image(systemName: "exclamationmark.triangle.fill")
                                .foregroundColor(.orange)
                            Text("有待审核的 Lua 脚本")
                            Spacer()
                            Button("审核脚本...") {
                                showLuaReviewSheet = true
                            }
                            .buttonStyle(.borderedProminent)
                        }
                        .padding(8)
                        .background(Color.orange.opacity(0.12))
                        .cornerRadius(6)
                    }

                    HStack(spacing: 10) {
                        Button("配对新手机 (扫码)") {
                            showPairingSheet = true
                        }
                        .disabled(!store.serverOnline || !store.config.preferences.collaboration.listen)

                        Button(store.hubLinked ? "管理账号同步 (已登录)" : "登录账本同步 (imehub)") {
                            showHubSheet = true
                        }
                        .disabled(!store.serverOnline)

                        Button("刷新状态") {
                            store.refreshP2pState()
                        }
                    }

                    if !store.pairedDevices.isEmpty {
                        Divider()
                        Text("已信任设备")
                            .font(.subheadline.weight(.semibold))
                        ForEach(store.pairedDevices) { dev in
                            HStack {
                                VStack(alignment: .leading) {
                                    Text("\(dev.deviceName) (\(dev.platform))")
                                    Text("指纹：\(dev.fingerprintShort)")
                                        .font(.caption)
                                        .foregroundColor(.secondary)
                                }
                                Spacer()
                                Button("取消配对", role: .destructive) {
                                    _ = try? store.client.p2pAction(["action": "unpair_device", "device_id_hex": dev.id])
                                    store.refreshP2pState()
                                }
                            }
                        }
                    }
                }
                .padding(8)
            }
        }
        .sheet(isPresented: $showPairingSheet) {
            PairingQrSheet(store: store, isPresented: $showPairingSheet)
        }
        .sheet(isPresented: $showHubSheet) {
            HubAccountSheet(store: store, isPresented: $showHubSheet)
        }
        .sheet(isPresented: $showLuaReviewSheet) {
            LuaProposalReviewSheet(store: store, isPresented: $showLuaReviewSheet)
        }
    }
}
