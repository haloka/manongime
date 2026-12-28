# 码农输入法 macOS 客户端 (MaNongIme for macOS)

> **次级支持（目标系统 macOS Latest / 当前 macOS 26）**：因托管 macOS 构建机配额限制，CI 与 Release 已拆分为独立手动工作流（`ci-macos.yml` / `release-macos.yml`）按需补发通用 `.pkg` 安装包，也可按下方步骤在本机自行编译。只做全拼（不做双拼、五笔），电脑端脱机就能直接用。通用包底层兼容到 macOS 14+（Apple Silicon 与 Intel），原生玻璃效果需要 macOS 26。拼音解码、混输词库、`/` 斜杠与拼音伴随理科符号/Emoji/颜文字输入、古典文学旁路、神经语言模型（Apple Silicon 带官方 `libonnxruntime.1.24.4.dylib`，Intel 自动回退到 MKN `lattice-lm.bin`）、CRDT 个人学习、钥匙串 AES-256-GCM 加密存储（`~/Library/Application Support/MaNongIme/input-config.json` / `user-data.cnimemc2`）和手机配对协同都复用工作区里的纯 Rust Core。

---

## 一、目录结构

```text
platforms/macos/
├── Package.swift                        # SwiftPM 多目标定义 (Shared / UI / App / Settings / Tests)
├── crates/ime-macos-ffi/                # UniFFI 0.33 Swift 绑定层、Keychain 存储、IOKit/localtime、UDS 控制服务
├── Sources/
│   ├── MaNongImeShared/                 # 主题色板、CoreText CJK 字体目录、UDS control.sock 客户端
│   ├── MaNongImeUI/                     # 3 级光标定位 CaretLocator、候选框 Canvas、悬浮状态条 Capsule
│   ├── MaNongImeApp/                    # IMKServer + IMKInputController 输入法主宿主
│   └── MaNongImeSettings/               # 独立 SwiftUI 设置中心 (MaNongImeSettings.app)
├── Tests/MaNongImeUITests/              # 4 套皮肤 × 明暗 × 横竖排核心 UI 渲染与定位测试
│   ├── Resources/                           # Info.plist (IMK)、Settings-Info.plist 与 MaNongIme.icns
├── Packaging/                           # Hardened Runtime 权限文件、Distribution.xml、postinstall 与卸载脚本
└── scripts/                             # 锁校验资产拉取、Universal2 Rust 构建、本机开发安装与签名打包脚本
```

---

## 二、构建依赖

- **运行环境**：macOS 14+（「玻璃效果」需要 macOS 26+）
- **构建环境**：macOS 26+ 与 **Xcode 26+**（`NSGlassEffectView` 需 macOS 26 SDK；含 `swift`、`codesign`、`pkgbuild`、`productbuild`、`xcrun notarytool`）
- **Rust Stable Toolchain (`1.88+`)**，以及目标架构：
  ```bash
  rustup target add aarch64-apple-darwin x86_64-apple-darwin
  ```
- **7-Zip (`7zz`)**（用于解压并校验 `build-assets.lock.json` 词库与模型压缩包）：
  ```bash
  brew install sevenzip
  ```

---

## 三、本机开发构建与安装

（以下命令在 `projects/cnime` 目录下执行；开发调试如需跳过 Keychain 重复授权弹窗可设置 `CNIME_MACOS_EPHEMERAL_KEY=1`。）

1. 拉取并校验锁定字典、模型与 ONNX Runtime `1.24.4` 动态库：
   ```bash
   ./platforms/macos/scripts/fetch-macos-assets.sh
   ```
2. 编译 Universal2 Rust 静态库、生成 UniFFI Swift 绑定并构建 `MaNongIme.app` 安装至 `~/Library/Input Methods/MaNongIme.app`：
   ```bash
   ./platforms/macos/scripts/dev-install.sh
   ```
3. 打开 **系统设置 → 键盘 → 输入法**，添加 **「码农输入法」** 即可切换使用（首次更新安装后如未刷新列表，可先在活动监视器结束 `MaNongIme` 进程并重新切换输入源）。
   - 修改输入法图标（`Resources/MaNongImeMenu.pdf`，由 `swift scripts/generate-menu-icon.swift Resources/MaNongImeMenu.pdf` 生成）后，系统设置与菜单栏会继续显示缓存的旧图标：完全退出系统设置（`⌘Q`）后重开，并执行 `killall TextInputMenuAgent`（系统会自动重启它）刷新菜单栏输入法菜单。

---

## 四、测试与发布打包

（以下 Cargo 命令在 `projects/cnime` 目录下执行。）

- 运行纯 Rust 共享引擎、Keychain 封装与 UDS 调度测试：
  ```bash
  cargo test -p ime-preferences -p ime-script-convert -p ime-ui-shared -p ime-p2p-host -p ime-macos-ffi
  cargo test -p ime-desktop-engine --features "neural-ort test-fixtures"
  ```
- 运行 macOS Swift UI / 候选渲染与光标定位测试（macOS 环境，需先生成 Rust FFI 静态库与 Swift 绑定）：
  ```bash
  ./platforms/macos/scripts/build-rust-macos.sh debug
  cd platforms/macos
  CNIME_MACOS_EPHEMERAL_KEY=1 swift test
  ```
- 构建发布 `.pkg` 安装包（默认未配置证书时生成 Ad-Hoc 签名产物；配置 `MACOS_APP_SIGN_IDENTITY`、`MACOS_INSTALLER_SIGN_IDENTITY`、`NOTARY_KEY_PATH`、`NOTARY_KEY_ID`、`NOTARY_ISSUER_ID` 后自动执行 Developer ID 签名与 Apple Notarization 公证）：
  ```bash
  ./platforms/macos/scripts/package-and-notarize.sh
  ```

---

## 五、使用安装包安装与升级

未做 Developer ID 签名与公证的 Ad-Hoc 安装包，按以下步骤安装：

1. 双击 `MaNongIme-<版本>-macOS.pkg`。如提示无法验证开发者，打开 **系统设置 → 隐私与安全性**，点「仍要打开」后按提示安装（需要输入开机密码）。
2. **首次安装**：安装脚本会自动尝试注册并启用输入法；如果顶部输入法菜单仍未出现，可注销或重启一次，或到 **系统设置 → 键盘 → 输入法** 点「+」，在「简体中文」下手动添加「码农输入法」。
3. **升级**：直接安装新版本即可，无需重启，也无需重新添加。如果此前通过 `dev-install.sh` 安装过开发版（位于 `~/Library/Input Methods/MaNongIme.app`），请先删除该用户级副本，以免与系统级 `/Library/Input Methods/MaNongIme.app` 发生同 Bundle ID 冲突。Ad-Hoc 签名每次构建都会变化，升级后首次使用时钥匙串会要求输入开机密码授权读取加密密钥；如果此时输入法卡住，先切换到其他输入法（如苹果拼音），在弹窗中输入密码并点「始终允许」，再切回码农输入法。

---

## 六、相关设计文档

- macOS 支持路线图：`cnime-research/docs/166-macos-support-roadmap-20261211.md`
- macOS 架构与 UI 设计：`cnime-research/docs/167-macos-architecture-and-ui-design-20261211.md`
- macOS 实施手册：`cnime-research/docs/168-macos-implementation-playbook-20261211.md`
- 理科符号、Emoji 与颜文字双通道设计：`cnime-research/docs/169-stem-symbols-emoji-kaomoji-20261214.md`
- [macOS 锁定运行时清单](../../config/macos-runtime.lock.tsv)
- [Windows / 共享资产清单](../../config/build-assets.lock.json)
