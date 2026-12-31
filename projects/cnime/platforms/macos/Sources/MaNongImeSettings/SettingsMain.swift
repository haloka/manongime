import AppKit
import CnimeMacosFfi
import Combine
import Foundation
import MaNongImeShared
import SwiftUI

public struct SpeedPanelModel: Codable, Equatable {
    public var style: UInt8 = 0
    public var base: UInt8 = 0
    public var colors: [String] = []
    public init(style: UInt8 = 0, base: UInt8 = 0, colors: [String] = []) {
        self.style = style
        self.base = base
        self.colors = colors
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.style = try c.decodeIfPresent(UInt8.self, forKey: .style) ?? 0
        self.base = try c.decodeIfPresent(UInt8.self, forKey: .base) ?? 0
        self.colors = try c.decodeIfPresent([String].self, forKey: .colors) ?? []
    }

    /// Preset hex palettes matching `ime-ui-shared/src/speed_readout.rs` (`LIGHT_PRESETS` / `DARK_PRESETS`):
    /// 5 speed tiers (slowest first) + panel fill + panel border.
    public static func presetHexColors(base: UInt8, dark: Bool) -> [String] {
        let clamped = min(base, 3)
        let lightTiers = ["#0070C8", "#008858", "#B46600", "#C22480", "#D42232"]
        let neonTiers = ["#3AB8FF", "#22F5B0", "#FFC234", "#FF4FB2", "#FF3B4E"]
        if dark {
            switch clamped {
            case 0: return neonTiers + ["#1E1F21", "#1E1F21"]
            case 1: return neonTiers + ["#363636", "#484848"]
            case 2: return neonTiers + ["#262626", "#262626"]
            default: return neonTiers + ["#090C11", "#1B2129"]
            }
        } else {
            switch clamped {
            case 0: return lightTiers + ["#FFFFFF", "#FFFFFF"]
            case 1: return lightTiers + ["#F4F2EE", "#E2DED8"]
            case 2: return lightTiers + ["#FFFFFF", "#FFFFFF"]
            default: return neonTiers + ["#090C11", "#1B2129"]
            }
        }
    }

    public mutating func selectStyle(_ nextStyle: UInt8, dark: Bool) {
        style = min(nextStyle, 6)
        if style < 4 {
            base = style
        } else if style == 4 {
            base = min(base, 3)
            if colors.count != 7 {
                colors = Self.presetHexColors(base: base, dark: dark)
            }
        }
    }

    public mutating func resetCustomColors(dark: Bool) {
        base = min(base, 3)
        colors = Self.presetHexColors(base: base, dark: dark)
    }
}

public struct GeneralModel: Codable, Equatable {
    public var remember_app_mode: Bool = false
    public var shift_keys: UInt8 = 0
    public var page_keys: UInt8 = 0
    public var shift_raw: Bool = true
    public var correction: Bool = true
    public var fuzzy_initials: Bool = false
    public var fuzzy_finals: Bool = false
    public var enhanced_model: Bool = true
    public var next_word_prediction: Bool = true
    public var symbol_candidates: Bool = true
    public var slash_symbols: Bool = true
    public var classics_candidates: Bool = true
    public var reconvert_shortcut: Bool = true
    public init() {}

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.remember_app_mode = try c.decodeIfPresent(Bool.self, forKey: .remember_app_mode) ?? false
        self.shift_keys = try c.decodeIfPresent(UInt8.self, forKey: .shift_keys) ?? 0
        self.page_keys = try c.decodeIfPresent(UInt8.self, forKey: .page_keys) ?? 0
        self.shift_raw = try c.decodeIfPresent(Bool.self, forKey: .shift_raw) ?? true
        self.correction = try c.decodeIfPresent(Bool.self, forKey: .correction) ?? true
        self.fuzzy_initials = try c.decodeIfPresent(Bool.self, forKey: .fuzzy_initials) ?? false
        self.fuzzy_finals = try c.decodeIfPresent(Bool.self, forKey: .fuzzy_finals) ?? false
        self.enhanced_model = try c.decodeIfPresent(Bool.self, forKey: .enhanced_model) ?? true
        self.next_word_prediction = try c.decodeIfPresent(Bool.self, forKey: .next_word_prediction) ?? true
        self.symbol_candidates = try c.decodeIfPresent(Bool.self, forKey: .symbol_candidates) ?? true
        self.slash_symbols = try c.decodeIfPresent(Bool.self, forKey: .slash_symbols) ?? true
        self.classics_candidates = try c.decodeIfPresent(Bool.self, forKey: .classics_candidates) ?? true
        self.reconvert_shortcut = try c.decodeIfPresent(Bool.self, forKey: .reconvert_shortcut) ?? true
    }
}

