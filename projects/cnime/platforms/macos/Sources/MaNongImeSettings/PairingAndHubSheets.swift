import AppKit
import MaNongImeShared
import SwiftUI

public struct PairingQrSheet: View {
    @ObservedObject public var store: SettingsStore
    @Binding public var isPresented: Bool

    @State private var qrImage: NSImage?
    @State private var pairingUri: String = ""
    @State private var listenAddr: String = ""
    @State private var sasCode: String?
    @State private var sasDeviceName: String = ""
    @State private var sasRequestId: UInt64 = 0
    @State private var phaseLabel: String = "正在启动配对窗口..."
    @State private var pollTimer: Timer?
    @State private var didComplete: Bool = false

    public init(store: SettingsStore, isPresented: Binding<Bool>) {
        self._store = ObservedObject(wrappedValue: store)
        self._isPresented = isPresented
    }

    public var body: some View {
        VStack(spacing: 14) {
            Text("配对手机客户端")
                .font(.headline)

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
                            do {
                                _ = try store.client.p2pAction(["action": "respond_pairing", "request_id": sasRequestId, "accept": false])
                                didComplete = true
                                closeAndStop()
                            } catch {
                                phaseLabel = "操作失败：\(error.localizedDescription)"
                                sasCode = nil
                            }
                        }
                        Button("确认信任此手机") {
                            do {
                                _ = try store.client.p2pAction(["action": "respond_pairing", "request_id": sasRequestId, "accept": true])
                                sasCode = nil
                                phaseLabel = "正在完成配对确认..."
                                pollOnce()
                            } catch {
                                sasCode = nil
                                phaseLabel = "确认失败：\(error.localizedDescription)"
                            }
                        }
                        .buttonStyle(.borderedProminent)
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
        .frame(width: 340)
        .onAppear { startPairing() }
        .onDisappear {
            stopPolling()
            if !didComplete {
                _ = try? store.client.p2pAction(["action": "cancel_pairing"])
            }
            pairingUri = ""
            qrImage = nil
            sasCode = nil
            sasDeviceName = ""
            sasRequestId = 0
        }
    }

    @MainActor
    private func startPairing() {
        do {
            let reply = try store.client.p2pAction(["action": "start_pairing", "ttl_secs": 120, "module_px": 6])
            guard let data = reply.data(using: .utf8),
                  let obj = try JSONSerialization.jsonObject(with: data) as? [String: Any] else {
                phaseLabel = "生成二维码失败"
                return
            }
            pairingUri = (obj["uri"] as? String) ?? ""
            listenAddr = (obj["listen_addr"] as? String) ?? ""
            if let b64 = obj["rgba_b64"] as? String,
               let raw = Data(base64Encoded: b64),
               let w = (obj["width"] as? NSNumber)?.uint32Value,
               let h = (obj["height"] as? NSNumber)?.uint32Value,
               let cg = RgbaImageHelper.cgImage(width: w, height: h, rgba: raw) {
                qrImage = NSImage(cgImage: cg, size: NSSize(width: Int(w), height: Int(h)))
            }
            phaseLabel = "请使用手机端扫码，有效期 120 秒"
            pollTimer = Timer.scheduledTimer(withTimeInterval: 0.6, repeats: true) { _ in
                Task { @MainActor in
                    pollOnce()
                }
            }
        } catch {
            phaseLabel = error.localizedDescription
        }
    }

    @MainActor
    private func pollOnce() {
        guard let reply = try? store.client.p2pAction(["action": "poll_pairing"]),
              let data = reply.data(using: .utf8),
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
            phaseLabel = "已成功配对 \(obj["device_name"] as? String ?? "")"
            store.refreshP2pState()
            stopPolling()
        case "burned":
            didComplete = true
            phaseLabel = (obj["reason"] as? String) ?? "配对窗口已关闭"
            stopPolling()
        default:
            break
        }
    }

    private func stopPolling() {
        pollTimer?.invalidate()
        pollTimer = nil
    }

    @MainActor
    private func closeAndStop() {
        stopPolling()
        if !didComplete {
            _ = try? store.client.p2pAction(["action": "cancel_pairing"])
            didComplete = true
        }
        isPresented = false
    }
}

public struct HubAccountSheet: View {
    @ObservedObject public var store: SettingsStore
    @Binding public var isPresented: Bool
    @State private var statusText: String = ""
    @State private var userCode: String = ""
    @State private var verifyUrl: String = ""
    @State private var didOpenBrowser: Bool = false
    @State private var pollTimer: Timer?

