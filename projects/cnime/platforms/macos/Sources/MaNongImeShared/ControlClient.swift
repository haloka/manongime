import Darwin
import Foundation

public struct ControlResponsePayload: Decodable {
    public let ok: Bool
    public let payload_json: String
    public let error: String?
}

public enum ControlClientError: Error, LocalizedError {
    case socketUnavailable(String)
    case rpcFailed(String)
    case invalidResponse

    public var errorDescription: String? {
        switch self {
        case .socketUnavailable(let msg): return "输入法服务未连接：\(msg)"
        case .rpcFailed(let msg): return msg
        case .invalidResponse: return "控制通道返回了无效响应"
        }
    }
}

/// POSIX AF_UNIX JSON-line RPC client used by `MaNongImeSettings.app` to talk to `MaNongIme.app`,
/// with offline `preferences.json` read/write fallback when no input client has started the server yet.
public final class ControlClient: Sendable {
    public static let configDidChangeNotification = Notification.Name("com.manongime.inputmethod.MaNongIme.ConfigDidChange")
    public static let hostConfigDidChangeNotification = Notification.Name("com.manongime.inputmethod.MaNongIme.HostConfigDidChange")

    public let dataDir: URL
    public let socketPath: String
    public let prefsPath: URL

    public init(dataDir: URL = ControlClient.defaultDataDirectory()) {
        self.dataDir = dataDir
        self.socketPath = Self.resolveSocketPath(dataDir: dataDir)
        self.prefsPath = dataDir.appendingPathComponent("input-config.json")
    }

    public static func resolveSocketPath(dataDir: URL) -> String {
        let defaultPath = dataDir.appendingPathComponent("run/control.sock").path
        if defaultPath.utf8.count >= 100 {
            return "/tmp/cnime-\(geteuid())/c.sock"
        }
        return defaultPath
    }

    public static func defaultDataDirectory() -> URL {
        let fm = FileManager.default
        let appSupport = fm.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? fm.homeDirectoryForCurrentUser.appendingPathComponent("Library/Application Support")
        return appSupport.appendingPathComponent("MaNongIme", isDirectory: true)
    }

    public var isServerReachable: Bool {
        FileManager.default.fileExists(atPath: socketPath)
    }

    public func request(op: String, body: [String: Any] = [:]) throws -> String {
        var req = body
        req["op"] = op
        let reqData = try JSONSerialization.data(withJSONObject: req, options: [])
        guard var line = String(data: reqData, encoding: .utf8) else {
            throw ControlClientError.invalidResponse
        }
        line.append("\n")

        let replyLine = try sendUnixLine(line)
        guard let replyData = replyLine.data(using: .utf8),
              let resp = try? JSONDecoder().decode(ControlResponsePayload.self, from: replyData) else {
            throw ControlClientError.invalidResponse
        }
        if !resp.ok {
            throw ControlClientError.rpcFailed(resp.error ?? "未知错误")
        }
        return resp.payload_json
    }

    public func getSnapshot() throws -> String {
        do {
            return try request(op: "get_snapshot")
        } catch ControlClientError.socketUnavailable {
            return try offlineSnapshotJson()
        }
    }

    public func saveConfigJson(_ configJson: String, expectedRevision: UInt64? = nil) throws -> String {
        do {
            var body: [String: Any] = ["config_json": configJson]
            if let expectedRevision {
                body["expected_revision"] = NSNumber(value: expectedRevision)
            }
            let res = try request(op: "save_config", body: body)
            notifyConfigChanged()
            return res
        } catch ControlClientError.socketUnavailable {
            try FileManager.default.createDirectory(
                at: dataDir,
                withIntermediateDirectories: true,
                attributes: [.posixPermissions: 0o700]
            )
            guard let data = configJson.data(using: .utf8) else {
                throw ControlClientError.invalidResponse
            }
            let tmpURL = prefsPath.appendingPathExtension("tmp-\(getpid())-\(UUID().uuidString)")
            guard FileManager.default.createFile(
                atPath: tmpURL.path,
                contents: data,
                attributes: [.posixPermissions: 0o600]
            ) else {
                throw ControlClientError.socketUnavailable("无法创建本地配置文件")
            }
            _ = chmod(tmpURL.path, mode_t(0o600))
            if Darwin.rename(tmpURL.path, prefsPath.path) != 0 {
                let err = errno
                _ = Darwin.unlink(tmpURL.path)
                throw POSIXError(POSIXErrorCode(rawValue: err) ?? .EIO)
            }
            notifyConfigChanged()
            return configJson
        }
    }

    public func applyDataAction(_ action: [String: Any]) throws -> String {
        let data = try JSONSerialization.data(withJSONObject: action, options: [])
        guard let actionJson = String(data: data, encoding: .utf8) else {
            throw ControlClientError.invalidResponse
        }
        let res = try request(op: "apply_data_action", body: ["action_json": actionJson])
        notifyConfigChanged()
        return res
    }

    public func getP2pState() throws -> String {
        try request(op: "get_p2p_state")
    }

    public func p2pAction(_ action: [String: Any]) throws -> String {
        let data = try JSONSerialization.data(withJSONObject: action, options: [])
        guard let actionJson = String(data: data, encoding: .utf8) else {
            throw ControlClientError.invalidResponse
        }
        return try request(op: "p2p_action", body: ["action_json": actionJson])
    }

    public func setStatusField(_ field: String, value: Bool, intValue: Int? = nil) throws -> String {
        var body: [String: Any] = ["field": field, "value": value]
        if let iv = intValue {
            body["int_value"] = iv
        }
        let res = try request(op: "set_status_field", body: body)
        notifyConfigChanged()
        return res
    }