public struct AppearanceModel: Codable, Equatable {
    public static let currentLayoutGeneration: UInt8 = 1

    public var theme: UInt8 = 0
    public var skin: UInt8 = 0
    public var orientation: UInt8 = 0
    public var ui_scale: UInt8 = 100
    public var high_dpi_ui_scale: UInt8 = 0
    public var font: String = FontCatalog.defaultFamily
    public var font_generation: UInt8 = 1
    public var layout_generation: UInt8 = 1
    public var candidate_size: UInt8 = 16
    public var preedit_size: UInt8 = 15
    public var header_height: UInt8 = 34
    public var row_height: UInt8 = 34
    public var page_size: UInt8 = 5
    public var diagnostics: Bool = false
    public var annotations: Bool = true
    public var classics_subtitle: Bool = true
    public var speed_light: SpeedPanelModel = SpeedPanelModel(style: 0, base: 0)
    public var speed_dark: SpeedPanelModel = SpeedPanelModel(style: 3, base: 3)
    public init() {}

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.theme = try c.decodeIfPresent(UInt8.self, forKey: .theme) ?? 0
        self.skin = try c.decodeIfPresent(UInt8.self, forKey: .skin) ?? 0
        self.orientation = try c.decodeIfPresent(UInt8.self, forKey: .orientation) ?? 0
        self.ui_scale = try c.decodeIfPresent(UInt8.self, forKey: .ui_scale) ?? 100
        self.high_dpi_ui_scale = try c.decodeIfPresent(UInt8.self, forKey: .high_dpi_ui_scale) ?? 0
        self.font = try c.decodeIfPresent(String.self, forKey: .font) ?? FontCatalog.defaultFamily
        self.font_generation = try c.decodeIfPresent(UInt8.self, forKey: .font_generation) ?? 1

        let decodedLayoutGen = try c.decodeIfPresent(UInt8.self, forKey: .layout_generation) ?? 0
        let rawCandidateSize = try c.decodeIfPresent(UInt8.self, forKey: .candidate_size) ?? 16
        let rawPreeditSize = try c.decodeIfPresent(UInt8.self, forKey: .preedit_size) ?? 15
        let rawHeaderHeight = try c.decodeIfPresent(UInt8.self, forKey: .header_height) ?? 34
        let rawRowHeight = try c.decodeIfPresent(UInt8.self, forKey: .row_height) ?? 34
        let migrateLayout = decodedLayoutGen == 0
            && rawCandidateSize == 18
            && rawPreeditSize == 20
            && rawHeaderHeight == 48
            && rawRowHeight == 38
        self.layout_generation = Self.currentLayoutGeneration
        self.candidate_size = migrateLayout ? 16 : rawCandidateSize
        self.preedit_size = migrateLayout ? 15 : rawPreeditSize
        self.header_height = migrateLayout ? 34 : rawHeaderHeight
        self.row_height = migrateLayout ? 34 : rawRowHeight

