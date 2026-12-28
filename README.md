# 当码农想要个输入法（MaNongIme）

[![CI](https://github.com/haloka/manongime/actions/workflows/ci.yml/badge.svg)](https://github.com/haloka/manongime/actions/workflows/ci.yml)
[![Release](https://github.com/haloka/manongime/actions/workflows/release.yml/badge.svg)](https://github.com/haloka/manongime/actions/workflows/release.yml)
[![最新版本](https://img.shields.io/github/v/release/haloka/manongime?include_prereleases&label=%E6%9C%80%E6%96%B0%E7%89%88%E6%9C%AC)](https://github.com/haloka/manongime/releases)
[![开源协议: GPL-3.0](https://img.shields.io/badge/%E5%BC%80%E6%BA%90%E5%8D%8F%E8%AE%AE-GPL--3.0-blue.svg)](LICENSE)
[![输入方案: 只做全拼](https://img.shields.io/badge/%E8%BE%93%E5%85%A5%E6%96%B9%E6%A1%88-%E5%8F%AA%E5%81%9A%E5%85%A8%E6%8B%BC-D14722)](#%E6%94%AF%E6%8C%81%E5%B9%B3%E5%8F%B0%E4%B8%8E%E5%AE%9A%E4%BD%8D)

**不联网，照样打得准。**

用 Rust 写的开源中文**全拼**输入法。默认 100% 本机离线运行、零广告弹窗、零云端上报、免折腾配置，下载安装包就能直接打字；支持桌面与手机端共用一套核心词库引擎，并可选开启后量子端到端加密多端协同。

- **官网首页**：<https://ime.socie.link>
- **下载安装**：[GitHub Releases](https://github.com/haloka/manongime/releases)（自动打包发布 Windows `Setup.exe` 与 Android `arm64 .apk`，macOS `.pkg` 按需补发）
- **隐私说明**：[PRIVACY.md](PRIVACY.md)（默认不联网、本地加密词库、密码框自动停学）
- **开源协议**：[GNU General Public License v3.0](LICENSE) · [第三方许可声明](THIRD_PARTY_NOTICES.md)

> **关于更新**：单机默认完全不联网，也不会在后台悄悄检查更新。需要升级时，欢迎不定期回 [Releases](https://github.com/haloka/manongime/releases) 或[官网](https://ime.socie.link)看一眼～

---

## 支持平台与定位

| 平台 | 支持级别 | 构建与发版 | 说明 |
| --- | :---: | :---: | --- |
| **Windows 11（x64）** | **一级支持** | 自动 CI + 自动发版 `Setup.exe` | 主力桌面端：原生 TSF + 独立引擎进程，内置完整词库、3-gram 语言模型与 29.5M 本地神经重排 |
| **Android 16**（兼容 Android 9+） | **一级支持** | 自动 CI + 自动发版 `arm64 .apk` | 主力移动端：支持 26 键 / 九宫格 T9 与 16 KB 页大小对齐，内置完整离线词库与 3-gram 语言模型，可选配对电脑借用神经重排算力 |
| **macOS Latest**（当前 macOS 26） | **次级支持** | 独立手动 CI / Release `.pkg` | 原生 `InputMethodKit` + SwiftUI + 本地神经重排；因托管构建机配额限制，改为独立工作流按需手动补发通用包 |
| **iOS** | **暂不支持** | — | 暂未支持 |

- **只做全拼**：专注把**全拼**（含常用简拼、移动端九宫格 T9、中英混输、模糊音与容错纠错）打准、把资源占用压低；**双拼、五笔不在规划内**。
- **离线即用 + 可选协同**：Windows 端内置完整词库与 29.5M 本地神经重排，纯离线即有高精度；Android 端内置同源离线词库与 3-gram 词转移模型（为省电省内存默认不含 ONNX 神经模型），日常离线可用，配对电脑后可借用电脑端神经重排进一步提升长句准确率并同步词频。

---

## 界面预览

### 输入过程

![整句拼音输入与悬浮状态栏](docs/screenshots/typing-sentence.png)

*整句输入与悬浮状态栏（奶油宇宙 · 浅色 / 霞鹜文楷）*

| 深色模式 · 横排候选与中英混输（霜蓝深色） | 不抢空格的下一词联想（素色浅色） |
| :---: | :---: |
| ![深色横排候选与中英混输](docs/screenshots/typing-dark-horizontal.png) | ![不抢空格的下一词联想](docs/screenshots/typing-next-word.png) |

![4 套内置皮肤深浅双色一览](docs/screenshots/skins-showcase.png)

*4 套桌面内置皮肤（奶油宇宙、素色、霜蓝、墨白）的浅色与深色模式，候选框与状态栏配色统一（Android 端另增「软糖手绘」皮肤）*

### 原生设置窗口

| 常规设置 | 外观与候选 |
| :---: | :---: |
| ![常规设置](docs/screenshots/settings-general.png) | ![外观与候选](docs/screenshots/settings-appearance.png) |
| 简繁切换、防误触 `Shift`、打字纠错与模糊音 | 边调边看、多套皮肤、深浅色与字体缩放 |

| 工具条与测速 | 学习与记录 |
| :---: | :---: |
| ![工具条与测速](docs/screenshots/settings-toolbar.png) | ![学习与记录](docs/screenshots/settings-privacy.png) |
| 状态栏开关与今日打字测速 | 本地加密词频撤回 / 清空，不传云端 |

---

## 核心特性

- **100% 开源合规洁净底座与 29.5M 本地神经重排**：
  - 全量语料通过开源许可双检审计（严格兼容 `GPL-3.0-only`，零网文、零非商业受限语料），配备清尾词库、带 `<eos>` 句末闭合转移的 `lattice-lm.bin` 以及 29.5M 参数（8 层 × 512 维）INT8 本地神经重排模型，纯 CPU 离线推理仍保持逐键 P50 约 `2.8 ms`。
- **地道口语中文、上下文消歧与容错**：
  - 结合口语搭配、前后文双向消歧与右边界闭合（自动区分句末「吧」与句中处置「把」、保护长短句单字尾、防黏着词截胡）；
  - 支持三层 `u/v` 通用容错、邻键/漏键与短串碎片软纠错、模糊音以及有界子词级个人学习，跨端选词习惯稳定不霸榜。
- **为写代码顺手打磨的细节**：
  - **多段中英混输**：基于 26 路前缀字典树（Trie）与上下文消歧，支持全小写整句混输（`bagithubshangdedongxixiazaixialai` → `把GitHub上的东西下载下来`、`conggithubxiazaiapi` → `从GitHub下载API`）及按 `Shift` 敲 `baGitHub...` / `baOpenAI...` 驼峰续接，同时守住纯中文整句零误拆。
  - **防误触 `Shift` 与 `im-select` 兼容**：只认短按单独切中英，长按或组合操作不误切；遵循标准 `ImmSetOpenStatus`，Vim / VS Code 切回 Normal 模式稳稳回英文。
  - **数字后自动半角标点**：中文模式下敲完数字接 `.`、`:`、`/` 自动出半角，打版本号、IP、时间与分数（`3.14`、`12:30`、`1/2`）无需反复切英文；支持结构化上下文标点修正且单次 `Backspace` 原子还原。
- **独立旁路层（零污染常规现代输入）**：
  - **古典文学旁路（`cnime-classics.bin`）**：严格收录公有领域古籍，支持 `/sc` 检索与按作者筛选（如 `/sclibai`）、名句自然拼音输入带内联出处，以及名句上屏后通过 `空格` / `Tab` 快捷续写下一句，不抢常规现代词首选。
  - **`/` 斜杠符号、Emoji、颜文字与动态伴随**：内置 799 条希腊字母、数学/逻辑符号、物理单位、上下标、序号、常用 Emoji 与颜文字（支持 LaTeX 助记码如 `/alpha`、`/Delta`、`/R`、9 类分组速查、`/uXXXX` 码点及自定义短语）；正常拼音也会在后置槽位伴随给出符号/表情/算式提示；另支持 20 个单声母首音快速召回，连按 `//` 或按 `\` 照常出顿号 `、`。
  - **不抢空格的下一词联想**：仅给出 1 条高置信度联想，不抢空格、回车和数字键，按 `Tab` 一键上屏或继续输入自动消失。
- **跨端原生体验**：
  - **Windows 11（一级支持）**：极简静态链接 TSF 外壳（`MaNongImeTip.dll`）与独立引擎进程（`MaNongImeHost.exe`）分离运行，更新词库/皮肤无需关闭前台软件，引擎异常自动降级，支持 DirectWrite 彩色 Emoji 渲染与 DPAPI 本地加密学习。
  - **Android 16（一级支持，兼容 Android 9+）**：支持 26 键与九宫格 T9（T9 防碎拼解码 + 左侧音节锁定）、5 套皮肤（含移动端专属「软糖手绘」）、三档键盘高度、符号/表情/颜文字面板、候选注音、单次退格撤回、OpenCC 简繁切换、自定义短语、`Keystore` 硬件加密学习、4 页签设置页与内置 `>_ 试打` 演练场；词库从 APK 原地 `mmap` 零拷贝映射且全量满足 16 KB ELF 页对齐，详见 [`projects/cnime/platforms/android/README.md`](projects/cnime/platforms/android/README.md)。
  - **macOS Latest（次级支持）**：原生 `InputMethodKit` + SwiftUI 设置窗口、Apple Silicon 内置 ONNX Runtime 重排与钥匙串 `AES-256-GCM` 加密，支持 macOS 26 玻璃效果，详见 [`projects/cnime/platforms/macos/README.md`](projects/cnime/platforms/macos/README.md)。
- **隐私隔离与可选后量子多端协同（默认关闭）**：
  - 碰到密码框、PIN 框自动进入物理隐私模式（`SAFE-001`）：全面停止个人学习写入、关闭联想/旁路并在移动端物理断网。
  - 可选开启手机与电脑端多端协同，基于 `ML-DSA-87` + `ML-KEM-1024 + AES-256-GCM`（QUIC）端到端加密，支持扫码配对、L0 局域网发现、跨网账号离线凭证、信令 WebSocket、3 路 Happy Eyeballs 建连、NAT 打洞与多节点中继；用于手机借用电脑端神经重排算力、CRDT 个人词频同步与可选加密剪贴板，解绑即时撤销；中继与信令仅负责握手与密文转发，无法解密任何输入内容。

---

## 近期主要更新

- **洁净 29.5M 神经底座上线（`data-2026.12.28`）**：完成全量语料 100% `GPL-3.0-only` 合规审计与重编，升级 `<eos>` 闭合 `lattice-lm.bin` 与 29.5M INT8 `primary-neural.onnx`；冻结评测集 6 场景均分 Top-1 由 `74.24%` 提升至 **`77.41%`（`+3.17 pp`）**，样本加权 Top-1 达 **`84.94%`（`+2.63 pp`）**。
- **Android 16 晋升一级支持并接入自动发版**：GitHub Release 自动构建并校验 16 KB 页对齐的 `arm64` APK；补齐九宫格 T9 防碎拼解码与布局交互、4 页签设置页 + `>_ 试打` 演练场、5 套皮肤（含「软糖手绘」）及 APK 原地零拷贝 `mmap` 加载。
- **古典文学旁路与地道口语消歧落地**：新增独立 `cnime-classics.bin`（`/sc` 检索 + 名句内联出处 + 空格/Tab 续句）、地道口语搭配与右边界闭合、三层 `u/v` 通用容错、有界子词级个性化学习以及结构化上下文标点修正。
- **跨网后量子多端协同升级**：落地云端离线凭证、信令 WebSocket、L0 局域网发现、NAT 穿透直连与多节点中继路由（`relay-map.json`），加固全链路 PQC 认证、解绑撤销与密码框隐私边界。
- **工作流与平台分级调整**：CI 与 Release 主流水线聚焦 Windows 11 与 Android 16 自动构建验证；macOS Latest 拆分为独立手动工作流按需发版，避免托管构建机排队阻塞主线发布。

---

<!-- BENCHMARK:START -->
## 评测基线与版本演进

> 基于冻结的 `release-baseline-v1` 离线评测集（共 **7,536** 条拼音句/词用例 + **300** 句 **5,249** 次逐键按键流），在纯 CPU 离线模式、关闭个人词频学习下通过 Windows Named Pipe IPC 端到端实测。后续每次发版或补充语料后，均以 `v0.9` 为基线做同口径对比。

### 版本演进对比（以 `v0.9` 为基线）

| 版本 | 词库 / 模型包 | 6 场景均分 Top-1 | 通用精确 Top-1 | 互联网长句 Top-1 | 技术文档 Top-1 | 逐键响应 P50 / P95 | 整句解码 P50 / P95 | 备注 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| **v0.9**（基线） | `data-2026.12.11` | 74.24% | 77.90% | 64.83% | 89.42% | 1.84 / 9.21 ms | 2.68 / 13.31 ms | 初始冻结评测基线（5.3M 神经） |
| **当前主线** | `data-2026.12.28` | **77.41%** | **78.96%** | **68.25%** | **91.93%** | 2.77 / 13.33 ms | 6.97 / 20.40 ms | 100% GPL-3.0 洁净底座 + 29.5M INT8 神经 |

### 当前主线分项明细（`data-2026.12.28` · 29.5M INT8 洁净底座）

| 测试场景 | 样本数 | Top-1 首选率 | Top-3 前三率 | 较 `v0.9` 变化 | 整句 IPC P50 / P95 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 通用精确输入 | 846 | **78.96%** | 85.82% | +1.06 pp | 10.03 / 23.21 ms |
| 重复键容错 | 352 | **62.50%** | 67.33% | +3.69 pp | 13.21 / 24.84 ms |
| 技术文档留出集 | 4,860 | **91.93%** | 97.37% | +2.51 pp | 5.87 / 11.01 ms |
| 互联网实时长句 | 1,200 | **68.25%** | 79.17% | +3.42 pp | 13.36 / 27.07 ms |
| 日常口语与研发短语 | 118 | **82.20%** | 94.07% | +0.84 pp | 4.92 / 10.25 ms |
| 用户反馈回归集 | 160 | **80.62%** | 93.75% | **+7.50 pp** | 8.78 / 21.93 ms |
| **6 场景等权均分 / 样本汇总** | **7,536** | **77.41%**（样本加权 **84.94%**） | **86.25%**（样本加权 **91.64%**） | **+3.17 pp**（加权 **+2.63 pp**） | **6.97 / 20.40 ms** |

### 输入响应延迟与资源占用（Named Pipe IPC 端到端实测）

| 指标 | P50（中位数） | P95 | P99 | ≤ 45 ms 达标率 | 说明 |
| --- | ---: | ---: | ---: | ---: | --- |
| 逐键输入响应延迟（IPC 往返） | **2.77 ms** | **13.33 ms** | **21.14 ms** | 99.98% | 300 句 · 5,249 次按键逐键回放（3 轮中位数） |
| 整句完整解码延迟（纯引擎） | 6.87 ms | 20.30 ms | 28.57 ms | 99.92% | 6 个公开场景全部 7,536 句完整拼音解码 |
| 整句完整解码延迟（IPC 往返） | 6.97 ms | 20.40 ms | 28.67 ms | 99.92% | 含 Named Pipe 序列化与宿主往返全链路耗时 |

- **实测环境**：12th Gen Intel(R) Core(TM) i7-12700F · Windows 11 x64（Build 26200）· 纯 CPU 离线推理 · 关闭个人词频学习（冷热隔离宿主）。
- **资源占用与包体**：宿主空闲私有提交 **107.40 MiB**（空闲工作集 218.14 MiB，全量压测峰值工作集 249.83 MiB）；数据包 `data-2026.12.28` 压缩传输体积 **72.98 MiB**（解压后 14 项词库、语言模型、29.5M INT8 神经重排与旁路资产合计 140.27 MiB）。
- **仓库边界**：评测语料与复现脚本归档于内部私有研发仓且已纳入训练排除过滤器，公开仓仅保留评测结果。
<!-- BENCHMARK:END -->

---

## 安装与上手

### 1. Windows 11（x64 · 一级支持）

1. 去 [GitHub Releases](https://github.com/haloka/manongime/releases) 下载最新的 `MaNongIme-*-Windows-x64-Setup.exe`。
2. 双击即可完成安装——安装包已内置词库、模型与运行环境，无需额外安装 PowerShell 或 VC++ 运行库；默认字体可选**霞鹜文楷**、**思源黑体**或直接用系统自带的**微软雅黑**（纯离线安装选微软雅黑即可），装好后可在设置里随时更换本机中文字体。
3. 装完按 `Win + 空格` 切到「当码农想要个输入法」即可打字；卸载直接在系统「设置 → 应用」中完成。

> **关于 Windows SmartScreen 拦截提示**：个人开源项目未购买商业 EV 签名证书，首次运行可能会弹出「Windows 已保护你的电脑」。所有安装包均由 [GitHub Actions](https://github.com/haloka/manongime/actions/workflows/release.yml) 从公开源码自动编译，并附带 `SHA256SUMS.txt` 校验文件；核对哈希后点「更多信息 → 仍要运行」即可，也可以按下方步骤自行编译。

### 2. Android 16（兼容 Android 9+ · 一级支持）

1. 去 [GitHub Releases](https://github.com/haloka/manongime/releases) 下载自动构建的 `MaNongIme-*-android-arm64*.apk`（支持 16 KB 页大小，内置完整离线词库与 3-gram 语言模型），安装前可核对 `SHA256SUMS-android.txt`。
2. 安装后打开应用，按顶部两步引导启用输入法并切为当前键盘即可使用；支持 26 键 / 九宫格 T9 随时切换，也可进入「协同」页扫码配对电脑端借用 29.5M 神经重排算力与同步个人词频。
3. 若 APK 文件名含 `-adhoc`（未使用固定发布签名密钥），覆盖升级前需先卸载旧版；自行构建和架构细节见 [`projects/cnime/platforms/android/README.md`](projects/cnime/platforms/android/README.md)。

### 3. macOS Latest（次级支持）

1. macOS 安装包由独立手动工作流按需补发；若对应 Release 页面已附带 `MaNongIme-*-macOS.pkg`（Apple Silicon 与 Intel 通用包），先核对 `SHA256SUMS-macos.txt` 哈希后双击安装（未公证时可在「系统设置 → 隐私与安全性」点「仍要打开」）。
2. 在「系统设置 → 键盘 → 输入法」中添加「码农输入法」即可使用；源码编译、升级与卸载细节见 [`projects/cnime/platforms/macos/README.md`](projects/cnime/platforms/macos/README.md)。

### 4. 常用按键速查（桌面端）

| 操作 | 按键 / 方式 |
| --- | --- |
| 切换中 / 英文 | 短按 `Shift`（打字中途按 `Shift` 会把拼音直接上屏并切英文，可在设置里改） |
| 选词上屏 | `空格`（首选）或数字键 `1`–`5` |
| 候选翻页 | `-` / `=` 或 `PageUp` / `PageDown`（可在设置里换） |
| 敲出的字母直接上屏 / 清空 | `Enter` 原样上屏 / `Esc` 清空当前拼音 |
| 理科符号 / Emoji / 颜文字 | 中文空闲按 `/` 输助记码或分类（如 `/alpha`、`/sum`、`/xl`、`/bq`、`/ywz`、`/u221a`）；连按 `//` 或按 `\` 出顿号 `、` |
| 古典诗词检索 / 名句续句 | 按 `/sc` 或 `/sc<作者>`（如 `/sclibai`）检索；名句上屏后出现「续句」提示时按 `空格` 或 `Tab` 续写下句 |
| 手动隔开音节 | 撇号 `'`（比如 `xi'an`） |
| 下一词联想选词 | 字上屏后按 `Tab` 一键上屏（或鼠标点选），`Esc` 关掉，继续打字自动消失 |
| 切全半角标点 / 简繁输出 | 点悬浮状态栏按钮，或右键任务栏 / 菜单栏的输入法图标 |

---

## 仓库结构

- `projects/cnime/` — Rust 输入法共享核心引擎、Windows 11 TSF 文本服务、进程外宿主、单文件安装包与测试脚本（内部研发文档见 [`projects/cnime/README.md`](projects/cnime/README.md)）。
- `projects/cnime/platforms/android/` — 一级支持的 Android 软键盘客户端（26 键 / 九宫格 T9、Kotlin UI、UniFFI 与后量子多端协同）。
- `projects/cnime/platforms/macos/` — 次级支持的 macOS 原生 `InputMethodKit` 宿主、SwiftUI 设置窗口与打包脚本。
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
