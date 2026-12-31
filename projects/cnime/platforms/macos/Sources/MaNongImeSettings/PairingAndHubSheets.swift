import AppKit
import CnimeMacosFfi
import Foundation
import MaNongImeShared
import SwiftUI

public struct PairingQrInspectionOutcome: Equatable, Sendable {
    public let isCompatible: Bool
    public let title: String
    public let message: String
    public let status: MacPairingQrVersionStatus

    public init(
        isCompatible: Bool,
        title: String,
        message: String,
        status: MacPairingQrVersionStatus
    ) {
        self.isCompatible = isCompatible
        self.title = title
        self.message = message
        self.status = status
    }
}

public enum ProtocolVersionFormatting {
    /// Zero-packet pre-pairing QR/URI check via UniFFI `inspectPairingQrVersion(uri:)`.
    public static func inspectPairingUri(_ rawUri: String) -> PairingQrInspectionOutcome {
        let trimmed = rawUri.trimmingCharacters(in: .whitespacesAndNewlines)
        let status = inspectPairingQrVersion(uri: trimmed)
        let localPv = localNetProtocolVersion()
        switch status {
        case .compatibleV2:
            return PairingQrInspectionOutcome(
                isCompatible: true,
                title: "配对协议兼容（v\(localPv)）",
                message: "已通过零发包前置校验：该配对二维码/链接与本端网络协议 v\(localPv) 完全兼容，可安全配对。",
                status: status
            )
        case .remoteTooOld(let lp, let rp):
            let remoteLabel = rp.map { "v\($0)" } ?? "v1"
            return PairingQrInspectionOutcome(
                isCompatible: false,
                title: "对端协议版本过旧，需要升级对端",
                message: "本端网络协议为 v\(lp)，对端配对链接为旧版 \(remoteLabel)。已零发包拦截，请先将对端码农输入法升级至最新版本（v\(lp)）后重新生成配对二维码。",
                status: status
            )
        case .localTooOld(let lp, let rp):
            return PairingQrInspectionOutcome(
                isCompatible: false,
                title: "本端协议版本过旧，需要升级本机",
                message: "本端 macOS 码农输入法网络协议为 v\(lp)，对端要求更新的 v\(rp) 协议。已零发包拦截，请先升级本机 macOS 码农输入法后再配对。",
                status: status
            )
        case .malformed:
            return PairingQrInspectionOutcome(
                isCompatible: false,
                title: "配对链接格式无效",
                message: "零发包前置校验未通过（未发送任何网络数据包）：配对二维码或链接格式无效，请重新扫描或复制完整的配对链接。",
                status: status
            )
        }
    }

    /// Translates Cloud Hub HTTP 426 / 429 / 503, WS Close 4004 / 4008 / 4009, and Clean-Slate v2
    /// legacy credential rejection errors into clear, actionable Chinese diagnostics.
    public static func formatNetworkError(
        _ raw: String,
        localPv: UInt16 = localNetProtocolVersion()
    ) -> String {
        let lower = raw.lowercased()
        if lower.contains("protocol_version_mismatch")
            || lower.contains("closed (4004)")
            || lower.contains("ws 4004")
            || lower.contains("code=4004")
            || ((lower.contains("http 426") || lower.contains("rejected: 426"))
                && !lower.contains("upgrade_required"))
        {
            return "网络协议版本不兼容（本端 v\(localPv)，云端返回 HTTP 426 / WS 4004）：已暂停对该节点的自动重连，请将码农输入法升级至最新版本后重试。"
        }
        if lower.contains("daily_quota_exceeded")
            || lower.contains("closed (4008)")
            || lower.contains("ws 4008")
            || lower.contains("code=4008")
            || lower.contains("http 429")
            || lower.contains("rejected: 429")
        {
            return "今日云端中继流量已达单账号上限（HTTP 429 / WS 4008）：已按服务端提示暂停中继重试，次日 UTC 0 点自动恢复（局域网直连不受影响）。"
        }
        if lower.contains("monthly_fuse_tripped")
            || lower.contains("quota_table_full")
            || lower.contains("closed (4009)")
            || lower.contains("ws 4009")
            || lower.contains("code=4009")
            || lower.contains("http 503")
            || lower.contains("rejected: 503")
        {
            return "云端中继节点当前已触发流量保护熔断或服务繁忙（HTTP 503 / WS 4009）：已暂停中继重试，局域网直连与打洞不受影响。"
        }
        if lower.contains("local upgrade required")
            || raw.contains("更新版本的网络协议凭据")
            || raw.contains("更新版本的已配对设备凭据")
        {
            return "检测到更新版本的协同凭据：当前本机仅支持 v\(localPv) 协议。为避免数据丢失已阻止读取与清理，请升级本机 macOS 码农输入法。"
        }
        if lower.contains("re-pairing required")
            || raw.contains("旧版网络协议凭据")
            || lower.contains("unsupported credentials version")
            || lower.contains("unsupported trusted peer protocol_version")
        {
            return "检测到旧版 v1 协同凭据：当前版本仅支持纯血 v\(localPv) 协议，请先点击「清理旧凭据并重新配对」后重新扫码或登录 imehub。"
        }
        return raw
    }
}