        self.page_size = try c.decodeIfPresent(UInt8.self, forKey: .page_size) ?? 5
        self.diagnostics = try c.decodeIfPresent(Bool.self, forKey: .diagnostics) ?? false
        self.annotations = try c.decodeIfPresent(Bool.self, forKey: .annotations) ?? true
        self.classics_subtitle = try c.decodeIfPresent(Bool.self, forKey: .classics_subtitle) ?? true
        self.speed_light = try c.decodeIfPresent(SpeedPanelModel.self, forKey: .speed_light) ?? SpeedPanelModel(style: 0, base: 0)
        self.speed_dark = try c.decodeIfPresent(SpeedPanelModel.self, forKey: .speed_dark) ?? SpeedPanelModel(style: 3, base: 3)
    }

    public mutating func setSkin(_ nextSkin: UInt8) {
        let old = self.skin
        if speed_light.style == Self.defaultSpeedStyle(skin: old, dark: false) {
            let ns = Self.defaultSpeedStyle(skin: nextSkin, dark: false)
            speed_light.style = ns
            if ns < 4 { speed_light.base = ns }
        }
        if speed_dark.style == Self.defaultSpeedStyle(skin: old, dark: true) {
            let ns = Self.defaultSpeedStyle(skin: nextSkin, dark: true)
            speed_dark.style = ns
            if ns < 4 { speed_dark.base = ns }
        }
        self.skin = nextSkin
    }

    private static func defaultSpeedStyle(skin: UInt8, dark: Bool) -> UInt8 {
        if skin == 2 || skin == 3 { return 5 } // SPEED_STYLE_SKIN
        return dark ? 3 : 0
    }
}

public struct ToolbarModel: Codable, Equatable {
    public var visible: Bool = true
    public var auto_hide: Bool = true
    public var remember_position: Bool = true
    public var collapsed: Bool = false
    public var position: [Int32]? = nil
    public var position_work_area: [Int32]? = nil
    public var position_dpi: UInt16? = nil
    public var speedometer: Bool = true
    public var punctuation: Bool = true
    public var mode_icon: Bool = true
    public var mode_text: Bool = false
    public var settings_button: Bool = false
    public init() {}

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.visible = try c.decodeIfPresent(Bool.self, forKey: .visible) ?? true
        self.auto_hide = try c.decodeIfPresent(Bool.self, forKey: .auto_hide) ?? true
        self.remember_position = try c.decodeIfPresent(Bool.self, forKey: .remember_position) ?? true
        self.collapsed = try c.decodeIfPresent(Bool.self, forKey: .collapsed) ?? false
        self.position = try c.decodeIfPresent([Int32].self, forKey: .position)
        self.position_work_area = try c.decodeIfPresent([Int32].self, forKey: .position_work_area)
        self.position_dpi = try c.decodeIfPresent(UInt16.self, forKey: .position_dpi)
        self.speedometer = try c.decodeIfPresent(Bool.self, forKey: .speedometer) ?? true
        self.punctuation = try c.decodeIfPresent(Bool.self, forKey: .punctuation) ?? true
        self.mode_icon = try c.decodeIfPresent(Bool.self, forKey: .mode_icon) ?? true
        self.mode_text = try c.decodeIfPresent(Bool.self, forKey: .mode_text) ?? false
        self.settings_button = try c.decodeIfPresent(Bool.self, forKey: .settings_button) ?? false
    }
}

public struct PrivacyModel: Codable, Equatable {
    public var learning: Bool = true
    public var observations: Bool = true
    public var observation_limit_mb: UInt16 = 100
    public var diagnostic_log: Bool = false
    public init() {}

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.learning = try c.decodeIfPresent(Bool.self, forKey: .learning) ?? true
        self.observations = try c.decodeIfPresent(Bool.self, forKey: .observations) ?? true
        self.observation_limit_mb = try c.decodeIfPresent(UInt16.self, forKey: .observation_limit_mb) ?? 100
        self.diagnostic_log = try c.decodeIfPresent(Bool.self, forKey: .diagnostic_log) ?? false
    }
}

public struct CollaborationModel: Codable, Equatable {
    public var listen: Bool = false
    public var clipboard_sync: Bool = false
    public var port_mapping: Bool = false
    public init() {}

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.listen = try c.decodeIfPresent(Bool.self, forKey: .listen) ?? false
        self.clipboard_sync = try c.decodeIfPresent(Bool.self, forKey: .clipboard_sync) ?? false
        self.port_mapping = try c.decodeIfPresent(Bool.self, forKey: .port_mapping) ?? false
    }
}

