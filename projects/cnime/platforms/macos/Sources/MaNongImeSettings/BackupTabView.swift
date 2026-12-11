import AppKit
import MaNongImeShared
import SwiftUI

public struct BackupTabView: View {
    @ObservedObject public var store: SettingsStore

    public init(store: SettingsStore) {
        self.store = store
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("备份恢复")
                .font(.title2.bold())

            GroupBox("完整配置与词库备份 (.cnimebak)") {
                VStack(alignment: .leading, spacing: 12) {
                    Text("导出的 `.cnimebak` 备份包包含当前全部输入配置、自定义短语以及加密个人词频 CRDT 快照，可在重装系统或迁移 Mac 时恢复。")
                        .font(.callout)
                        .foregroundColor(.secondary)

                    HStack(spacing: 12) {
                        Button("导出备份文件...") {
                            exportBackup()
                        }
                        .buttonStyle(.borderedProminent)
                        .disabled(!store.serverOnline)

                        Button("从备份文件恢复...") {
                            importBackup()
                        }
                        .disabled(!store.serverOnline)
                    }

                    if !store.serverOnline {
                        Text("提示：请先在顶部输入法菜单切换到“码农输入法”，再执行词库导入导出。")
                            .font(.caption)
                            .foregroundColor(.orange)
                    }
                }
                .padding(8)
            }

            GroupBox("本机存储路径") {
                VStack(alignment: .leading, spacing: 6) {
                    Text("配置文件：\(store.client.prefsPath.path)")
                        .font(.system(.caption, design: .monospaced))
                        .textSelection(.enabled)
                    Text("控制通道：\(store.client.socketPath)")
                        .font(.system(.caption, design: .monospaced))
                        .textSelection(.enabled)
                    Text("主密钥保管：macOS 登录钥匙串 (Keychain Services · service=com.manongime.inputmethod.MaNongIme)")
                        .font(.caption)
                        .foregroundColor(.secondary)
                }
                .padding(8)
            }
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
}