public struct PairingQrSheet: View {
    @ObservedObject public var store: SettingsStore
    @Binding public var isPresented: Bool

    @State private var qrImage: NSImage?
    @State private var pairingUri: String = ""
    @State private var listenAddr: String = ""
    @State private var qrProtocolVersion: UInt16 = localNetProtocolVersion()
    @State private var versionAlertOutcome: PairingQrInspectionOutcome?
    @State private var showVersionAlert: Bool = false
    @State private var sasCode: String?
    @State private var sasDeviceName: String = ""
    @State private var sasRequestId: UInt64 = 0
    @State private var phaseLabel: String = "正在启动配对窗口..."
    @State private var pollTask: Task<Void, Never>?
    @State private var actionTask: Task<Void, Never>?
    @State private var didComplete: Bool = false
    @State private var isResponding: Bool = false

    public init(store: SettingsStore, isPresented: Binding<Bool>) {
        self._store = ObservedObject(wrappedValue: store)
        self._isPresented = isPresented
    }

    public var body: some View {
        VStack(spacing: 14) {
            HStack(spacing: 8) {
                Text("配对手机客户端")
                    .font(.headline)
                Text("协议 v\(qrProtocolVersion)")
                    .font(.system(size: 11, weight: .semibold, design: .monospaced))
                    .foregroundColor(.accentColor)
                    .padding(.horizontal, 7)
                    .padding(.vertical, 2)
                    .background(Capsule().fill(Color.accentColor.opacity(0.14)))
            }

            if let code = sasCode {
                VStack(spacing: 10) {
                    Text("请核对手机端显示的 6 位安全确认码：")
                        .font(.callout)
                    Text(code)
                        .font(.system(size: 28, weight: .bold, design: .monospaced))
                        .padding(10)
                        .background(Color.accentColor.opacity(0.1))
                        .cornerRadius(8)
                    Text("设备：\(sasDeviceName)")
                        .foregroundColor(.secondary)
                    HStack(spacing: 12) {
                        Button("拒绝", role: .destructive) {
                            respondToSas(accept: false)
                        }
                        .disabled(isResponding)
                        Button("确认信任此手机") {
                            respondToSas(accept: true)
                        }
                        .buttonStyle(.borderedProminent)
                        .disabled(isResponding)
                    }
                }
            } else {
                if let img = qrImage {
                    Image(nsImage: img)
                        .interpolation(.none)
                        .resizable()
                        .frame(width: 210, height: 210)
                        .cornerRadius(8)
                } else {
                    ProgressView()
                        .frame(width: 210, height: 210)
                }
                Text(phaseLabel)
                    .font(.callout)
                    .foregroundColor(.secondary)
                if !listenAddr.isEmpty {
                    Text("地址：\(listenAddr)")
                        .font(.caption)
                        .foregroundColor(.secondary)
                }
            }

            Button("关闭") {
                closeAndStop()
            }
        }
        .padding(22)
        .frame(width: 360)
        .alert(
            versionAlertOutcome?.title ?? "配对协议校验提示",
            isPresented: $showVersionAlert
        ) {
            Button("知道了", role: .cancel) {}
        } message: {
            Text(versionAlertOutcome?.message ?? "")
        }
        .onAppear { startPairing() }
        .onDisappear {
            stopPolling()
            if !didComplete {
                let client = store.client
                Task.detached(priority: .utility) {
                    _ = try? client.p2pAction(["action": "cancel_pairing"])
                }
            }
            pairingUri = ""
            qrImage = nil
            qrProtocolVersion = localNetProtocolVersion()
            versionAlertOutcome = nil
            showVersionAlert = false
            sasCode = nil
            sasDeviceName = ""
            sasRequestId = 0
            isResponding = false
        }
    }