public struct PhraseModel: Codable, Equatable, Identifiable {
    public var id: String { "\(code)\u{0}\(text)" }
    public var code: String
    public var text: String
    public init(code: String, text: String) {
        self.code = code
        self.text = text
    }
}

public struct PreferencesModel: Codable, Equatable {
    public var general: GeneralModel = GeneralModel()
    public var appearance: AppearanceModel = AppearanceModel()
    public var toolbar: ToolbarModel = ToolbarModel()
    public var privacy: PrivacyModel = PrivacyModel()
    public var collaboration: CollaborationModel = CollaborationModel()
    public var phrases: [PhraseModel] = []
    public var app_modes: [String: Bool] = [:]
    public init() {}

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.general = try c.decodeIfPresent(GeneralModel.self, forKey: .general) ?? GeneralModel()
        self.appearance = try c.decodeIfPresent(AppearanceModel.self, forKey: .appearance) ?? AppearanceModel()
        self.toolbar = try c.decodeIfPresent(ToolbarModel.self, forKey: .toolbar) ?? ToolbarModel()
        self.privacy = try c.decodeIfPresent(PrivacyModel.self, forKey: .privacy) ?? PrivacyModel()
        self.collaboration = try c.decodeIfPresent(CollaborationModel.self, forKey: .collaboration) ?? CollaborationModel()
        self.phrases = try c.decodeIfPresent([PhraseModel].self, forKey: .phrases) ?? []
        self.app_modes = try c.decodeIfPresent([String: Bool].self, forKey: .app_modes) ?? [:]
    }
}

public struct ConfigurationModel: Codable, Equatable {
    public var schema_version: UInt16 = 1
    public var revision: UInt64 = 1
    public var chinese_mode: Bool = true
    public var full_width_punctuation: Bool = true
    public var shift_toggle: Bool = true
    public var traditional: Bool = false
    public var preferences: PreferencesModel = PreferencesModel()
    public init() {}

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.schema_version = try c.decodeIfPresent(UInt16.self, forKey: .schema_version) ?? 1
        self.revision = try c.decodeIfPresent(UInt64.self, forKey: .revision) ?? 1
        self.chinese_mode = try c.decodeIfPresent(Bool.self, forKey: .chinese_mode) ?? true
        self.full_width_punctuation = try c.decodeIfPresent(Bool.self, forKey: .full_width_punctuation) ?? true
        self.shift_toggle = try c.decodeIfPresent(Bool.self, forKey: .shift_toggle) ?? true
        self.traditional = try c.decodeIfPresent(Bool.self, forKey: .traditional) ?? false
        self.preferences = try c.decodeIfPresent(PreferencesModel.self, forKey: .preferences) ?? PreferencesModel()
    }
}

public struct PairedDeviceItem: Identifiable, Hashable, Sendable {
    public let id: String
    public let deviceName: String
    public let platform: String
    public let fingerprintShort: String
    public let protocolVersion: UInt16

    public init(
        id: String,
        deviceName: String,
        platform: String,
        fingerprintShort: String,
        protocolVersion: UInt16 = 2
    ) {
        self.id = id
        self.deviceName = deviceName
        self.platform = platform
        self.fingerprintShort = fingerprintShort
        self.protocolVersion = protocolVersion
    }
}

