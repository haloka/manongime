# 当码农想要个输入法（MaNongIme）

[![CI](https://github.com/haloka/manongime/actions/workflows/ci.yml/badge.svg)](https://github.com/haloka/manongime/actions/workflows/ci.yml)
[![Release](https://github.com/haloka/manongime/actions/workflows/release.yml/badge.svg)](https://github.com/haloka/manongime/actions/workflows/release.yml)
[![最新版本](https://img.shields.io/github/v/release/haloka/manongime?include_prereleases&label=%E6%9C%80%E6%96%B0%E7%89%88%E6%9C%AC)](https://github.com/haloka/manongime/releases)
[![开源协议: GPL-3.0](https://img.shields.io/badge/%E5%BC%80%E6%BA%90%E5%8D%8F%E8%AE%AE-GPL--3.0-blue.svg)](LICENSE)
[![支持平台: Windows 11 x64](https://img.shields.io/badge/%E6%94%AF%E6%8C%81%E5%B9%B3%E5%8F%B0-Windows%2011%20x64-0078D6)](#%E5%AE%89%E8%A3%85%E4%B8%8E%E4%B8%8A%E6%89%8B)

**不联网，照样打得准。**

一款用 Rust 编写的开源中文拼音输入法，面向 Windows 11 x64。默认 **100% 本地离线运行**——没有广告弹窗，没有云端输入上报，也没有后台全家桶；不用折腾配置文件，双击安装包就能直接打字。

- **官网首页**：<https://ime.socie.link>
- **下载安装**：[GitHub Releases](https://github.com/haloka/manongime/releases)（单文件安装包 `Setup.exe`，内置完整词库与模型）
- **隐私说明**：[PRIVACY.md](PRIVACY.md)（默认零联网、本地 DPAPI 加密学习、密码框自动停学）
- **开源协议**：[GNU General Public License v3.0](LICENSE) · [第三方许可声明](THIRD_PARTY_NOTICES.md)

> **关于更新**：单机默认真的一点网都不联，它甚至不会在后台偷偷检查更新——连弹窗催你升级的本事都没有。记得隔段时间回 [Releases](https://github.com/haloka/manongime/releases) 或[官网](https://ime.socie.link)看一眼，顺手给它升个级～

---

## 界面预览

### 输入过程

![整句拼音输入与悬浮状态栏](docs/screenshots/typing-sentence.png)

*整句输入与悬浮状态栏（奶油宇宙 · 浅色 / 霞鹜文楷）*

| 深色模式 · 横排候选与中英混输（霜蓝深色） | 不抢空格的下一词联想（素色浅色） |
| :---: | :---: |
| ![深色横排候选与中英混输](docs/screenshots/typing-dark-horizontal.png) | ![不抢空格的下一词联想](docs/screenshots/typing-next-word.png) |

![4 套内置皮肤深浅双色一览](docs/screenshots/skins-showcase.png)

*4 套内置皮肤（奶油宇宙、素色、霜蓝、墨白）的浅色与深色模式，候选窗与浮动工具条视觉统一*

### 原生设置窗口

| 常规设置 | 外观与候选 |
| :---: | :---: |
| ![常规设置](docs/screenshots/settings-general.png) | ![外观与候选](docs/screenshots/settings-appearance.png) |
| 简繁切换、防误触 `Shift`、拼写纠错、模糊音与增强语言模型 | 实时预览、4 套内置皮肤、明暗主题与字体排版 |

| 工具条与测速 | 学习与记录 |
| :---: | :---: |
| ![工具条与测速](docs/screenshots/settings-toolbar.png) | ![学习与记录](docs/screenshots/settings-privacy.png) |
| 浮动状态栏显示项与今日打字速度统计 | 本地 DPAPI 词频学习撤回 / 清空，零云端上传 |

---

## 为什么做这个输入法？

- **受够商业输入法的广告和隐私焦虑**：默认模式下不监听任何网络端口、不发一条网络请求，彻底告别热词弹窗、皮肤商城和云端输入收集。
- **想要开源可控，又不想折腾 Rime 配置**：自带构建好的系统词库、本地神经重排模型和 4 套现成皮肤，装上就能顺手打整句，不需要写 YAML、配方案或满世界找词库。
- **弥补微软拼音的顺手度**：支持全拼、常用声母简拼、中英混输、简繁切换（内置 OpenCC 词级转换）、邻键/漏键容错与模糊音，同时内置 Wikidata 专名补充，海外生活与开发场景的专有名词也能打得出来。

## 核心特性

- **默认 100% 本地运行**：拼音切分、整句解码、候选重排、下一词联想与个人词库学习全部在本机完成，无云端 API、无遥测统计。
- **原生 Windows 11 TSF 架构，不卡编辑器**：精简的静态链接 TSF 桥接层（`MaNongImeTip.dll`）与进程外引擎宿主（`MaNongImeHost.exe`）分离；常规升级引擎、词库或皮肤无需关闭 VS Code、Chrome 或记事本，宿主异常时自动熔断降级，不拖垮前台软件。
- **为开发者打磨的细节**：
  - **防误触 `Shift` 切中英**：仅识别 300ms 内的单独短按，长按 `Shift` 或 `Shift+点击/滚轮` 绝不误切，也可在设置里限定仅左/右 `Shift`。
  - **兼容 `im-select` 等编辑器插件**：遵循系统 TSF 开关状态（`ImmSetOpenStatus`），切回 Vim / VS Code Normal 模式体验一致。
  - **数字后智能半角标点**：中文模式下紧跟数字输入 `.` 或 `:` 自动保持半角，敲小数、版本号、IP 地址和时间不用来回切英文。
  - **不抢空格的下一词联想**：上屏后不会抢占空格和回车，可直接按主键盘数字 `1`–`5` 或鼠标点选上屏，也可按 `PageUp`/`PageDown` 翻页或 `Esc` 关闭。
  - **自定义与细节**：支持撇号 `'` 手动分词（如 `xi'an`）、自定义短语、按应用记忆中英文状态、以及可选悬浮状态栏与打字速度面板。
- **4 套内置皮肤，深浅随系统切换**：内置**奶油宇宙、素色、霜蓝、墨白**四套主题，每套均含浅色与深色模式，候选窗与工具条视觉统一。
- **本地加密学习，密码框自动装瞎**：个人词频与自造词通过当前 Windows 用户的 DPAPI 加密保存在 `%LOCALAPPDATA%\MaNongIme`，绝不出机；进入密码、PIN 等敏感输入框自动停用观察与学习，设置页支持随时关闭学习、撤回或一键清空。
- **可选后量子多端协同（默认关闭）**：若你同时使用电脑和仓库内的 Android 客户端，可手动开启端到端加密的 P2P QUIC 协同（`ML-DSA-87` 身份认证 + `ML-KEM-1024 + AES-256-GCM`），用于跨设备同步词频/自造词（CRDT 合并）、远程算力重排以及可选加密剪贴板同步。协同中心 `imehub.socie.link` 仅用于设备关联与握手信令，零转发、零留存任何输入内容。

---

<!-- BENCHMARK:START -->
## 评测基线与版本演进

> 基于冻结的 `release-baseline-v1` 离线评测集（共 **7,536** 条拼音句/词用例 + **300** 句 **5,249** 次逐键按键流），在纯 CPU 离线模式、关闭个人词频学习下通过 Windows Named Pipe IPC 端到端实测。后续每次发版或补充语料后，均以 `v0.9` 为基线做同口径对比。

### 版本演进对比（以 `v0.9` 为基线）

| 版本 | 词库 / 模型包 | 6 场景均分 Top-1 | 通用精确 Top-1 | 互联网长句 Top-1 | 技术文档 Top-1 | 逐键响应 P50 / P95 | 整句解码 P50 / P95 | 备注 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| **v0.9**（基线） | `data-2026.12.11` | 74.24% | 77.90% | 64.83% | 89.42% | 1.84 / 9.21 ms | 2.68 / 13.31 ms | 初始冻结评测基线 |

### 当前版本分项明细（`v0.9` · `data-2026.12.11`）

| 测试场景 | 样本数 | Top-1 首选率 | Top-3 前三率 | 较基线变化 | 整句 IPC P50 / P95 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 通用精确输入 | 846 | 77.90% | 87.12% | 基线 | 3.83 / 12.43 ms |
| 重复键容错 | 352 | 58.81% | 67.05% | 基线 | 7.13 / 18.46 ms |
| 技术文档留出集 | 4,860 | 89.42% | 96.77% | 基线 | 2.13 / 4.79 ms |
| 互联网实时长句 | 1,200 | 64.83% | 80.75% | 基线 | 8.25 / 20.23 ms |
| 日常口语与研发短语 | 118 | 81.36% | 94.92% | 基线 | 2.40 / 6.82 ms |
| 用户反馈回归集 | 160 | 73.12% | 88.75% | 基线 | 4.17 / 15.93 ms |
| **6 场景等权均分 / 样本汇总** | **7,536** | **74.24%**（样本加权 82.31%） | **85.89%** | **基线** | **2.68 / 13.31 ms** |

### 输入响应延迟与资源占用（Named Pipe IPC 端到端实测）

| 指标 | P50（中位数） | P95 | P99 | ≤ 45 ms 达标率 | 说明 |
| --- | ---: | ---: | ---: | ---: | --- |
| 逐键输入响应延迟（IPC 往返） | **1.84 ms** | **9.21 ms** | **15.37 ms** | 100.00% | 300 句 · 5,249 次按键逐键回放（3 轮中位数） |
| 整句完整解码延迟（纯引擎） | 2.62 ms | 13.23 ms | 20.19 ms | 99.97% | 6 个公开场景全部 7,536 句完整拼音解码 |
| 整句完整解码延迟（IPC 往返） | 2.68 ms | 13.31 ms | 20.40 ms | 99.97% | 含 Named Pipe 序列化与宿主往返全链路耗时 |

- **实测环境**：12th Gen Intel(R) Core(TM) i7-12700F · Windows 11 x64（Build 26200）· 纯 CPU 离线推理 · 关闭个人词频学习（冷热隔离宿主）。
- **资源占用与包体**：宿主空闲私有提交 **60.76 MiB**（空闲工作集 167.32 MiB，全量压测峰值工作集 196.53 MiB）；数据包 `data-2026.12.11` 压缩传输体积 **47.37 MiB**（解压后词库与模型合计 99.41 MiB）。
- **仓库边界**：评测语料与复现脚本归档于内部私有研发仓且已纳入训练排除过滤器，公开仓仅保留评测结果。
<!-- BENCHMARK:END -->

---

## 安装与上手

### 1. 安装（Windows 11 x64）

1. 前往 [GitHub Releases](https://github.com/haloka/manongime/releases) 下载最新的 `Setup.exe`。
2. 双击运行即可完成安装——安装包已自包含所需运行时与离线词库，无需额外安装 PowerShell 或 VC++ 运行库；可选默认**霞鹜文楷**或**思源黑体**（若系统未安装会在安装时按 SHA-256 校验自动下载，也可改选系统自带雅黑完全离线安装）。安装后设置页支持直接选用本机已安装的任意中文字体。
3. 安装后按 `Win + 空格` 切换到「当码农想要个输入法」即可开始使用；需要卸载时直接在系统「设置 → 应用」里卸载即可。

> **关于 Windows SmartScreen 拦截提示**：作为个人开源项目，安装包目前尚未购买商业 EV 代码签名证书，首次运行可能弹出「Windows 已保护你的电脑」。所有发布包均由本仓库 [GitHub Actions](https://github.com/haloka/manongime/actions/workflows/release.yml) 从公开源码自动构建并附带 `SHA256SUMS.txt` 校验文件，核对哈希后点击「更多信息 → 仍要运行」即可，也可以按下方步骤自行从源码编译。

### 2. 常用按键速查

| 操作 | 按键 / 方式 |
| --- | --- |
| 切换中 / 英文 | 短按 `Shift`（打字中途按 `Shift` 可将拼音按原文上屏并切英文，可在设置中调整） |
| 选词上屏 | `空格`（首选）或数字键 `1`–`5` |
| 候选翻页 | `-` / `=` 或 `PageUp` / `PageDown`（可在设置中切换偏好） |
| 提交原始拼音 / 取消输入 | `Enter` 原样上屏 / `Esc` 清空当前拼音 |
| 音节手动分隔 | 撇号 `'`（例如 `xi'an`） |
| 下一词联想选词 | 上屏后直接按数字键 `1`–`5`（`PageUp` / `PageDown` 翻页，`Esc` 关闭），或直接鼠标点击 |
| 切换全半角标点 / 简繁输出 | 点击悬浮状态栏按钮，或右键任务栏输入法图标切换 |

### 3. 关于 Android 端

本仓库已包含共用同一套 Rust 核心引擎的 Android 软键盘源码（支持 26 键与九宫格 T9、表情/符号面板、候选注音与扫码配对电脑），详见 [Android 客户端说明](projects/cnime/platforms/android/README.md)。当前 GitHub Releases 优先发布 Windows 11 安装包，Android 端目前支持从源码自行构建 APK。

---

## 仓库结构

- `projects/cnime/` — Rust 输入法核心引擎、Windows TSF 文本服务、进程外宿主、单文件安装包及测试脚本（内部研发文档见 [`projects/cnime/README.md`](projects/cnime/README.md)）。
- `projects/cnime/platforms/android/` — 共用 Rust 引擎的 Android 软键盘客户端。
- `projects/cnime-website/` — 托管于 <https://ime.socie.link> 的纯静态官网（零脚本、无第三方依赖）。
- `projects/cnime/config/build-assets.lock.json` — 离线词库与模型数据包的 SHA-256 锁定清单（托管于 [`haloka/manongime-data`](https://github.com/haloka/manongime-data/releases)）。

体积较大的预训练模型与编译词库不进入 Git 历史，构建发布包时由 `scripts/fetch-build-assets.ps1` 自动下载并校验 SHA-256。

---

## 本地编译与测试

环境要求：Windows 11 x64、Rust（stable MSVC 工具链）、PowerShell 7、7-Zip（打包与解压数据包时使用）。

```powershell
# 1. 运行核心 Rust 单元测试（无需下载外部数据包）
Set-Location .\projects\cnime
cargo test -p ime-preferences-windows -p ime-ipc-protocol -p ime-host-windows -p ime-tip-windows

# 2. 下载并校验 SHA-256 锁定的离线词库数据包与 Microsoft ONNX Runtime
pwsh -File .\scripts\fetch-build-assets.ps1
```

更多 Windows 本地安装脚本与测试门禁见 [`projects/cnime/README.md`](projects/cnime/README.md)，Android 端一键构建命令见 [`projects/cnime/platforms/android/README.md`](projects/cnime/platforms/android/README.md)。

---

## 开源协议

本项目基于 [GNU General Public License v3.0](LICENSE) 开源。所依赖的词库数据源、运行时与开源组件许可清单见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。