    @MainActor
    private func startPairing() {
        stopPolling()
        didComplete = false
        let client = store.client
        pollTask = Task { @MainActor in
            let (reply, errMsg): (String?, String?) = await Task.detached(priority: .userInitiated) {
                do {
                    let res = try client.p2pAction(["action": "start_pairing", "ttl_secs": 120, "module_px": 6])
                    return (res, nil)
                } catch {
                    return (nil, error.localizedDescription)
                }
            }.value
            guard !Task.isCancelled else { return }
            if let errMsg {
                phaseLabel = ProtocolVersionFormatting.formatNetworkError(
                    errMsg,
                    localPv: store.netProtocolVersion
                )
                return
            }
            guard let reply,
                  let data = reply.data(using: .utf8),
                  let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
                phaseLabel = "生成二维码失败"
                return
            }
            pairingUri = (obj["uri"] as? String) ?? ""
            listenAddr = (obj["listen_addr"] as? String) ?? ""
            qrProtocolVersion = (obj["protocol_version"] as? NSNumber)?.uint16Value ?? localNetProtocolVersion()
            let precheck = ProtocolVersionFormatting.inspectPairingUri(pairingUri)
            if !precheck.isCompatible {
                versionAlertOutcome = precheck
                showVersionAlert = true
                phaseLabel = precheck.message
                return
            }
            if let b64 = obj["rgba_b64"] as? String,
               let raw = Data(base64Encoded: b64),
               let w = (obj["width"] as? NSNumber)?.uint32Value,
               let h = (obj["height"] as? NSNumber)?.uint32Value,
               let cg = RgbaImageHelper.cgImage(width: w, height: h, rgba: raw) {
                qrImage = NSImage(cgImage: cg, size: NSSize(width: Int(w), height: Int(h)))
            }
            phaseLabel = "请使用手机端扫码（协议 v\(qrProtocolVersion)），有效期 120 秒"

            while !Task.isCancelled && !didComplete {
                try? await Task.sleep(nanoseconds: 600_000_000)
                guard !Task.isCancelled && !didComplete else { break }
                let pollReply: String? = await Task.detached(priority: .utility) {
                    try? client.p2pAction(["action": "poll_pairing"])
                }.value
                guard !Task.isCancelled else { break }
                if let pollReply {
                    handlePairingPollReply(pollReply)
                }
            }
        }
    }

    @MainActor
    private func respondToSas(accept: Bool) {
        guard !isResponding else { return }
        actionTask?.cancel()
        isResponding = true
        let client = store.client
        let requestId = sasRequestId
        actionTask = Task { @MainActor in
            let errMsg: String? = await Task.detached(priority: .userInitiated) {
                do {
                    _ = try client.p2pAction([
                        "action": "respond_pairing",
                        "request_id": NSNumber(value: requestId),
                        "accept": accept,
                    ])
                    return nil
                } catch {
                    return error.localizedDescription
                }
            }.value
            guard !Task.isCancelled else {
                isResponding = false
                return
            }
            isResponding = false
            if let errMsg {
                sasCode = nil
                let friendly = ProtocolVersionFormatting.formatNetworkError(
                    errMsg,
                    localPv: store.netProtocolVersion
                )
                phaseLabel = (accept ? "确认失败：" : "操作失败：") + friendly
                return
            }
            if accept {
                sasCode = nil
                phaseLabel = "正在完成配对确认..."
                let pollReply: String? = await Task.detached(priority: .userInitiated) {
                    try? client.p2pAction(["action": "poll_pairing"])
                }.value
                guard !Task.isCancelled else { return }
                if let pollReply {
                    handlePairingPollReply(pollReply)
                }
            } else {
                didComplete = true
                closeAndStop()
            }
        }
    }

    @MainActor
    private func handlePairingPollReply(_ reply: String) {
        guard let data = reply.data(using: .utf8),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let state = obj["state"] as? String else {
            return
        }
        switch state {
        case "confirm_sas":
            sasRequestId = (obj["request_id"] as? NSNumber)?.uint64Value ?? 0
            sasDeviceName = (obj["device_name"] as? String) ?? "手机"
            sasCode = obj["sas_code"] as? String
        case "completed":
            didComplete = true
            sasCode = nil
            phaseLabel = "已成功配对 \(obj["device_name"] as? String ?? "")"
            store.refreshP2pState()
            stopPolling()
        case "burned":
            didComplete = true
            sasCode = nil
            let rawReason = (obj["reason"] as? String) ?? "配对窗口已关闭"
            phaseLabel = ProtocolVersionFormatting.formatNetworkError(
                rawReason,
                localPv: store.netProtocolVersion
            )
            stopPolling()
        default:
            break
        }
    }

    @MainActor
    private func stopPolling() {
        pollTask?.cancel()
        pollTask = nil
        actionTask?.cancel()
        actionTask = nil
    }

    @MainActor
    private func closeAndStop() {
        stopPolling()
        if !didComplete {
            didComplete = true
            let client = store.client
            Task.detached(priority: .utility) {
                _ = try? client.p2pAction(["action": "cancel_pairing"])
            }
        }
        isPresented = false
    }
}

public struct PairingUriCheckSheet: View {
    @Binding public var isPresented: Bool
    @State private var uriInput: String = ""
    @State private var lastOutcome: PairingQrInspectionOutcome?
    @State private var showAlert: Bool = false

    private let localPv: UInt16 = localNetProtocolVersion()