@MainActor
public final class SettingsStore: ObservableObject {
    @Published public var config = ConfigurationModel()
    @Published public var statusMessage: String = ""
    @Published public var speedLine: String = ""
    @Published public var speedCpm: UInt32 = 0
    @Published public var speedTodayUnits: UInt64 = 0
    @Published public var speedTodayActiveMs: UInt64 = 0
    @Published public var speedTodayBestCpm: UInt32 = 0
    @Published public var speedAllTimeBestCpm: UInt32 = 0
    @Published public var serverOnline: Bool = false
    @Published public var netProtocolVersion: UInt16 = localNetProtocolVersion()
    @Published public var p2pStatusLine: String = "未启用"
    @Published public var p2pDegraded: Bool = false
    @Published public var credentialsNeedsRepairing: Bool = false
    @Published public var credentialsLegacyVersion: UInt16? = nil
    @Published public var credentialsRepairMessage: String = ""
    @Published public var credentialsNeedsLocalUpgrade: Bool = false
    @Published public var credentialsFutureVersion: UInt16? = nil
    @Published public var credentialsUpgradeMessage: String = ""
    @Published public var pairedDevices: [PairedDeviceItem] = []
    @Published public var hubLinked: Bool = false
    @Published public var hubDeviceName: String = ""
    @Published public var hubBaseUrl: String = "https://imehub.socie.link"
    @Published public var hubDirSeq: UInt64 = 0
    @Published public var hubLastDirSyncUnix: Int64 = 0
    @Published public var hubTrustedCloudPeers: UInt64 = 0
    @Published public var hubOnlinePeers: UInt64 = 0
    @Published public var hubDirSyncInFlight: Bool = false
    @Published public var hubDirSyncSeq: UInt64 = 0
    @Published public var hubDirSyncLastOk: Bool? = nil
    @Published public var hubDirSyncLastError: String? = nil
    @Published public var hubDirSyncCooldownRemainingSecs: UInt64 = 0
    @Published public var pendingLuaFromDevice: String? = nil
    @Published public var pendingLuaScript: String? = nil
    @Published public var pendingLuaSha: String? = nil

    nonisolated public static func formatDirSyncTime(
        _ unixSecs: Int64,
        nowUnix: Int64 = Int64(Date().timeIntervalSince1970)
    ) -> String {
        guard unixSecs > 0 else { return "尚未同步" }
        let diff = max(0, nowUnix - unixSecs)
        if diff < 5 { return "刚刚" }
        if diff < 60 { return "\(diff) 秒前" }
        if diff < 3600 { return "\(diff / 60) 分钟前" }
        if diff < 86400 { return "\(diff / 3600) 小时前" }
        return "\(diff / 86400) 天前"
    }

    public let client = ControlClient()
    public let previewEngine: MacImeEngine?
    private var isHydrating = false
    private var lastSyncedConfig = ConfigurationModel()
    private var cancellables = Set<AnyCancellable>()

    public init() {
        self.previewEngine = try? MacImeEngine.newPreviewOnly()
        refreshAll()
        DistributedNotificationCenter.default()
            .publisher(for: ControlClient.hostConfigDidChangeNotification)
            .sink { [weak self] _ in
                Task { @MainActor [weak self] in
                    self?.refreshAll()
                }
            }
            .store(in: &cancellables)
        NotificationCenter.default
            .publisher(for: NSApplication.didBecomeActiveNotification)
            .sink { [weak self] _ in
                Task { @MainActor [weak self] in
                    self?.refreshAll()
                }
            }
            .store(in: &cancellables)
    }

    public func refreshAll() {
        do {
            let json = try client.getSnapshot()
            guard let data = json.data(using: .utf8),
                  let obj = try JSONSerialization.jsonObject(with: data) as? [String: Any] else {
                return
            }
            if let cfgObj = obj["config"],
               let cfgData = try? JSONSerialization.data(withJSONObject: cfgObj),
               let parsed = try? JSONDecoder().decode(ConfigurationModel.self, from: cfgData) {
                isHydrating = true
                self.lastSyncedConfig = parsed
                if self.config != parsed {
                    self.config = parsed
                }
                isHydrating = false
            }
            if let speed = obj["speed"] as? [String: Any] {
                self.speedLine = (speed["settings_line"] as? String) ?? ""
                self.speedCpm = (speed["cpm"] as? NSNumber)?.uint32Value ?? 0
                self.speedTodayUnits = (speed["today_units"] as? NSNumber)?.uint64Value ?? 0
                self.speedTodayActiveMs = (speed["today_active_ms"] as? NSNumber)?.uint64Value ?? 0
                self.speedTodayBestCpm = (speed["today_best_cpm"] as? NSNumber)?.uint32Value ?? 0
                self.speedAllTimeBestCpm = (speed["best_cpm"] as? NSNumber)?.uint32Value ?? 0
            }
            if let status = obj["status"] as? [String: Any] {
                self.serverOnline = (status["offline"] as? Bool) != true
            }
            if let p2p = obj["p2p"] as? [String: Any] {
                applyP2pObject(p2p)
            }
            statusMessage = ""
        } catch {
            statusMessage = error.localizedDescription
        }
    }

