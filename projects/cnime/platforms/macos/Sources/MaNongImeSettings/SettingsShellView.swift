import MaNongImeShared
import SwiftUI

public enum SettingsTab: String, CaseIterable, Identifiable {
    case general = "常规"
    case appearance = "外观与候选"
    case toolbar = "工具条"
    case phrases = "词库与短语"
    case privacy = "学习与记录"
    case backup = "备份恢复"
    case about = "关于"

    public var id: String { rawValue }

    public var symbol: String {
        switch self {
        case .general: return "slider.horizontal.3"
        case .appearance: return "paintbrush"
        case .toolbar: return "dock.rectangle"
        case .phrases: return "text.book.closed"
        case .privacy: return "hand.raised"
        case .backup: return "externaldrive.badge.timemachine"
        case .about: return "info.circle"
        }
    }
}

public struct SettingsShellView: View {
    @ObservedObject public var store: SettingsStore
    @State private var selectedTab: SettingsTab = .general
    @State private var hoveredTab: SettingsTab?
    @Environment(\.colorScheme) private var colorScheme

    public init(store: SettingsStore) {
        self.store = store
    }

    private func sidebarFill(for tab: SettingsTab) -> Color {
        if selectedTab == tab {
            return SettingsPalette.accent(for: colorScheme).opacity(0.14)
        }
        return hoveredTab == tab ? Color.primary.opacity(0.06) : Color.clear
    }

    public var body: some View {
        HStack(spacing: 0) {
            // Left Sidebar (200pt matching Windows settings_window.rs)
            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 10) {
                    RoundedRectangle(cornerRadius: 8)
                        .fill(SettingsPalette.accent(for: colorScheme))
                        .frame(width: 28, height: 28)
                        .overlay(Text("码").font(.system(size: 14, weight: .bold)).foregroundColor(.white))
                    VStack(alignment: .leading, spacing: 1) {
                        Text("码农输入法")
                            .font(.headline)
                        Text(store.serverOnline ? "服务已连接" : "离线配置模式")
                            .font(.caption2)
                            .foregroundColor(.secondary)
                    }
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 12)

                ForEach(SettingsTab.allCases) { tab in
                    Button {
                        selectedTab = tab
                    } label: {
                        HStack(spacing: 10) {
                            Image(systemName: tab.symbol)
                                .frame(width: 18)
                            Text(tab.rawValue)
                                .font(.system(size: 13.5, weight: selectedTab == tab ? .semibold : .regular))
                            Spacer()
                        }
                        .padding(.horizontal, 12)
                        .padding(.vertical, 8)
                        .background(
                            RoundedRectangle(cornerRadius: 7)
                                .fill(sidebarFill(for: tab))
                        )
                        // The whole row is the button, not just its icon and title.
                        .contentShape(RoundedRectangle(cornerRadius: 7))
                        .foregroundColor(selectedTab == tab ? SettingsPalette.accent(for: colorScheme) : .primary)
                    }
                    .buttonStyle(.plain)
                    .onHover { inside in
                        if inside {
                            hoveredTab = tab
                        } else if hoveredTab == tab {
                            hoveredTab = nil
                        }
                    }
                    .padding(.horizontal, 8)
                }

                Spacer()

                if !store.statusMessage.isEmpty {
                    Text(store.statusMessage)
                        .font(.caption)
                        .foregroundColor(.secondary)
                        .padding(.horizontal, 14)
                        .padding(.bottom, 10)
                }
            }
            .frame(width: 200)
            .background(SettingsPalette.windowBg(for: colorScheme))

            Divider()

            // Main content area
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    tabContent
                }
                .padding(24)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .background(SettingsPalette.windowBg(for: colorScheme).opacity(0.65))
        }
    }

    @ViewBuilder
    private var tabContent: some View {
        switch selectedTab {
        case .general: GeneralTabView(store: store)
        case .appearance: AppearanceTabView(store: store)
        case .toolbar: ToolbarTabView(store: store)
        case .phrases: PhrasesTabView(store: store)
        case .privacy: PrivacyTabView(store: store)
        case .backup: BackupTabView(store: store)
        case .about: AboutTabView(store: store)
        }
    }
}