    public init(isPresented: Binding<Bool>) {
        self._isPresented = isPresented
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack(spacing: 8) {
                Text("校验配对链接（零发包）")
                    .font(.headline)
                Text("本端协议 v\(localPv)")
                    .font(.system(size: 11, weight: .semibold, design: .monospaced))
                    .foregroundColor(.accentColor)
                    .padding(.horizontal, 7)
                    .padding(.vertical, 2)
                    .background(Capsule().fill(Color.accentColor.opacity(0.14)))
            }

            Text("粘贴配对二维码内容（cnime://pair?...），将在不发送任何网络数据包的前提下校验双方网络协议版本是否兼容，并明确提示需要升级的一端。")
                .font(.callout)
                .foregroundColor(.secondary)

            TextField("cnime://pair?v=3&pv=2&...", text: $uriInput)
                .textFieldStyle(.roundedBorder)
                .font(.system(size: 12, design: .monospaced))

            if let outcome = lastOutcome {
                HStack(alignment: .top, spacing: 8) {
                    Image(systemName: outcome.isCompatible ? "checkmark.circle.fill" : "exclamationmark.triangle.fill")
                        .foregroundColor(outcome.isCompatible ? .green : .orange)
                    VStack(alignment: .leading, spacing: 4) {
                        Text(outcome.title)
                            .font(.callout.weight(.semibold))
                        Text(outcome.message)
                            .font(.caption)
                            .foregroundColor(.secondary)
                            .textSelection(.enabled)
                    }
                }
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background((outcome.isCompatible ? Color.green : Color.orange).opacity(0.12))
                .cornerRadius(8)
            }

            HStack(spacing: 10) {
                Button("从剪贴板粘贴") {
                    if let text = NSPasteboard.general.string(forType: .string) {
                        uriInput = text.trimmingCharacters(in: .whitespacesAndNewlines)
                        runPrecheck()
                    }
                }
                Button("零发包校验") {
                    runPrecheck()
                }
                .buttonStyle(.borderedProminent)
                .disabled(uriInput.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                Spacer()
                Button("关闭") {
                    isPresented = false
                }
            }
        }
        .padding(22)
        .frame(width: 460)
        .alert(lastOutcome?.title ?? "协议校验结果", isPresented: $showAlert) {
            Button("知道了", role: .cancel) {}
        } message: {
            Text(lastOutcome?.message ?? "")
        }
        .onDisappear {
            uriInput = ""
            lastOutcome = nil
            showAlert = false
        }
    }

    @MainActor
    private func runPrecheck() {
        let outcome = ProtocolVersionFormatting.inspectPairingUri(uriInput)
        lastOutcome = outcome
        showAlert = true
    }
}

public struct HubAccountSheet: View {
    @ObservedObject public var store: SettingsStore
    @Binding public var isPresented: Bool
    @State private var statusText: String = ""
    @State private var userCode: String = ""
    @State private var verifyUrl: String = ""
    @State private var didOpenBrowser: Bool = false
    @State private var pollTask: Task<Void, Never>?
    @State private var actionTask: Task<Void, Never>?
    @State private var isBusy: Bool = false

    public init(store: SettingsStore, isPresented: Binding<Bool>) {
        self._store = ObservedObject(wrappedValue: store)
        self._isPresented = isPresented
    }

