import AppKit
import Foundation
import MaNongImeShared
import SwiftUI

/// Tab 5 · 多端协同与备份 (1:1 aligned with Windows §7.3):
/// Losslessly combines phone collaboration + PairingQrSheet / HubAccountSheet / LuaProposalReviewSheet
/// (migrated from legacy PrivacyTabView), backup/restore & storage paths (from BackupTabView),
/// and diagnostics / version / GPL-3.0-only notices (from AboutTabView).
public struct SyncAndBackupTabView: View {
    @ObservedObject public var store: SettingsStore
    @State private var showPairingSheet = false
    @State private var showPairingUriCheckSheet = false
    @State private var showHubSheet = false
    @State private var showLuaReviewSheet = false
    @State private var showResetAllConfirm = false
    @State private var showResetLegacyCredsConfirm = false
    @State private var isResettingLegacyCreds = false
    @State private var resetCredsTask: Task<Void, Never>?
    @Environment(\.colorScheme) private var colorScheme

    public init(store: SettingsStore) {
        self.store = store
    }

    private static var appVersion: String {
        Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "—"
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            VStack(alignment: .leading, spacing: 2) {
                Text("多端协同与备份")
                    .font(.title2.bold())
                    .foregroundColor(SettingsPalette.textPrimary(for: colorScheme))
                Text("局域网手机配对、imehub 加密同步、完整配置备份与本机诊断")
                    .font(.caption)
                    .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
            }

            // 1. Phone Collaboration & imehub Sync Card (migrated from PrivacyTabView:51-133)
            SettingsCard("手机协同与多端同步", subtitle: "局域网直连 QUIC 端到端加密，可选登录 imehub 跨网络同步词频") {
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
                    Toggle("自动请求路由器端口映射（PCP / NAT-PMP / UPnP）", isOn: $store.config.preferences.collaboration.port_mapping)
                        .onChange(of: store.config.preferences.collaboration.port_mapping) {
                            store.saveConfig()
                            store.refreshP2pState()
                        }
                        .disabled(!store.config.preferences.collaboration.listen)
                    Text("默认关闭；开启后仅映射本机 P2P UDP 端口以提升跨网直连率，120 秒扫码配对窗口仍严格限制仅接受局域网或内网隧道来源。")
                        .font(.caption)
                        .foregroundColor(SettingsPalette.textMuted(for: colorScheme))

                    HStack(spacing: 8) {
                        Text("状态：\(store.p2pStatusLine)")
                            .font(.callout)
                            .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
                        Spacer(minLength: 8)
                        Text("协议 v\(store.netProtocolVersion)")
                            .font(.system(size: 11, weight: .semibold, design: .monospaced))
                            .foregroundColor(SettingsPalette.successText(for: colorScheme))
                            .padding(.horizontal, 8)
                            .padding(.vertical, 2.5)
                            .background(
                                Capsule()
                                    .fill(SettingsPalette.successBg(for: colorScheme))
                            )
                    }

                    if store.credentialsNeedsLocalUpgrade {
                        HStack(alignment: .top, spacing: 8) {
                            Image(systemName: "exclamationmark.triangle.fill")
                                .foregroundColor(.orange)
                            VStack(alignment: .leading, spacing: 3) {
                                Text("检测到更高版本协同凭据（\(store.credentialsFutureVersion.map { "v\($0)" } ?? "新版本")），请升级本机")
                                    .font(.callout.weight(.semibold))
                                Text(store.credentialsUpgradeMessage)
                                    .font(.caption)
                                    .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
                            }
                        }
                        .padding(10)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(Color.orange.opacity(0.12))
                        .cornerRadius(8)
                    } else if store.credentialsNeedsRepairing {
                        VStack(alignment: .leading, spacing: 8) {
                            HStack(alignment: .top, spacing: 8) {
                                Image(systemName: "exclamationmark.triangle.fill")
                                    .foregroundColor(.orange)
                                VStack(alignment: .leading, spacing: 3) {
                                    Text("检测到旧版协同凭据（\(store.credentialsLegacyVersion.map { "v\($0)" } ?? "v1")），需升级重配")
                                        .font(.callout.weight(.semibold))
                                    Text(store.credentialsRepairMessage)
                                        .font(.caption)
                                        .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
                                }
                            }
                            Button("清理旧凭据并重新配对") {
                                showResetLegacyCredsConfirm = true
                            }
                            .buttonStyle(.borderedProminent)
                            .disabled(!store.serverOnline || isResettingLegacyCreds)
                        }
                        .padding(10)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(Color.orange.opacity(0.12))
                        .cornerRadius(8)
                    }

                    if store.pendingLuaScript != nil {
                        HStack {
                            Image(systemName: "exclamationmark.triangle.fill")
                                .foregroundColor(.orange)
                            Text("有待审核的 Lua 规则脚本")
                                .font(.callout.weight(.medium))
                            Spacer()
                            Button("审核脚本...") {
                                showLuaReviewSheet = true
                            }
                            .buttonStyle(.borderedProminent)
                        }
                        .padding(10)
                        .background(Color.orange.opacity(0.12))
                        .cornerRadius(8)
                    }

                    HStack(spacing: 10) {
                        Button("配对新手机 (扫码)") {
                            showPairingSheet = true
                        }
                        .disabled(
                            !store.serverOnline
                                || store.p2pDegraded
                                || store.credentialsNeedsRepairing
                                || store.credentialsNeedsLocalUpgrade
                                || !store.config.preferences.collaboration.listen
                        )

                        Button("校验配对链接") {
                            showPairingUriCheckSheet = true
                        }

                        Button(store.hubLinked ? "管理账号同步 (已登录)" : "登录账号同步 (imehub)") {
                            showHubSheet = true
                        }
                        .disabled(
                            !store.serverOnline
                                || store.p2pDegraded
                                || store.credentialsNeedsRepairing
                                || store.credentialsNeedsLocalUpgrade
                                || (!store.hubLinked && !store.config.preferences.collaboration.listen)
                        )

                        Button("刷新状态") {
                            store.refreshP2pState()
                        }
                    }

                    if store.hubLinked {
                        Text(
                            "云端目录：dir_seq=\(store.hubDirSeq) · 最近同步：\(store.hubDirSyncInFlight ? "同步中…" : SettingsStore.formatDirSyncTime(store.hubLastDirSyncUnix)) · 已信任云端设备 \(store.hubTrustedCloudPeers) 台"
                        )
                        .font(.caption)
                        .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
                    }

                    if store.p2pDegraded {
                        Text("系统钥匙串当前不可用（安全降级模式），已禁用多端协同与 imehub 账号同步。")
                            .font(.caption)
                            .foregroundColor(.orange)
                    } else if !store.config.preferences.collaboration.listen {
                        Text("请先开启「允许已配对的手机连接」（局域网协同监听），再配对新手机或登录账号同步 (imehub)。")
                            .font(.caption)
                            .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
                    }

                    if !store.pairedDevices.isEmpty {
                        Divider()
                        Text("已信任设备")
                            .font(.subheadline.weight(.semibold))
                        ForEach(store.pairedDevices) { dev in
                            HStack {
                                VStack(alignment: .leading, spacing: 2) {
                                    HStack(spacing: 6) {
                                        Text("\(dev.deviceName) (\(dev.platform))")
                                        Text("v\(dev.protocolVersion)")
                                            .font(.system(size: 10.5, weight: .semibold, design: .monospaced))
                                            .foregroundColor(SettingsPalette.successText(for: colorScheme))
                                            .padding(.horizontal, 6)
                                            .padding(.vertical, 1.5)
                                            .background(
                                                Capsule()
                                                    .fill(SettingsPalette.successBg(for: colorScheme))
                                            )
                                    }
                                    Text("指纹：\(dev.fingerprintShort)")
                                        .font(.caption)
                                        .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
                                }
                                Spacer()
                                Button("移除本地配对", role: .destructive) {
                                    let client = store.client
                                    let deviceId = dev.id
                                    Task { @MainActor in
                                        let errMsg: String? = await Task.detached(priority: .userInitiated) {
                                            do {
                                                _ = try client.p2pAction(["action": "unpair_device", "device_id_hex": deviceId])
                                                return nil
                                            } catch {
                                                return error.localizedDescription
                                            }
                                        }.value
                                        if let errMsg {
                                            store.statusMessage = "取消配对失败：\(errMsg)"
                                        }
                                        store.refreshP2pState()
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // 2. Configuration & User Data Backup Card (migrated from BackupTabView)
            SettingsCard("配置备份与恢复", subtitle: "导出全部设置、自定义短语与个人词频，换机或重装后一键恢复") {
                VStack(alignment: .leading, spacing: 12) {
                    HStack(spacing: 10) {
                        Button("导出备份文件...") {
                            exportBackup()
                        }
                        .buttonStyle(.borderedProminent)
                        .disabled(!store.serverOnline)

                        Button("从备份文件恢复...") {
                            importBackup()
                        }
                        .disabled(!store.serverOnline)

                        Spacer()

                        Button("恢复全部默认设置", role: .destructive) {
                            showResetAllConfirm = true
                        }
                    }

                    if !store.serverOnline {
                        Text("导入导出完整备份前，请先在任意输入框切至码农输入法以连接后台服务。")
                            .font(.caption)
                            .foregroundColor(.orange)
                    }
                }
            }

            // 3. Diagnostics, Storage Paths & About Card (migrated from BackupTabView + AboutTabView)
            SettingsCard("服务状态、诊断与关于") {
                VStack(alignment: .leading, spacing: 12) {
                    HStack(spacing: 10) {
                        Text("码农输入法 for macOS")
                            .font(.headline)
                        Text("v\(Self.appVersion)")
                            .font(.system(.caption, design: .monospaced))
                            .padding(.horizontal, 7)
                            .padding(.vertical, 2)
                            .background(
                                Capsule()
                                    .fill(SettingsPalette.surfaceBg(for: colorScheme))
                            )
                            .overlay(
                                Capsule()
                                    .stroke(SettingsPalette.border(for: colorScheme), lineWidth: 0.75)
                            )
                        Text("协议 v\(store.netProtocolVersion)")
                            .font(.system(size: 10.5, weight: .semibold, design: .monospaced))
                            .foregroundColor(SettingsPalette.successText(for: colorScheme))
                            .padding(.horizontal, 7)
                            .padding(.vertical, 2)
                            .background(
                                Capsule()
                                    .fill(SettingsPalette.successBg(for: colorScheme))
                            )
                        Spacer()
                        HStack(spacing: 5) {
                            Circle()
                                .fill(store.serverOnline ? SettingsPalette.successText(for: colorScheme) : Color.orange)
                                .frame(width: 7, height: 7)
                            Text(store.serverOnline ? "输入服务在线" : "离线配置模式")
                                .font(.caption.weight(.medium))
                                .foregroundColor(store.serverOnline ? SettingsPalette.successText(for: colorScheme) : .orange)
                        }
                        .padding(.horizontal, 9)
                        .padding(.vertical, 4)
                        .background(
                            Capsule()
                                .fill(store.serverOnline ? SettingsPalette.successBg(for: colorScheme) : Color.orange.opacity(0.14))
                        )
                    }

                    Text("与 Windows 版共用同一套 Rust 共享核心，候选渲染、浮动托盘与快捷键保持跨端一致。")
                        .font(.callout)
                        .foregroundColor(SettingsPalette.textMuted(for: colorScheme))

                    Divider()

                    Toggle("启用本地诊断日志（仅记录耗时与状态，绝不记录输入明文）", isOn: $store.config.preferences.privacy.diagnostic_log)
                        .onChange(of: store.config.preferences.privacy.diagnostic_log) { store.saveConfig() }

                    VStack(alignment: .leading, spacing: 4) {
                        Text("配置文件：\(store.client.prefsPath.path)")
                            .font(.system(.caption, design: .monospaced))
                            .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
                            .textSelection(.enabled)
                        Text("控制通道：\(store.client.socketPath)")
                            .font(.system(.caption, design: .monospaced))
                            .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
                            .textSelection(.enabled)
                        Text("加密密钥：保存于 macOS 登录钥匙串（AES-256-GCM）")
                            .font(.caption)
                            .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
                    }

                    HStack(spacing: 10) {
                        Button("打开配置目录") {
                            NSWorkspace.shared.open(store.client.dataDir)
                        }
                    }

                    Divider()

                    VStack(alignment: .leading, spacing: 4) {
                        Text("开源协议与第三方声明")
                            .font(.subheadline.weight(.semibold))
                        Text("本软件遵循 GNU General Public License v3.0 (GPL-3.0-only) 发布。")
                            .font(.caption)
                        Text("• Microsoft ONNX Runtime 1.24.4 (MIT License)")
                            .font(.caption)
                            .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
                        Text("• OpenCC / ferrous-opencc 简繁转换词典 (Apache-2.0)")
                            .font(.caption)
                            .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
                        Text("• aws-lc-rs / quinn / uniffi")
                            .font(.caption)
                            .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
                    }
                }
            }
        }
        .sheet(isPresented: $showPairingSheet) {
            PairingQrSheet(store: store, isPresented: $showPairingSheet)
        }
        .sheet(isPresented: $showPairingUriCheckSheet) {
            PairingUriCheckSheet(isPresented: $showPairingUriCheckSheet)
        }
        .sheet(isPresented: $showHubSheet) {
            HubAccountSheet(store: store, isPresented: $showHubSheet)
        }
        .sheet(isPresented: $showLuaReviewSheet) {
            LuaProposalReviewSheet(store: store, isPresented: $showLuaReviewSheet)
        }
        .alert("清理旧版协同凭据？", isPresented: $showResetLegacyCredsConfirm) {
            Button("取消", role: .cancel) {}
            Button("确认清理并重配", role: .destructive) {
                resetLegacyCredentialsAsync()
            }
        } message: {
            Text("将移除不兼容的旧版网络协议凭据文件，以便生成纯血 v\(store.netProtocolVersion) 凭据并重新扫码或登录 imehub（不会删除词库、自定义短语或外观配置）。")
        }
        .alert("恢复全部默认设置？", isPresented: $showResetAllConfirm) {
            Button("取消", role: .cancel) {}
            Button("确认恢复", role: .destructive) {
                store.resetAllToDefaults()
            }
        } message: {
            Text("将把外观、常规、浮动托盘与隐私偏好重置为出厂默认值（不会删除自定义短语与已学习词频）。")
        }
        .onDisappear {
            resetCredsTask?.cancel()
            resetCredsTask = nil
            isResettingLegacyCreds = false
        }
    }

    @MainActor
    private func exportBackup() {
        let panel = NSSavePanel()
        panel.nameFieldStringValue = "MaNongIme-Backup.cnimebak"
        guard panel.runModal() == .OK, let url = panel.url else { return }
        store.applyDataAction(["action": "export_backup", "path": url.path])
    }

    @MainActor
    private func importBackup() {
        let panel = NSOpenPanel()
        panel.allowsMultipleSelection = false
        guard panel.runModal() == .OK, let url = panel.url else { return }
        store.applyDataAction(["action": "import_backup", "path": url.path])
    }

    @MainActor
    private func resetLegacyCredentialsAsync() {
        guard !isResettingLegacyCreds else { return }
        resetCredsTask?.cancel()
        isResettingLegacyCreds = true
        let client = store.client
        resetCredsTask = Task { @MainActor in
            let errMsg: String? = await Task.detached(priority: .userInitiated) {
                do {
                    _ = try client.p2pAction(["action": "reset_legacy_credentials"])
                    return nil
                } catch {
                    return error.localizedDescription
                }
            }.value
            guard !Task.isCancelled else {
                isResettingLegacyCreds = false
                return
            }
            isResettingLegacyCreds = false
            if let errMsg {
                store.statusMessage = "清理旧凭据失败：\(errMsg)"
            } else {
                store.statusMessage = "已清理旧版协同凭据，请重新扫码配对或登录 imehub"
            }
            store.refreshP2pState()
        }
    }
}
