# 当码农想要个输入法（MaNongIme）— 核心工程与构建指南

本目录包含 **当码农想要个输入法（MaNongIme）** 的 Rust 核心引擎、Windows 11 TSF 文本服务、进程外模型宿主、单文件安装器、macOS 26 IMK 原生输入法应用与 Swift 设置界面，以及 Android 客户端源码。

- **产品定位**：面向 Windows 11 x64、macOS 26（Apple Silicon + Intel）与 Android 的本地优先开源中文拼音输入法（GPL-3.0-only）。
- **默认安装与数据路径**：
  - **Windows**：程序安装于 `C:\Program Files\MaNongIme`，用户配置与 DPAPI 加密个人词库位于 `%LOCALAPPDATA%\MaNongIme`。
  - **macOS**：输入法与设置辅助应用安装于 `/Library/Input Methods/MaNongIme.app`，配置与钥匙串 `AES-256-GCM` 加密数据位于 `~/Library/Application Support/MaNongIme`。
- **内部兼容标识**：Rust workspace、IPC 协议、清单 schema 与 TSF CLSID/GUID 沿用内部 `CNIME` 兼容命名。

---

## 目录结构

- `core/` — 跨平台 Rust 核心 crates：
  - `ime-types` / `ime-pinyin` / `ime-context` / `ime-lexicon` / `ime-core` / `ime-engine`：拼音切分、词典映射、增量整句解码、候选排序与下一词联想
  - `ime-model-api` / `ime-model-ort`：ONNX Runtime 推理封装（动态加载微软官方签名 `onnxruntime.dll`）
  - `ime-user-data`：本地个性化学习（支持敏感框停学、撤回与清空）
  - `ime-lua`：沙箱化 Lua 扩展规则引擎
  - `ime-preferences` / `ime-ui-shared` / `ime-desktop-engine`：跨桌面共享偏好模型、皮肤与测速条渲染及桌面会话状态机
  - `ime-p2p-quic` / `ime-p2p-host`：可选后量子多端协同通道（`ML-DSA-87` 认证 + `ML-KEM-1024 + AES-256-GCM` QUIC 直连）与桌面端协同桥接
  - `ime-ffi`：供 Android 客户端使用的 UniFFI 绑定层
- `platforms/windows/` — Windows 11 x64 原生实现：
  - `crates/ime-tip-windows`：静态 CRT 链接的轻量 TSF 文本服务（`MaNongImeTip.dll`）与候选窗渲染
  - `crates/ime-host-windows`：进程外词库/模型宿主、设置窗口与悬浮状态栏（`MaNongImeHost.exe` / `MaNongIme.exe`）
  - `crates/ime-ipc-protocol` / `ime-ipc-windows` / `ime-preferences-windows`：命名管道 IPC 与配置持久化
  - `installer/`：无 PowerShell 依赖的 C# 单文件安装器与卸载器（内置完整引擎与离线词库，可选开源字体按需校验下载）
  - `tools/`：`cnime-tipctl`、`manongime-launcher` 及诊断/压测辅助工具
- `platforms/macos/` — macOS 26 原生实现：
  - `crates/ime-macos-ffi`：UniFFI FFI 层、Keychain `AES-256-GCM` 凭据/词库存储与 AF_UNIX 控制通道
  - `Sources/MaNongImeApp` / `MaNongImeUI` / `MaNongImeSettings` / `MaNongImeShared`：IMK 输入法宿主、AppKit 悬浮条/候选窗与 SwiftUI 设置应用
- `platforms/android/` — 共用 Rust 引擎的 Android 客户端（详见 [Android 客户端说明](platforms/android/README.md)）
- `config/` — 数据包与运行时 SHA-256 锁定清单：
  - `build-assets.lock.json`：离线词库与语言模型数据包锁定清单
  - `m0-5-runtime.lock.tsv`：Microsoft ONNX Runtime NuGet 包与 DLL 哈希锁定清单
  - `windows-font.lock.json`：Windows 可选下载字体（霞鹜文楷、思源黑体）URL、许可与 SHA-256 锁定清单
- `assets/` — 皮肤配置与英文/符号辅助词表
- `scripts/` — 本地构建、资源校验、安装打包与回归脚本
- `tools/` — 离线词典构建、语料预处理与评估辅助 CLI 工具

---

## 常用构建与测试命令

以下命令默认在 `projects/cnime/` 目录下执行（需 Rust stable MSVC 工具链与 PowerShell 7）。

### 1. Rust 检查与单元测试

```powershell
cargo check --workspace
cargo test -p ime-types -p ime-pinyin -p ime-context -p ime-lexicon -p ime-user-data -p ime-model-api -p ime-model-ort -p ime-core -p ime-engine -p ime-lua -p ime-p2p-quic -p ime-p2p-host -p ime-preferences -p ime-ui-shared -p ime-desktop-engine -p ime-ffi -p ime-macos-ffi -p ime-preferences-windows -p ime-ipc-protocol -p ime-ipc-windows -p ime-host-windows -p ime-tip-windows -- --test-threads=4
```

### 2. 下载并校验离线构建资源

```powershell
# 拉取并 SHA-256 校验词库数据包、Microsoft ONNX Runtime 与字体许可文件（需已安装 7-Zip）
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\fetch-build-assets.ps1
```

### 3. 本地开发安装、更新与卸载（Windows）

```powershell
# 构建并更新本地开发安装（或加 -SkipBuild 跳过编译）
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\update-m0-5.ps1

# 回滚到上一版本
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\rollback-m0-5.ps1

# 完整卸载
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\uninstall-m0-5.ps1
```

### 4. 构建单文件安装包（`Setup.exe`）

```powershell
# 1. 拉取并校验锁定资产
$assets = pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\fetch-build-assets.ps1 | ConvertFrom-Json

# 2. 组装安装集合并生成单文件 Setup.exe（详见 .github/workflows/release.yml）
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\check-product-identity.ps1
```

更多项目总体说明与许可信息见仓库根目录 [README.md](../../README.md)、[PRIVACY.md](../../PRIVACY.md) 与 [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md)。