    /// Re-verifies that `verify_url` is strictly same-origin with `hub_base_url`, uses `https://`
    /// (or loopback `http://` only when `hub_base_url` is loopback), contains no userinfo (`@`),
    /// and carries a clean path starting with `/`.
    public static func validatedSameOriginVerifyURL(
        _ rawVerifyUrl: String,
        hubBaseUrl rawHubBaseUrl: String
    ) -> URL? {
        let verifyStr = rawVerifyUrl.trimmingCharacters(in: .whitespacesAndNewlines)
        let baseStr = rawHubBaseUrl.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !verifyStr.isEmpty, verifyStr.count <= 2048, !baseStr.isEmpty else {
            return nil
        }
        let invalidChars = CharacterSet.whitespacesAndNewlines.union(.controlCharacters)
        guard verifyStr.rangeOfCharacter(from: invalidChars) == nil,
              baseStr.rangeOfCharacter(from: invalidChars) == nil,
              !verifyStr.contains("\\"),
              !baseStr.contains("\\") else {
            return nil
        }
        guard let verifyComps = URLComponents(string: verifyStr),
              let baseComps = URLComponents(string: baseStr),
              let verifyScheme = verifyComps.scheme?.lowercased(),
              let baseScheme = baseComps.scheme?.lowercased(),
              let verifyHost = verifyComps.host?.lowercased(), !verifyHost.isEmpty,
              let baseHost = baseComps.host?.lowercased(), !baseHost.isEmpty else {
            return nil
        }
        guard verifyComps.user == nil, verifyComps.password == nil,
              baseComps.user == nil, baseComps.password == nil,
              verifyComps.percentEncodedUser == nil, verifyComps.percentEncodedPassword == nil,
              baseComps.percentEncodedUser == nil, baseComps.percentEncodedPassword == nil else {
            return nil
        }
        let verifyAuthority: Substring = {
            guard let range = verifyStr.range(of: "://") else { return "" }
            let after = verifyStr[range.upperBound...]
            let end = after.firstIndex(where: { $0 == "/" || $0 == "?" || $0 == "#" }) ?? after.endIndex
            return after[..<end]
        }()
        let baseAuthority: Substring = {
            guard let range = baseStr.range(of: "://") else { return "" }
            let after = baseStr[range.upperBound...]
            let end = after.firstIndex(where: { $0 == "/" || $0 == "?" || $0 == "#" }) ?? after.endIndex
            return after[..<end]
        }()
        guard !verifyAuthority.isEmpty,
              !verifyAuthority.contains("@"),
              !baseAuthority.isEmpty,
              !baseAuthority.contains("@") else {
            return nil
        }
        let isLoopbackHost: (String) -> Bool = { host in
            host == "127.0.0.1" || host == "localhost" || host == "::1" || host == "[::1]"
        }
        let schemeAllowed = verifyScheme == "https"
            || (verifyScheme == "http" && baseScheme == "http" && isLoopbackHost(verifyHost) && isLoopbackHost(baseHost))
        guard schemeAllowed, verifyScheme == baseScheme else {
            return nil
        }
        let defaultPort: (String) -> Int = { scheme in scheme == "https" ? 443 : 80 }
        let verifyPort = verifyComps.port ?? defaultPort(verifyScheme)
        let basePort = baseComps.port ?? defaultPort(baseScheme)
        guard verifyHost == baseHost, verifyPort == basePort else {
            return nil
        }
        guard verifyComps.path.hasPrefix("/"), !verifyComps.path.hasPrefix("//") else {
            return nil
        }
        return verifyComps.url
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack(spacing: 8) {
                Text("imehub 账号互联")
                    .font(.headline)
                Text("协议 v\(store.netProtocolVersion)")
                    .font(.system(size: 11, weight: .semibold, design: .monospaced))
                    .foregroundColor(.accentColor)
                    .padding(.horizontal, 7)
                    .padding(.vertical, 2)
                    .background(Capsule().fill(Color.accentColor.opacity(0.14)))
            }
            Text(store.hubLinked ? "当前设备 (\(store.hubDeviceName)) 已绑定 imehub。解绑云账号仅退出跨网协同，保留已扫码建立的局域网本地配对。" : "通过 Google 账号安全登录 imehub.socie.link，用于跨网络与已配对设备加密穿透和词频同步。")
                .font(.callout)
                .foregroundColor(.secondary)

            if store.hubLinked {
                VStack(alignment: .leading, spacing: 4) {
                    Text("目录版本：dir_seq=\(store.hubDirSeq)")
                        .font(.system(size: 12, design: .monospaced))
                    Text(
                        "最近同步：\(store.hubDirSyncInFlight ? "同步中…" : SettingsStore.formatDirSyncTime(store.hubLastDirSyncUnix))"
                    )
                    .font(.caption)
                    .foregroundColor(.secondary)
                    Text("已信任云端设备：\(store.hubTrustedCloudPeers) 台 · 在线 \(store.hubOnlinePeers) 台")
                        .font(.caption)
                        .foregroundColor(.secondary)
                }
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Color.accentColor.opacity(0.06))
                .cornerRadius(6)
            }

            if store.credentialsNeedsLocalUpgrade {
                Text(store.credentialsUpgradeMessage)
                    .font(.caption)
                    .foregroundColor(.orange)
            } else if store.credentialsNeedsRepairing {
                Text(store.credentialsRepairMessage)
                    .font(.caption)
                    .foregroundColor(.orange)
            } else if !store.hubLinked && !store.config.preferences.collaboration.listen {
                Text("请先开启「允许已配对的手机连接」（局域网协同监听），再发起 imehub 登录。")
                    .font(.caption)
                    .foregroundColor(.orange)
            }

            if !userCode.isEmpty {
                VStack(alignment: .leading, spacing: 6) {
                    Text("请在浏览器中核对授权确认码：")
                        .font(.callout)
                    Text(userCode)
                        .font(.system(size: 22, weight: .bold, design: .monospaced))
                        .textSelection(.enabled)
                    if !verifyUrl.isEmpty {
                        Text(verifyUrl)
                            .font(.caption)
                            .foregroundColor(.secondary)
                            .textSelection(.enabled)
                    }
                }
                .padding(10)
                .background(Color.accentColor.opacity(0.08))
                .cornerRadius(6)
            }

            if !statusText.isEmpty {
                Text(statusText)
                    .font(.caption)
                    .foregroundColor(.secondary)
                    .textSelection(.enabled)
            }