    public func notifyConfigChanged() {
        DistributedNotificationCenter.default().postNotificationName(
            Self.configDidChangeNotification,
            object: nil,
            userInfo: nil,
            deliverImmediately: true
        )
    }

    public static func notifyHostConfigChanged() {
        DistributedNotificationCenter.default().postNotificationName(
            hostConfigDidChangeNotification,
            object: nil,
            userInfo: nil,
            deliverImmediately: true
        )
    }

    private func offlineSnapshotJson() throws -> String {
        var cfgObj: Any = [:]
        if let data = try? Data(contentsOf: prefsPath),
           let parsed = try? JSONSerialization.jsonObject(with: data) {
            cfgObj = parsed
        }
        let snap: [String: Any] = [
            "config": cfgObj,
            "speed": ["menu_line": "请先在任意输入框激活码农输入法", "settings_line": "输入法后台未启动，当前显示本地配置文件", "cpm": 0, "today_units": 0, "best_cpm": 0, "recorded": false],
            "p2p": ["status_line": "未启动（请先切至码农输入法）", "devices": []],
            "status": ["prefs_path": prefsPath.path, "control_socket": socketPath, "offline": true],
        ]
        let out = try JSONSerialization.data(withJSONObject: snap, options: [])
        return String(data: out, encoding: .utf8) ?? "{}"
    }

    private func sendUnixLine(_ message: String) throws -> String {
        let selfUid = Darwin.geteuid()
        let parentPath = URL(fileURLWithPath: socketPath).deletingLastPathComponent().path
        var parentStat = Darwin.stat()
        guard Darwin.lstat(parentPath, &parentStat) == 0,
              (parentStat.st_mode & S_IFMT) == S_IFDIR,
              parentStat.st_uid == selfUid else {
            throw ControlClientError.socketUnavailable("socket parent directory invalid")
        }
        var sockStat = Darwin.stat()
        guard Darwin.lstat(socketPath, &sockStat) == 0,
              (sockStat.st_mode & S_IFMT) == S_IFSOCK,
              sockStat.st_uid == selfUid else {
            throw ControlClientError.socketUnavailable("socket path invalid")
        }

        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        if fd < 0 {
            throw ControlClientError.socketUnavailable(String(cString: strerror(errno)))
        }
        defer { close(fd) }

        var addr = sockaddr_un()
        addr.sun_len = UInt8(MemoryLayout<sockaddr_un>.size)
        addr.sun_family = sa_family_t(AF_UNIX)
        let pathBytes = Array(socketPath.utf8CString)
        let maxLen = MemoryLayout.size(ofValue: addr.sun_path)
        guard pathBytes.count <= maxLen else {
            throw ControlClientError.socketUnavailable("socket path too long")
        }
        withUnsafeMutableBytes(of: &addr.sun_path) { buf in
            pathBytes.withUnsafeBytes { src in
                buf.copyBytes(from: src)
            }
        }

        var noSigPipe: Int32 = 1
        _ = setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &noSigPipe, socklen_t(MemoryLayout<Int32>.size))
        var timeout = timeval(tv_sec: 5, tv_usec: 0)
        _ = setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, socklen_t(MemoryLayout<timeval>.size))
        _ = setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &timeout, socklen_t(MemoryLayout<timeval>.size))

        let addrLen = socklen_t(MemoryLayout<sockaddr_un>.size)
        let rc = withUnsafePointer(to: &addr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sockPtr in
                connect(fd, sockPtr, addrLen)
            }
        }
        if rc != 0 {
            throw ControlClientError.socketUnavailable(String(cString: strerror(errno)))
        }
        var peerUid: uid_t = uid_t.max
        var peerGid: gid_t = gid_t.max
        guard Darwin.getpeereid(fd, &peerUid, &peerGid) == 0, peerUid == selfUid else {
            throw ControlClientError.socketUnavailable("socket peer user mismatch")
        }

        let bytes = Array(message.utf8)
        var sent = 0
        while sent < bytes.count {
            let n = bytes.withUnsafeBytes { ptr -> Int in
                let base = ptr.baseAddress!.advanced(by: sent)
                return Darwin.write(fd, base, bytes.count - sent)
            }
            if n < 0 && errno == EINTR {
                continue
            }
            if n <= 0 {
                throw ControlClientError.socketUnavailable("write failed: \(String(cString: strerror(errno)))")
            }
            sent += n
        }

        let maxResponseBytes = 4 * 1024 * 1024
        var responseData = Data()
        var buffer = [UInt8](repeating: 0, count: 4096)
        while true {
            let n = Darwin.read(fd, &buffer, buffer.count)
            if n < 0 {
                if errno == EINTR {
                    continue
                }
                throw ControlClientError.socketUnavailable("read failed: \(String(cString: strerror(errno)))")
            }
            if n == 0 {
                break
            }
            if responseData.count + n > maxResponseBytes {
                throw ControlClientError.invalidResponse
            }
            let slice = buffer[0..<n]
            if let newlineIdx = slice.firstIndex(of: UInt8(ascii: "\n")) {
                responseData.append(contentsOf: slice[..<newlineIdx])
                break
            }
            responseData.append(contentsOf: slice)
        }
        guard let line = String(data: responseData, encoding: .utf8)?.trimmingCharacters(in: .whitespacesAndNewlines),
              !line.isEmpty else {
            throw ControlClientError.invalidResponse
        }
        return line
    }
}
