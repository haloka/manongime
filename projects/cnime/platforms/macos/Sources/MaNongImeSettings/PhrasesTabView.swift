import AppKit
import MaNongImeShared
import SwiftUI
import UniformTypeIdentifiers

public struct PhrasesTabView: View {
    @ObservedObject public var store: SettingsStore
    @State private var newCode = ""
    @State private var newText = ""
    @Environment(\.colorScheme) private var colorScheme

    public init(store: SettingsStore) {
        self.store = store
    }

    public static func normalizePhraseCode(_ raw: String) -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.hasPrefix("/") {
            return trimmed
        }
        return trimmed.lowercased()
    }

    public static func isValidPhrase(code: String, text: String) -> Bool {
        let bytes = Array(code.utf8)
        guard !bytes.isEmpty, bytes.count <= 64,
              !text.isEmpty, text.count <= 64,
              !text.unicodeScalars.contains(where: { CharacterSet.controlCharacters.contains($0) }) else {
            return false
        }
        if bytes[0] == 0x2F {
            return bytes.count >= 2
                && bytes.dropFirst().allSatisfy {
                    ($0 >= 0x30 && $0 <= 0x39)
                        || ($0 >= 0x41 && $0 <= 0x5A)
                        || ($0 >= 0x61 && $0 <= 0x7A)
                        || $0 == 0x5F
                        || $0 == 0x2D
                }
        }
        return bytes.contains(where: { $0 >= 0x61 && $0 <= 0x7A })
            && bytes.allSatisfy { ($0 >= 0x61 && $0 <= 0x7A) || $0 == 0x27 || $0 == 0x20 }
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            VStack(alignment: .leading, spacing: 2) {
                Text("词库与短语")
                    .font(.title2.bold())
                    .foregroundColor(SettingsPalette.textPrimary(for: colorScheme))
                Text("支持全拼输入码及 /斜杠自定义码（最多 1000 条）")
                    .font(.caption)
                    .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
            }

            SettingsCard("添加自定义短语") {
                HStack(spacing: 10) {
                    TextField("输入码（如 cnpm 或 /myeq）", text: $newCode)
                        .textFieldStyle(.roundedBorder)
                        .frame(width: 195)
                    TextField("上屏词句", text: $newText)
                        .textFieldStyle(.roundedBorder)
                    Button("添加") {
                        let code = Self.normalizePhraseCode(newCode)
                        let text = newText.trimmingCharacters(in: .whitespacesAndNewlines)
                        guard Self.isValidPhrase(code: code, text: text) else {
                            store.statusMessage = "短语输入码须为小写拼音或 /斜杠码（1–64字节），文字须为1–64字"
                            return
                        }
                        if store.config.preferences.phrases.count >= 1000 {
                            store.statusMessage = "自定义短语最多 1000 条"
                            return
                        }
                        let candidate = PhraseModel(code: code, text: text)
                        if store.config.preferences.phrases.contains(candidate) {
                            store.statusMessage = "该短语已存在"
                            return
                        }
                        if store.serverOnline {
                            store.applyDataAction(["action": "add_phrase", "code": code, "text": text])
                        } else {
                            store.config.preferences.phrases.append(candidate)
                            store.saveConfig()
                        }
                        newCode = ""
                        newText = ""
                    }
                    .buttonStyle(.borderedProminent)
                }
            }

            SettingsCard("已配置的短语（\(store.config.preferences.phrases.count) 条）") {
                VStack(alignment: .leading, spacing: 10) {
                    if store.config.preferences.phrases.isEmpty {
                        Text("暂无自定义短语。可在上方添加常用地址、代码片段或 /斜杠符号。")
                            .font(.callout)
                            .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
                            .padding(.vertical, 12)
                    } else {
                        List {
                            ForEach(Array(store.config.preferences.phrases.enumerated()), id: \.offset) { _, phrase in
                                HStack {
                                    Text(phrase.code)
                                        .font(.system(.body, design: .monospaced))
                                        .foregroundColor(SettingsPalette.accent(for: colorScheme))
                                        .frame(width: 140, alignment: .leading)
                                    Text(phrase.text)
                                        .foregroundColor(SettingsPalette.textPrimary(for: colorScheme))
                                    Spacer()
                                    Button("删除", role: .destructive) {
                                        guard let liveIdx = store.config.preferences.phrases.firstIndex(of: phrase) else {
                                            return
                                        }
                                        if store.serverOnline {
                                            store.applyDataAction(["action": "remove_phrase", "index": liveIdx])
                                        } else {
                                            store.config.preferences.phrases.remove(at: liveIdx)
                                            store.saveConfig()
                                        }
                                    }
                                    .buttonStyle(.borderless)
                                }
                            }
                        }
                        .frame(minHeight: 240)
                        .clipShape(RoundedRectangle(cornerRadius: 6))
                    }

                    HStack(spacing: 10) {
                        Button("从 JSON 导入短语...") {
                            importPhrasesFromJson()
                        }
                        Button("导出短语为 JSON...") {
                            exportPhrasesToJson()
                        }
                    }
                    .padding(.top, 2)
                }
            }
        }
    }

    @MainActor
    private func importPhrasesFromJson() {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [.json]
        panel.allowsMultipleSelection = false
        guard panel.runModal() == .OK, let url = panel.url else {
            return
        }
        do {
            let data = try Data(contentsOf: url)
            let parsed = try JSONDecoder().decode([PhraseModel].self, from: data)
            let normalized = parsed.compactMap { item -> PhraseModel? in
                let code = Self.normalizePhraseCode(item.code)
                let text = item.text.trimmingCharacters(in: .whitespacesAndNewlines)
                guard Self.isValidPhrase(code: code, text: text) else { return nil }
                return PhraseModel(code: code, text: text)
            }
            if store.serverOnline {
                let dicts = normalized.prefix(1000).map { ["code": $0.code, "text": $0.text] }
                store.applyDataAction(["action": "import_phrases_json", "phrases": dicts])
            } else {
                for p in normalized where !store.config.preferences.phrases.contains(p) {
                    if store.config.preferences.phrases.count >= 1000 {
                        break
                    }
                    store.config.preferences.phrases.append(p)
                }
                store.saveConfig()
            }
        } catch {
            store.statusMessage = "导入短语失败：\(error.localizedDescription)"
        }
    }

    @MainActor
    private func exportPhrasesToJson() {
        let panel = NSSavePanel()
        panel.nameFieldStringValue = "manongime-phrases.json"
        guard panel.runModal() == .OK, let url = panel.url else {
            return
        }
        do {
            let encoder = JSONEncoder()
            encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
            let data = try encoder.encode(store.config.preferences.phrases)
            try data.write(to: url, options: .atomic)
            store.statusMessage = "已导出短语到 \(url.lastPathComponent)"
        } catch {
            store.statusMessage = "导出短语失败：\(error.localizedDescription)"
        }
    }
}