            HStack {
                if store.hubLinked {
                    Button(
                        store.hubDirSyncInFlight
                            ? "同步中…"
                            : (store.hubDirSyncCooldownRemainingSecs > 0
                                ? "冷却 \(store.hubDirSyncCooldownRemainingSecs)s"
                                : "同步云端设备")
                    ) {
                        refreshHubDirectoryAsync()
                    }
                    .buttonStyle(.borderedProminent)
                    .disabled(
                        isBusy
                            || store.p2pDegraded
                            || store.hubDirSyncInFlight
                            || store.hubDirSyncCooldownRemainingSecs > 0
                    )

                    Button("解绑云账号", role: .destructive) {
                        unlinkHubAsync()
                    }
                    .disabled(isBusy)
                } else {
                    Button("发起浏览器登录") {
                        startHubLogin()
                    }
                    .buttonStyle(.borderedProminent)
                    .disabled(
                        isBusy
                            || store.p2pDegraded
                            || store.credentialsNeedsRepairing
                            || store.credentialsNeedsLocalUpgrade
                            || !store.config.preferences.collaboration.listen
                    )
                    Button("检查登录状态") {
                        pollHubOnceAsync()
                    }
                    .disabled(
                        isBusy
                            || store.p2pDegraded
                            || store.credentialsNeedsRepairing
                            || store.credentialsNeedsLocalUpgrade
                    )
                }
                Spacer()
                Button("关闭") {
                    cancelAllTasks()
                    isPresented = false
                }
            }
        }
        .padding(22)
        .frame(width: 460)
        .task {
            store.refreshP2pState()
            while !Task.isCancelled {
                let intervalNs: UInt64 = store.hubLinked
                    ? 1_000_000_000
                    : 5_000_000_000
                try? await Task.sleep(nanoseconds: intervalNs)
                guard !Task.isCancelled else { break }
                if store.hubLinked && !isBusy {
                    store.refreshP2pState()
                }
            }
        }
        .onDisappear {
            cancelAllTasks()
            userCode = ""
            verifyUrl = ""
            didOpenBrowser = false
            isBusy = false
        }
    }

    @MainActor
    private func refreshHubDirectoryAsync() {
        guard !isBusy else { return }
        actionTask?.cancel()
        isBusy = true
        statusText = "正在发起云端设备目录同步..."
        let client = store.client
        let fallbackPrevSeq = store.hubDirSyncSeq
        actionTask = Task { @MainActor in
            let (reply, errMsg): (String?, String?) = await Task.detached(priority: .userInitiated) {
                do {
                    return (try client.p2pAction(["action": "refresh_hub_directory"]), nil)
                } catch {
                    return (nil, error.localizedDescription)
                }
            }.value
            guard !Task.isCancelled else {
                isBusy = false
                return
            }
            if let errMsg {
                isBusy = false
                statusText = "目录同步失败：\(ProtocolVersionFormatting.formatNetworkError(errMsg, localPv: store.netProtocolVersion))"
                return
            }
            guard let reply,
                  let data = reply.data(using: .utf8),
                  let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                  let status = obj["status"] as? String else {
                isBusy = false
                statusText = "目录同步返回异常，请稍后重试。"
                return
            }
            switch status {
            case "triggered", "in_progress":
                let prevSeq = (obj["prev_sync_seq"] as? NSNumber)?.uint64Value ?? fallbackPrevSeq
                statusText = "正在拉取最新云端设备目录..."
                var completed = false
                for _ in 0..<24 {
                    try? await Task.sleep(nanoseconds: 500_000_000)
                    guard !Task.isCancelled else { break }
                    store.refreshP2pState()
                    if store.hubDirSyncSeq != prevSeq && !store.hubDirSyncInFlight {
                        completed = true
                        if store.hubDirSyncLastOk == true {
                            statusText = "目录同步成功：dir_seq=\(store.hubDirSeq)，已信任云端设备 \(store.hubTrustedCloudPeers) 台。"
                        } else {
                            let rawErr = store.hubDirSyncLastError ?? "网络或服务端暂不可用"
                            statusText = "目录同步失败：\(ProtocolVersionFormatting.formatNetworkError(rawErr, localPv: store.netProtocolVersion))"
                        }
                        break
                    }
                }
                if !completed && !Task.isCancelled {
                    store.refreshP2pState()
                    statusText = "目录同步仍在后台进行，状态将自动刷新，也可稍后在协同设置页查看结果。"
                }
            case "cooldown":
                let rem = max(1, (obj["retry_after_secs"] as? NSNumber)?.uint64Value ?? 15)
                statusText = "同步冷却中，请 \(rem) 秒后再试。"
                store.refreshP2pState()
            case "not_linked":
                statusText = "尚未绑定 imehub 账号，请先完成绑定。"
                store.refreshP2pState()
            case "not_running":
                statusText = "请先开启「允许已配对的手机连接」以启动跨端协同服务。"
                store.refreshP2pState()
            default:
                statusText = "无法触发目录同步（\(status)）。"
                store.refreshP2pState()
            }
            isBusy = false
        }
    }

    @MainActor
    private func unlinkHubAsync() {
        guard !isBusy else { return }
        actionTask?.cancel()
        isBusy = true
        let client = store.client
        actionTask = Task { @MainActor in
            let errMsg: String? = await Task.detached(priority: .userInitiated) {
                do {
                    _ = try client.p2pAction(["action": "unlink_hub"])
                    return nil
                } catch {
                    return error.localizedDescription
                }
            }.value
            guard !Task.isCancelled else {
                isBusy = false
                return
            }
            isBusy = false
            if let errMsg {
                statusText = "退出绑定失败：\(ProtocolVersionFormatting.formatNetworkError(errMsg, localPv: store.netProtocolVersion))"
            } else {
                store.refreshP2pState()
                cancelAllTasks()
                isPresented = false
            }
        }
    }

    @MainActor
    private func startHubLogin() {
        guard !store.p2pDegraded else {
            statusText = "系统钥匙串不可用（安全降级模式），已禁用 imehub 登录。"
            return
        }
        guard !store.credentialsNeedsLocalUpgrade else {
            statusText = store.credentialsUpgradeMessage
            return
        }
        guard !store.credentialsNeedsRepairing else {
            statusText = store.credentialsRepairMessage
            return
        }
        guard store.config.preferences.collaboration.listen else {
            statusText = "请先开启「允许已配对的手机连接」（局域网协同监听）后再登录 imehub。"
            return
        }
        stopHubPolling()
        didOpenBrowser = false
        userCode = ""
        verifyUrl = ""
        statusText = "正在向 imehub 请求设备登录码..."
        let client = store.client
        pollTask = Task { @MainActor in
            let startErr: String? = await Task.detached(priority: .userInitiated) {
                do {
                    _ = try client.p2pAction(["action": "start_hub_link"])
                    return nil
                } catch {
                    return error.localizedDescription
                }
            }.value
            guard !Task.isCancelled else { return }
            if let startErr {
                statusText = ProtocolVersionFormatting.formatNetworkError(
                    startErr,
                    localPv: store.netProtocolVersion
                )
                return
            }
            while !Task.isCancelled {
                let (reply, errMsg): (String?, String?) = await Task.detached(priority: .utility) {
                    do {
                        return (try client.p2pAction(["action": "poll_hub_link"]), nil)
                    } catch {
                        return (nil, error.localizedDescription)
                    }
                }.value
                guard !Task.isCancelled else { break }
                if let errMsg {
                    statusText = ProtocolVersionFormatting.formatNetworkError(
                        errMsg,
                        localPv: store.netProtocolVersion
                    )
                    break
                }
                if let reply {
                    let shouldContinue = handleHubPollReply(reply)
                    if !shouldContinue {
                        break
                    }
                }
                try? await Task.sleep(nanoseconds: 1_000_000_000)
            }
        }
    }

    @MainActor
    private func pollHubOnceAsync() {
        actionTask?.cancel()
        let client = store.client
        actionTask = Task { @MainActor in
            let (reply, errMsg): (String?, String?) = await Task.detached(priority: .userInitiated) {
                do {
                    return (try client.p2pAction(["action": "poll_hub_link"]), nil)
                } catch {
                    return (nil, error.localizedDescription)
                }
            }.value
            guard !Task.isCancelled else { return }
            if let errMsg {
                statusText = ProtocolVersionFormatting.formatNetworkError(
                    errMsg,
                    localPv: store.netProtocolVersion
                )
            } else if let reply {
                let shouldContinue = handleHubPollReply(reply)
                if !shouldContinue {
                    stopHubPolling()
                }
            }
        }
    }

    @MainActor
    @discardableResult
    private func handleHubPollReply(_ reply: String) -> Bool {
        guard let data = reply.data(using: .utf8),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let state = obj["state"] as? String else {
            return true
        }
        switch state {
        case "starting":
            statusText = "正在连接 imehub..."
            return true
        case "waiting":
            let code = (obj["user_code"] as? String) ?? ""
            let urlStr = (obj["verify_url"] as? String) ?? ""
            let reportedBase = (obj["hub_base_url"] as? String) ?? ""
            let expectedBase = store.hubBaseUrl.isEmpty ? "https://imehub.socie.link" : store.hubBaseUrl
            guard let validUrl = Self.validatedSameOriginVerifyURL(urlStr, hubBaseUrl: expectedBase),
                  (reportedBase.isEmpty || Self.validatedSameOriginVerifyURL(urlStr, hubBaseUrl: reportedBase) != nil) else {
                userCode = ""
                verifyUrl = ""
                statusText = "安全校验失败：授权链接与 imehub 源站不匹配或包含非法凭据，已阻止打开浏览器。"
                return false
            }
            userCode = code
            verifyUrl = urlStr
            statusText = "已打开浏览器授权页面，等待完成登录..."
            if !didOpenBrowser {
                didOpenBrowser = true
                NSWorkspace.shared.open(validUrl)
            }
            return true
        case "linked":
            statusText = "已成功绑定 imehub 账号"
            store.refreshP2pState()
            return false
        case "expired":
            statusText = "授权码已过期，请重新发起登录"
            return false
        case "error":
            let rawMsg = (obj["message"] as? String) ?? "登录失败"
            statusText = ProtocolVersionFormatting.formatNetworkError(
                rawMsg,
                localPv: store.netProtocolVersion
            )
            return false
        case "idle":
            return false
        default:
            statusText = state
            return true
        }
    }

    @MainActor
    private func stopHubPolling() {
        pollTask?.cancel()
        pollTask = nil
    }

    @MainActor
    private func cancelAllTasks() {
        stopHubPolling()
        actionTask?.cancel()
        actionTask = nil
    }
}