    public func saveConfig() {
        guard !isHydrating, config != lastSyncedConfig else { return }
        let expectedRev = lastSyncedConfig.revision
        do {
            var pending = config
            pending.preferences.appearance.layout_generation = AppearanceModel.currentLayoutGeneration
            pending.revision = max(pending.revision, lastSyncedConfig.revision) &+ 1
            let data = try JSONEncoder().encode(pending)
            guard let json = String(data: data, encoding: .utf8) else { return }
            if !serverOnline, let previewEngine {
                try previewEngine.updateConfigJson(json: json)
            }
            let savedJson = try client.saveConfigJson(json, expectedRevision: serverOnline ? expectedRev : nil)
            if let savedData = savedJson.data(using: .utf8),
               let savedCfg = try? JSONDecoder().decode(ConfigurationModel.self, from: savedData) {
                isHydrating = true
                config = savedCfg
                lastSyncedConfig = savedCfg
                isHydrating = false
            } else {
                isHydrating = true
                config = pending
                lastSyncedConfig = pending
                isHydrating = false
            }
            statusMessage = "已保存"
        } catch {
            let errMsg = error.localizedDescription
            if errMsg.contains("已被其他窗口更新") || errMsg.contains("期望版本") {
                refreshAll()
            }
            statusMessage = "保存失败：\(errMsg)"
        }
    }

    public func resetAppearanceToDefaults() {
        config.preferences.appearance = AppearanceModel()
        saveConfig()
    }

    public func resetGeneralToDefaults() {
        config.chinese_mode = true
        config.full_width_punctuation = true
        config.shift_toggle = true
        config.traditional = false
        config.preferences.general = GeneralModel()
        config.preferences.appearance.classics_subtitle = true
        saveConfig()
    }

    public func resetToolbarPosition() {
        config.preferences.toolbar.position = nil
        config.preferences.toolbar.position_work_area = nil
        config.preferences.toolbar.position_dpi = nil
        saveConfig()
    }

    public func resetAllToDefaults() {
        var fresh = ConfigurationModel()
        fresh.revision = config.revision
        fresh.preferences.phrases = config.preferences.phrases
        config = fresh
        saveConfig()
    }

    public func applyDataAction(_ action: [String: Any]) {
        do {
            _ = try client.applyDataAction(action)
            refreshAll()
            statusMessage = "操作已完成"
        } catch {
            statusMessage = "操作失败：\(error.localizedDescription)"
        }
    }

    public func refreshP2pState() {
        do {
            let json = try client.getP2pState()
            if let data = json.data(using: .utf8),
               let obj = try JSONSerialization.jsonObject(with: data) as? [String: Any] {
                applyP2pObject(obj)
            }
        } catch {
            p2pStatusLine = error.localizedDescription
        }
    }

