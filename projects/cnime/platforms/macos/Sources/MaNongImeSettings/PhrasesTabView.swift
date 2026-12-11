import AppKit
import MaNongImeShared
import SwiftUI
import UniformTypeIdentifiers

public struct PhrasesTabView: View {
    @ObservedObject public var store: SettingsStore
    @State private var newCode = ""
    @State private var newText = ""

    public init(store: SettingsStore) {
        self.store = store
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("词库与短语")
                .font(.title2.bold())

            GroupBox("添加自定义短语") {
                HStack(spacing: 10) {
                    TextField("拼音编码（如 cnpm）", text: $newCode)
                        .textFieldStyle(.roundedBorder)
                        .frame(width: 170)
                    TextField("上屏词句", text: $newText)
                        .textFieldStyle(.roundedBorder)
                    Button("添加") {
                        let code = newCode.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
                        let text = newText.trimmingCharacters(in: .whitespacesAndNewlines)
                        guard !code.isEmpty, !text.isEmpty else { return }
                        if store.serverOnline {
                            store.applyDataAction(["action": "add_phrase", "code": code, "text": text])
                        } else {
                            store.config.preferences.phrases.append(PhraseModel(code: code, text: text))
                            store.saveConfig()
                        }
                        newCode = ""
                        newText = ""
                    }
                    .buttonStyle(.borderedProminent)
                }
                .padding(8)
            }

            GroupBox("已配置的短语（\(store.config.preferences.phrases.count) 条）") {
                VStack(alignment: .leading, spacing: 8) {
                    if store.config.preferences.phrases.isEmpty {
                        Text("暂无自定义短语。")
                            .foregroundColor(.secondary)
                            .padding(.vertical, 12)
                    } else {
                        List {
                            ForEach(Array(store.config.preferences.phrases.enumerated()), id: \.offset) { idx, phrase in
                                HStack {
                                    Text(phrase.code)
                                        .font(.system(.body, design: .monospaced))
                                        .frame(width: 140, alignment: .leading)
                                    Text(phrase.text)
                                    Spacer()
                                    Button("删除", role: .destructive) {
                                        if store.serverOnline {
                                            store.applyDataAction(["action": "remove_phrase", "index": idx])
                                        } else {
                                            store.config.preferences.phrases.remove(at: idx)
                                            store.saveConfig()
                                        }
                                    }
                                    .buttonStyle(.borderless)
                                }
                            }
                        }
                        .frame(minHeight: 220)
                    }

                    HStack {
                        Button("从 JSON 导入短语...") {
                            importPhrasesFromJson()
                        }
                        Button("导出短语为 JSON...") {
                            exportPhrasesToJson()
                        }
                    }
                    .padding(.top, 4)
                }
                .padding(8)
            }
        }
    }

    @MainActor
    private func importPhrasesFromJson() {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [.json]
        panel.allowsMultipleSelection = false
        guard panel.runModal() == .OK, let url = panel.url,
              let data = try? Data(contentsOf: url),
              let parsed = try? JSONDecoder().decode([PhraseModel].self, from: data) else {
            return
        }
        let dicts = parsed.map { ["code": $0.code, "text": $0.text] }
        if store.serverOnline {
            store.applyDataAction(["action": "import_phrases_json", "phrases": dicts])
        } else {
            for p in parsed where !store.config.preferences.phrases.contains(p) {
                store.config.preferences.phrases.append(p)
            }
            store.saveConfig()
        }
    }

    @MainActor
    private func exportPhrasesToJson() {
        let panel = NSSavePanel()
        panel.nameFieldStringValue = "manongime-phrases.json"
        guard panel.runModal() == .OK, let url = panel.url,
              let data = try? JSONEncoder().encode(store.config.preferences.phrases) else {
            return
        }
        try? data.write(to: url)
    }
}