public struct LuaProposalReviewSheet: View {
    @ObservedObject public var store: SettingsStore
    @Binding public var isPresented: Bool
    @State private var errorMessage: String? = nil
    @State private var isSubmitting: Bool = false
    @State private var submitTask: Task<Void, Never>?

    public init(store: SettingsStore, isPresented: Binding<Bool>) {
        self._store = ObservedObject(wrappedValue: store)
        self._isPresented = isPresented
    }

    private var sourceDeviceLabel: String {
        if let name = store.pendingLuaFromDevice, !name.isEmpty {
            return name
        }
        return "未知设备"
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("人工审核远端 Lua 规则脚本")
                .font(.headline)
            Text("来源设备：\(sourceDeviceLabel)")
                .font(.callout)
                .foregroundColor(.secondary)
            Text("SHA-384: \(store.pendingLuaSha ?? "")")
                .font(.system(.caption, design: .monospaced))
                .foregroundColor(.secondary)
                .textSelection(.enabled)
            ScrollView {
                Text(store.pendingLuaScript ?? "")
                    .font(.system(.body, design: .monospaced))
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(8)
            }
            .frame(height: 220)
            .background(Color.black.opacity(0.05))
            .cornerRadius(6)

            if let errorMessage, !errorMessage.isEmpty {
                HStack(alignment: .top, spacing: 6) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .foregroundColor(.red)
                    Text(errorMessage)
                        .font(.caption)
                        .foregroundColor(.red)
                        .textSelection(.enabled)
                }
                .padding(8)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Color.red.opacity(0.10))
                .cornerRadius(6)
            }

            HStack {
                Button("拒绝脚本", role: .destructive) {
                    submitDecision(accept: false)
                }
                .disabled(isSubmitting)
                Spacer()
                Button("关闭") {
                    isPresented = false
                }
                .disabled(isSubmitting)
                Button("批准并启用") {
                    submitDecision(accept: true)
                }
                .buttonStyle(.borderedProminent)
                .disabled(isSubmitting || (store.pendingLuaSha ?? "").isEmpty)
            }
        }
        .padding(20)
        .frame(width: 500)
        .onDisappear {
            submitTask?.cancel()
            submitTask = nil
            errorMessage = nil
            isSubmitting = false
        }
    }

    @MainActor
    private func submitDecision(accept: Bool) {
        guard !isSubmitting else { return }
        submitTask?.cancel()
        let submittedSha = store.pendingLuaSha ?? ""
        let client = store.client
        isSubmitting = true
        errorMessage = nil
        submitTask = Task { @MainActor in
            let (reply, errMsg): (String?, String?) = await Task.detached(priority: .userInitiated) {
                do {
                    let res = try client.p2pAction([
                        "action": "respond_lua",
                        "accept": accept,
                        "expected_sha384_hex": submittedSha,
                    ])
                    return (res, nil)
                } catch {
                    return (nil, error.localizedDescription)
                }
            }.value
            guard !Task.isCancelled else {
                isSubmitting = false
                return
            }
            isSubmitting = false
            if let errMsg {
                let msg = (accept ? "启用失败：" : "拒绝失败：") + errMsg
                errorMessage = msg
                store.statusMessage = msg
                return
            }
            let applied: Bool = {
                guard let reply,
                      let data = reply.data(using: .utf8),
                      let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                      let value = obj["applied"] as? Bool else {
                    return false
                }
                return value
            }()
            store.refreshP2pState()
            if accept {
                if applied {
                    isPresented = false
                } else {
                    let msg = "待审核的 Lua 脚本已变更或过期（摘要不匹配），未应用，请重新核对最新脚本内容。"
                    errorMessage = msg
                    store.statusMessage = msg
                }
            } else {
                if store.pendingLuaSha == nil || store.pendingLuaSha != submittedSha {
                    isPresented = false
                } else {
                    let msg = "待审核的 Lua 脚本已更新，拒绝操作未生效，请重新核对。"
                    errorMessage = msg
                    store.statusMessage = msg
                }
            }
        }
    }
}