    private func applyP2pObject(_ p2p: [String: Any]) {
        if let pv = (p2p["net_protocol_version"] as? NSNumber)?.uint16Value, pv > 0 {
            netProtocolVersion = pv
        } else {
            netProtocolVersion = localNetProtocolVersion()
        }
        let rawStatusLine = (p2p["status_line"] as? String) ?? ""
        p2pStatusLine = ProtocolVersionFormatting.formatNetworkError(
            rawStatusLine,
            localPv: netProtocolVersion
        )
        p2pDegraded = (p2p["degraded"] as? Bool) ?? false
        if let credStatus = p2p["credentials_status"] as? [String: Any] {
            let needsRepair = (credStatus["needs_repairing"] as? Bool) ?? false
            let needsUpgrade = (credStatus["needs_local_upgrade"] as? Bool) ?? false
            let foundVer = (credStatus["found_version"] as? NSNumber)?.uint16Value
            let msg = (credStatus["message"] as? String) ?? ""
            credentialsNeedsRepairing = needsRepair
            credentialsLegacyVersion = needsRepair ? foundVer : nil
            credentialsRepairMessage = needsRepair
                ? (msg.isEmpty ? "检测到旧版网络协议凭据，需要清理旧凭据后重新配对（v\(netProtocolVersion)）。" : msg)
                : ""
            credentialsNeedsLocalUpgrade = needsUpgrade
            credentialsFutureVersion = needsUpgrade ? foundVer : nil
            credentialsUpgradeMessage = needsUpgrade
                ? (msg.isEmpty ? "检测到更新版本的协同凭据，为避免数据丢失已阻止读取与清理，请升级本机 macOS 码农输入法。" : msg)
                : ""
        } else {
            credentialsNeedsRepairing = false
            credentialsLegacyVersion = nil
            credentialsRepairMessage = ""
            credentialsNeedsLocalUpgrade = false
            credentialsFutureVersion = nil
            credentialsUpgradeMessage = ""
        }
        if let devs = p2p["devices"] as? [[String: Any]] {
            pairedDevices = devs.compactMap { d in
                let id = (d["device_id_hex"] as? String) ?? ""
                guard !id.isEmpty else { return nil }
                let pv = (d["protocol_version"] as? NSNumber)?.uint16Value ?? netProtocolVersion
                return PairedDeviceItem(
                    id: id,
                    deviceName: (d["device_name"] as? String) ?? "",
                    platform: (d["platform"] as? String) ?? "",
                    fingerprintShort: (d["fingerprint_short"] as? String) ?? "",
                    protocolVersion: pv
                )
            }
        } else {
            pairedDevices = []
        }
        if let hub = p2p["hub"] as? [String: Any] {
            hubLinked = (hub["linked"] as? Bool) ?? false
            hubDeviceName = (hub["self_device_name"] as? String) ?? ""
            if let baseUrl = hub["hub_base_url"] as? String, !baseUrl.isEmpty {
                hubBaseUrl = baseUrl
            }
            hubDirSeq = (hub["dir_seq"] as? NSNumber)?.uint64Value ?? 0
            hubLastDirSyncUnix = (hub["last_dir_sync_unix"] as? NSNumber)?.int64Value ?? 0
            hubTrustedCloudPeers = (hub["trusted_cloud_peers"] as? NSNumber)?.uint64Value ?? 0
            hubOnlinePeers = (hub["online_peers"] as? NSNumber)?.uint64Value ?? 0
            hubDirSyncInFlight = (hub["dir_sync_in_flight"] as? Bool) ?? false
            hubDirSyncSeq = (hub["dir_sync_seq"] as? NSNumber)?.uint64Value ?? 0
            hubDirSyncLastOk = hub["dir_sync_last_ok"] as? Bool
            hubDirSyncLastError = hub["dir_sync_last_error"] as? String
            hubDirSyncCooldownRemainingSecs =
                (hub["dir_sync_cooldown_remaining_secs"] as? NSNumber)?.uint64Value ?? 0
            if let pending = hub["pending_lua"] as? [String: Any] {
                pendingLuaFromDevice = pending["from_device_name"] as? String
                pendingLuaScript = pending["script"] as? String
                pendingLuaSha = pending["sha384_hex"] as? String
            } else {
                pendingLuaFromDevice = nil
                pendingLuaScript = nil
                pendingLuaSha = nil
            }
        } else {
            hubLinked = false
            hubDeviceName = ""
            hubDirSeq = 0
            hubLastDirSyncUnix = 0
            hubTrustedCloudPeers = 0
            hubOnlinePeers = 0
            hubDirSyncInFlight = false
            hubDirSyncSeq = 0
            hubDirSyncLastOk = nil
            hubDirSyncLastError = nil
            hubDirSyncCooldownRemainingSecs = 0
            pendingLuaFromDevice = nil
            pendingLuaScript = nil
            pendingLuaSha = nil
        }
    }
}

@MainActor
@main
public struct MaNongImeSettingsMain: App {
    @StateObject private var store = SettingsStore()

    public init() {
        NSApplication.shared.setActivationPolicy(.regular)
    }

    public var body: some Scene {
        Window("码农输入法设置", id: "main") {
            SettingsShellView(store: store)
                .frame(minWidth: 820, minHeight: 600)
        }
        .defaultSize(width: 900, height: 680)
    }
}
