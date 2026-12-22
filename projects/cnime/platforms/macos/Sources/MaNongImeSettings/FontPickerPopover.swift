import MaNongImeShared
import SwiftUI

public struct FontPickerPopover: View {
    @Binding public var selectedFamily: String
    public let onSelect: () -> Void

    @State private var query: String = ""
    @State private var fonts: [FontCandidateItem] = []

    public init(selectedFamily: Binding<String>, onSelect: @escaping () -> Void) {
        self._selectedFamily = selectedFamily
        self.onSelect = onSelect
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("选择候选框字体")
                .font(.headline)
            TextField("搜索已安装中文字体...", text: $query)
                .textFieldStyle(.roundedBorder)

            List(filteredFonts) { item in
                Button {
                    selectedFamily = item.family
                    onSelect()
                } label: {
                    HStack {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(item.displayName)
                                .font(.system(size: 13.5))
                            if item.isRecommended {
                                Text("推荐系统字体")
                                    .font(.caption2)
                                    .foregroundColor(.secondary)
                            }
                        }
                        Spacer()
                        Text("汉字 Aa")
                            .font(.custom(item.family, size: 14))
                            .foregroundColor(.secondary)
                        if item.family == selectedFamily {
                            Image(systemName: "checkmark")
                                .foregroundColor(.accentColor)
                        }
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
            .frame(width: 300, height: 320)
        }
        .padding(14)
        .onAppear {
            if fonts.isEmpty {
                fonts = FontCatalog.availableFonts()
            }
        }
    }

    private var filteredFonts: [FontCandidateItem] {
        let q = query.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if q.isEmpty {
            return fonts
        }
        return fonts.filter {
            $0.family.lowercased().contains(q) || $0.displayName.lowercased().contains(q)
        }
    }
}
