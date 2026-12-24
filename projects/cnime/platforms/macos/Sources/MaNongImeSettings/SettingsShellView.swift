import AppKit
import MaNongImeShared
import SwiftUI

public enum SettingsSectionGroup: String, CaseIterable, Identifiable {
    case experience = "体验与外观"
    case lexiconAndPrivacy = "词库与隐私"
    case systemAndSync = "系统与协同"

    public var id: String { rawValue }

    public var tabs: [SettingsTab] {
        switch self {
        case .experience: return [.appearance, .general, .toolbar]
        case .lexiconAndPrivacy: return [.phrases, .privacy]
        case .systemAndSync: return [.syncAndBackup]
        }
    }
}

public enum SettingsTab: String, CaseIterable, Identifiable {
    case appearance = "外观与皮肤"
    case general = "常规与按键"
    case toolbar = "浮动托盘与测速"
    case phrases = "词库与短语"
    case privacy = "学习与隐私"
    case syncAndBackup = "多端协同与备份"

    public var id: String { rawValue }

    public var routeKey: String {
        switch self {
        case .appearance: return "appearance"
        case .general: return "general"
        case .toolbar: return "toolbar"
        case .phrases: return "phrases"
        case .privacy: return "privacy"
        case .syncAndBackup: return "sync_and_backup"
        }
    }

    public static func from(routeKey: String) -> SettingsTab? {
        allCases.first(where: { $0.routeKey == routeKey })
    }

    public var symbol: String {
        switch self {
        case .appearance: return "paintbrush"
        case .general: return "slider.horizontal.3"
        case .toolbar: return "dock.rectangle"
        case .phrases: return "text.book.closed"
        case .privacy: return "hand.raised"
        case .syncAndBackup: return "arrow.triangle.2.circlepath.circle"
        }
    }
}

/// Single-elevation card surface matching Paper & Ink (Light) / Linear Graphite (Dark) (§2.3).
public struct SettingsCard<Content: View>: View {
    public let title: String?
    public let subtitle: String?
    @ViewBuilder public let content: () -> Content
    @Environment(\.colorScheme) private var colorScheme

    public init(_ title: String? = nil, subtitle: String? = nil, @ViewBuilder content: @escaping () -> Content) {
        self.title = title
        self.subtitle = subtitle
        self.content = content
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            if let title {
                VStack(alignment: .leading, spacing: 2) {
                    Text(title)
                        .font(.system(size: 13.5, weight: .semibold))
                        .foregroundColor(SettingsPalette.textPrimary(for: colorScheme))
                    if let subtitle {
                        Text(subtitle)
                            .font(.caption)
                            .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
                    }
                }
            }
            content()
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            RoundedRectangle(cornerRadius: 10)
                .fill(SettingsPalette.cardBg(for: colorScheme))
        )
        .overlay(
            RoundedRectangle(cornerRadius: 10)
                .stroke(SettingsPalette.border(for: colorScheme), lineWidth: 1)
        )
    }
}

/// Label first, switch on the trailing edge, as in System Settings and the Windows settings window.
/// Applied once on the shell: outside a grouped `Form`, macOS draws a plain `Toggle` as a leading
/// checkbox.
public struct SettingsSwitchStyle: ToggleStyle {
    public init() {}

    public func makeBody(configuration: Configuration) -> some View {
        SettingsSwitchRow(configuration: configuration)
    }
}

private struct SettingsSwitchRow: View {
    let configuration: ToggleStyleConfiguration
    @Environment(\.isEnabled) private var isEnabled

    var body: some View {
        HStack(spacing: 12) {
            configuration.label
                .opacity(isEnabled ? 1 : 0.45)
            Spacer(minLength: 12)
            Toggle(isOn: configuration.$isOn) {
                configuration.label
            }
            .labelsHidden()
            .toggleStyle(.switch)
            .controlSize(.small)
        }
    }
}

public struct SettingsShellView: View {
    @ObservedObject public var store: SettingsStore
    @State private var selectedTab: SettingsTab = .appearance
    @State private var hoveredTab: SettingsTab?
    @Environment(\.colorScheme) private var colorScheme

    public init(store: SettingsStore) {
        self.store = store
    }

    private func sidebarFill(for tab: SettingsTab) -> Color {
        if selectedTab == tab {
            return SettingsPalette.accent(for: colorScheme).opacity(colorScheme == .dark ? 0.16 : 0.10)
        }
        return hoveredTab == tab ? Color.primary.opacity(0.05) : Color.clear
    }

    private func applyNavigation(routeKey: String?) {
        guard let key = routeKey, let target = SettingsTab.from(routeKey: key) else { return }
        selectedTab = target
        NSApp.activate(ignoringOtherApps: true)
    }