    public init(store: SettingsStore, isPresented: Binding<Bool>) {
        self._store = ObservedObject(wrappedValue: store)
        self._isPresented = isPresented
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("imehub 账号互联")
                .font(.headline)
            Text(store.hubLinked ? "当前设备 (\(store.hubDeviceName)) 已绑定 imehub。" : "通过 Google 账号安全登录 imehub.socie.link，用于跨网络与已配对设备加密穿透和词频同步。")
                .font(.callout)
                .foregroundColor(.secondary)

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
                    Button("退出账号绑定", role: .destructive) {
                        do {
                            _ = try store.client.p2pAction(["action": "unlink_hub"])
                            store.refreshP2pState()
                            stopHubPolling()
                            isPresented = false
                        } catch {
                            statusText = "退出绑定失败：\(error.localizedDescription)"
                        }
                    }
                } else {
                    Button("发起浏览器登录") {
                        startHubLogin()
                    }
                    .buttonStyle(.borderedProminent)
                    Button("检查登录状态") {
                        pollHubOnce()
                    }
                }
                Spacer()
                Button("关闭") {
                    stopHubPolling()
                    isPresented = false
                }
            }
        }
        .padding(22)
        .frame(width: 440)
        .onDisappear {
            stopHubPolling()
            userCode = ""
            verifyUrl = ""
            didOpenBrowser = false
        }
    }

    @MainActor
    private func startHubLogin() {
        didOpenBrowser = false
        userCode = ""
        verifyUrl = ""
        do {
            _ = try store.client.p2pAction(["action": "start_hub_link"])
            statusText = "正在向 imehub 请求设备登录码..."
            pollHubOnce()
            stopHubPolling()
            pollTimer = Timer.scheduledTimer(withTimeInterval: 1.0, repeats: true) { _ in
                Task { @MainActor in
                    pollHubOnce()
                }
            }
        } catch {
            statusText = error.localizedDescription
        }
    }

    @MainActor
    private func pollHubOnce() {
        guard let reply = try? store.client.p2pAction(["action": "poll_hub_link"]),
              let data = reply.data(using: .utf8),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let state = obj["state"] as? String else {
            return
        }
        switch state {
        case "starting":
            statusText = "正在连接 imehub..."
        case "waiting":
            let code = (obj["user_code"] as? String) ?? ""
            let urlStr = (obj["verify_url"] as? String) ?? ""
            userCode = code
            verifyUrl = urlStr
            statusText = "已打开浏览器授权页面，等待完成登录..."
            if !didOpenBrowser,
               let url = URL(string: urlStr),
               url.scheme?.lowercased() == "https" {
                didOpenBrowser = true
                NSWorkspace.shared.open(url)
            }
        case "linked":
            statusText = "已成功绑定 imehub 账号"
            stopHubPolling()
            store.refreshP2pState()
        case "expired":
            statusText = "授权码已过期，请重新发起登录"
            stopHubPolling()
        case "error":
            statusText = (obj["message"] as? String) ?? "登录失败"
            stopHubPolling()
        default:
            statusText = state
        }
    }

    private func stopHubPolling() {
        pollTimer?.invalidate()
        pollTimer = nil
    }
}

public struct LuaProposalReviewSheet: View {
    @ObservedObject public var store: SettingsStore
    @Binding public var isPresented: Bool

    public init(store: SettingsStore, isPresented: Binding<Bool>) {
        self._store = ObservedObject(wrappedValue: store)
        self._isPresented = isPresented
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("人工审核远端 Lua 规则脚本")
                .font(.headline)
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

            HStack {
                Button("拒绝脚本", role: .destructive) {
                    do {
                        _ = try store.client.p2pAction(["action": "respond_lua", "accept": false, "expected_sha384_hex": store.pendingLuaSha ?? ""])
                        store.refreshP2pState()
                        isPresented = false
                    } catch {
                        store.statusMessage = "操作失败：\(error.localizedDescription)"
                    }
                }
                Spacer()
                Button("批准并启用") {
                    do {
                        _ = try store.client.p2pAction(["action": "respond_lua", "accept": true, "expected_sha384_hex": store.pendingLuaSha ?? ""])
                        store.refreshP2pState()
                        isPresented = false
                    } catch {
                        store.statusMessage = "操作失败：\(error.localizedDescription)"
                    }
                }
                .buttonStyle(.borderedProminent)
            }
        }
        .padding(20)
        .frame(width: 500)
    }
}