    public var body: some View {
        HStack(spacing: 0) {
            // Left Sidebar (226pt recessed Paper & Ink / Linear Graphite rail)
            VStack(alignment: .leading, spacing: 0) {
                HStack(spacing: 10) {
                    RoundedRectangle(cornerRadius: 8)
                        .fill(SettingsPalette.accentFill(for: colorScheme))
                        .frame(width: 30, height: 30)
                        .overlay(Text("码").font(.system(size: 15, weight: .bold)).foregroundColor(.white))
                    VStack(alignment: .leading, spacing: 2) {
                        Text("码农输入法")
                            .font(.system(size: 14, weight: .semibold))
                            .foregroundColor(SettingsPalette.textPrimary(for: colorScheme))
                        HStack(spacing: 5) {
                            Circle()
                                .fill(store.serverOnline ? SettingsPalette.successText(for: colorScheme) : Color.orange)
                                .frame(width: 6, height: 6)
                            Text(store.serverOnline ? "服务在线" : "离线配置模式")
                                .font(.caption2)
                                .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
                        }
                    }
                }
                .padding(.horizontal, 14)
                .padding(.top, 16)
                .padding(.bottom, 14)

                ScrollView {
                    VStack(alignment: .leading, spacing: 14) {
                        ForEach(SettingsSectionGroup.allCases) { group in
                            VStack(alignment: .leading, spacing: 3) {
                                Text(group.rawValue)
                                    .font(.system(size: 11, weight: .medium))
                                    .foregroundColor(SettingsPalette.textMuted(for: colorScheme))
                                    .padding(.horizontal, 14)
                                    .padding(.bottom, 2)

                                ForEach(group.tabs) { tab in
                                    let isSelected = selectedTab == tab
                                    Button {
                                        selectedTab = tab
                                    } label: {
                                        HStack(spacing: 9) {
                                            RoundedRectangle(cornerRadius: 1.5)
                                                .fill(isSelected ? SettingsPalette.accent(for: colorScheme) : Color.clear)
                                                .frame(width: 3, height: 15)
                                            Image(systemName: tab.symbol)
                                                .font(.system(size: 13, weight: isSelected ? .semibold : .regular))
                                                .frame(width: 18)
                                            Text(tab.rawValue)
                                                .font(.system(size: 13, weight: isSelected ? .semibold : .regular))
                                            Spacer()
                                        }
                                        .padding(.leading, 6)
                                        .padding(.trailing, 10)
                                        .padding(.vertical, 8)
                                        .background(
                                            RoundedRectangle(cornerRadius: 8)
                                                .fill(sidebarFill(for: tab))
                                        )
                                        .contentShape(RoundedRectangle(cornerRadius: 8))
                                        .foregroundColor(
                                            isSelected
                                                ? SettingsPalette.accent(for: colorScheme)
                                                : SettingsPalette.textPrimary(for: colorScheme)
                                        )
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
                            }
                        }
                    }
                    .padding(.vertical, 4)
                }

                Spacer(minLength: 8)

                if !store.statusMessage.isEmpty {
                    let isSuccess = store.statusMessage == "已保存" || store.statusMessage == "操作已完成"
                    HStack(spacing: 6) {
                        Image(systemName: isSuccess ? "checkmark.circle.fill" : "info.circle")
                            .font(.caption)
                        Text(store.statusMessage)
                            .font(.caption)
                            .lineLimit(2)
                    }
                    .foregroundColor(isSuccess ? SettingsPalette.successText(for: colorScheme) : SettingsPalette.textMuted(for: colorScheme))
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(
                        RoundedRectangle(cornerRadius: 7)
                            .fill(isSuccess ? SettingsPalette.successBg(for: colorScheme) : SettingsPalette.cardBg(for: colorScheme))
                    )
                    .padding(.horizontal, 10)
                    .padding(.bottom, 12)
                }
            }
            .frame(width: 226)
            .background(SettingsPalette.sidebarBg(for: colorScheme))

            Rectangle()
                .fill(SettingsPalette.border(for: colorScheme))
                .frame(width: 1)

            // Main content workspace (60%+ Paper & Ink / Linear Graphite surface)
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    tabContent
                }
                .padding(24)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .background(SettingsPalette.surfaceBg(for: colorScheme))
        }
        .tint(SettingsPalette.accent(for: colorScheme))
        .toggleStyle(SettingsSwitchStyle())
        .onAppear {
            applyNavigation(routeKey: SettingsNavigation.consumePendingTab())
        }
        .onReceive(DistributedNotificationCenter.default().publisher(for: SettingsNavigation.openTabNotification)) { note in
            let fromInfo = note.userInfo?[SettingsNavigation.tabUserInfoKey] as? String
            let fromObj = note.object as? String
            let pending = SettingsNavigation.consumePendingTab()
            applyNavigation(routeKey: fromInfo ?? fromObj ?? pending)
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            applyNavigation(routeKey: SettingsNavigation.consumePendingTab())
        }
    }

    @ViewBuilder
    private var tabContent: some View {
        switch selectedTab {
        case .appearance: AppearanceTabView(store: store)
        case .general: GeneralTabView(store: store)
        case .toolbar: ToolbarTabView(store: store)
        case .phrases: PhrasesTabView(store: store)
        case .privacy: PrivacyTabView(store: store)
        case .syncAndBackup: SyncAndBackupTabView(store: store)
        }
    }
}
