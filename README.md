# 当码农想要个输入法（MaNongIme）

[![CI](https://github.com/haloka/manongime/actions/workflows/ci.yml/badge.svg)](https://github.com/haloka/manongime/actions/workflows/ci.yml)
[![Release](https://github.com/haloka/manongime/actions/workflows/release.yml/badge.svg)](https://github.com/haloka/manongime/actions/workflows/release.yml)
[![最新版本](https://img.shields.io/github/v/release/haloka/manongime?include_prereleases&label=%E6%9C%80%E6%96%B0%E7%89%88%E6%9C%AC)](https://github.com/haloka/manongime/releases)
[![开源协议: GPL-3.0](https://img.shields.io/badge/%E5%BC%80%E6%BA%90%E5%8D%8F%E8%AE%AE-GPL--3.0-blue.svg)](LICENSE)
[![第一级支持: Windows 11 x64 | macOS 26](https://img.shields.io/badge/%E7%AC%AC%E4%B8%80%E7%BA%A7%E6%94%AF%E6%8C%81-Windows%2011%20x64%20%7C%20macOS%2026-0078D6)](#%E6%94%AF%E6%8C%81%E8%8C%83%E5%9B%B4%E4%B8%8E%E5%AE%9A%E4%BD%8D)
[![输入方案: 只做全拼](https://img.shields.io/badge/%E8%BE%93%E5%85%A5%E6%96%B9%E6%A1%88-%E5%8F%AA%E5%81%9A%E5%85%A8%E6%8B%BC-D14722)](#%E6%94%AF%E6%8C%81%E8%8C%83%E5%9B%B4%E4%B8%8E%E5%AE%9A%E4%BD%8D)

**不联网，照样打得准。**

用 Rust 写的开源中文**全拼**输入法，**第一级支持 Windows 11 x64 和 macOS 26**。特点很直接：**打得更准、占资源少、电脑端完全脱机就能用**——没广告弹窗、不传云端数据、没后台全家桶；也不用折腾配置文件，双击安装包就能打字。手机端（Android）属于第二级支持，想达到电脑端的准确度需要和电脑配对。

- **官网首页**：<https://ime.socie.link>
- **下载安装**：[GitHub Releases](https://github.com/haloka/manongime/releases)（自动打包发布 Windows `Setup.exe` 与 macOS 26 `.pkg`，自带完整词库和重排模型）
- **隐私说明**：[PRIVACY.md](PRIVACY.md)（默认不联网、本地加密词库、密码框自动停学）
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

*4 套内置皮肤（奶油宇宙、素色、霜蓝、墨白）的浅色与深色模式，候选框与状态栏配色统一*

### 原生设置窗口

| 常规设置 | 外观与候选 |
| :---: | :---: |
| ![常规设置](docs/screenshots/settings-general.png) | ![外观与候选](docs/screenshots/settings-appearance.png) |
| 简繁切换、防误触 `Shift`、打字纠错与模糊音 | 边调边看、4 套皮肤、深浅色与字体缩放 |

| 工具条与测速 | 学习与记录 |
| :---: | :---: |
| ![工具条与测速](docs/screenshots/settings-toolbar.png) | ![学习与记录](docs/screenshots/settings-privacy.png) |
| 状态栏开关与今日打字测速 | 本地加密词频撤回 / 清空，不传云端 |

---

## 为什么做这个输入法？

- **受够了商业输入法的弹窗和上报**：默认不开端口、不发任何网络请求，没有热词弹窗、皮肤商城，也不收集你打的字。
- **想要开源放心，又懒得折腾 Rime 配置**：自带词库、重排模型和 4 套皮肤，装上就能顺手打字，不用写 YAML、配方案，也不用满世界找词库。
- **比系统自带拼音更懂写代码**：只做全拼，带常用简拼、中英混输、`/` 斜杠速输理科符号与表情、OpenCC 词级简繁转换、邻键/漏键纠错和模糊音，还补了不少开发和海外生活常用的专有名词。

## 支持范围与定位

| 支持级别 | 平台 | 维护说明 |
| --- | --- | --- |
| **第一级支持（主力维护）** | **Windows 11 x64**、**macOS 26** | 自动打包发版，发现 Bug 及时修 |
| **第二级支持（实验性）** | **Android** | 还不稳定、Bug 修得慢、**不参与自动发版**，只能自己拉源码编 APK |

- **只做全拼**：主打**全拼**（带常用简拼、中英混输和纠错），**双拼、五笔不在支持路线里**，专心把全拼打准、把内存占用压下来。
- **电脑脱机 vs 手机配对**：**打得更准、资源占用低、完全脱机就能用**说的是电脑端（Windows 11 / macOS 26），安装包里自带完整词库和本地神经重排模型；手机端为了省空间省电没塞大模型，脱机只能用基础词库，**想达到电脑端的准确度，需要和电脑配对借用算力**。

## 核心特性

- **电脑端默认完全脱机**：拼音切分、整句解码、候选重排、下一词联想和个人词库学习全在本机跑，不调云端接口，也不传后台统计。
- **桌面双端原生实现**：
  - **Windows 11**：极简的静态链接 TSF 外壳（`MaNongImeTip.dll`）和独立引擎进程（`MaNongImeHost.exe`）分开跑；更新词库、换皮肤不用关 VS Code、Chrome 或记事本，引擎出问题自动降级，不卡死前台软件。
  - **macOS 26**：原生 `InputMethodKit` + SwiftUI 设置窗口，Apple Silicon 自带 ONNX Runtime 重排、钥匙串 `AES-256-GCM` 加密，支持 macOS 26 玻璃效果，详见 [`projects/cnime/platforms/macos/README.md`](projects/cnime/platforms/macos/README.md)。
- **为写代码顺手改的细节**：
  - **更懂代码的中英混输**：全小写整句连打（如 `bagithubshangdedongxixiazaixialai` → `把GitHub上的东西下载下来`、`conggithubxiazaiapi` → `从GitHub下载API`）、单字介词/动词接技术词（`把/在/从/用/做` + `GitHub/Rust/PPT/macOS`）、句首英文，以及按 `Shift` 敲 `baGitHub...` / `baOpenAI...` 驼峰大小写续接都能一气呵成，同时保证纯中文整句零误拆。
  - **防误触 `Shift` 切中英**：只认 300ms 内的单独短按，长按 `Shift` 或 `Shift+点击/滚轮` 不会误切，也能设成只认左或右 `Shift`。
  - **兼容 `im-select` 等编辑器插件**：按系统标准读写输入法开关（`ImmSetOpenStatus`），切回 Vim / VS Code Normal 模式稳稳变回英文。
  - **数字后自动半角标点**：中文状态下敲完数字紧跟 `.`、`:` 或 `/` 自动出半角，打小数、版本号、IP 地址、时间和日期/分数（如 `3.14`、`12:30`、`1/2`）不用来回切英文，也不会误进 `/` 符号模式。
  - **`/` 斜杠速输理科符号、Emoji 与颜文字（外加单声母首音快速召回）**：中文状态下按主键盘 `/` 就能直接敲 LaTeX 助记码（如 `/alpha` → `α`、`/sum` → `∑`、`/partial` → `∂`、`/in` → `∈`、`/R` → `ℝ`、`/x2` → `²`、`/100` → `💯`、`/sup1` → `¹`、`/xh10` → `⑩`，区分大小写如 `/delta` `δ` 与 `/Delta` `Δ`）、9 类分组速查（`/xl` 希腊字母、`/sx` 数学、`/lj` 逻辑集合、`/dw` 单位、`/jt` 箭头、`/sup` `/sub` 上下标、`/xh` 序号、`/bq` 表情、`/ywz` 颜文字）、Unicode 十六进制码点（`/u221a` → `√`、`/u1f680` → `🚀`）以及 `/` 开头的自定义短语；正常打全拼（如 `xiaoku` → `😂`、`sheshidu` → `℃`、`fanzhuo` → `(╯°□°)╯︵ ┻━┻`）也会在第 4–5 位顺手带上伴随符号或表情，不抢前 3 个汉字词。连按 `//` 或按 `\` 照常直接出顿号 `、`，`/var/` `/target/` 等路径直通不误切；另有 20 个单声母首音快速预览召回（`d` + `空格`/标点直接出 `的`，`Tab` 切入候选选词、`p20`/`gRPC`/`c+` 保持原样英文代码）。
  - **不抢空格的下一词联想**：字上屏后不抢空格和回车，按主键盘数字 `1`–`5` 或鼠标点选续写，`PageUp`/`PageDown` 翻页，`Esc` 关掉。
  - **其他小功能**：支持撇号 `'` 手动分词（如 `xi'an`）、自定义短语（含 `/myeq` 等斜杠短语）、按软件记住中英文状态，以及可选的悬浮状态栏和打字测速板。
- **4 套皮肤，深浅色跟着系统走**：自带**奶油宇宙、素色、霜蓝、墨白**四套皮肤，都有浅色和深色，候选框与状态栏配色统一。
- **本地加密学习，密码框自动装瞎**：个人词频和自造词全存在本机（Windows 用 DPAPI 存在 `%LOCALAPPDATA%\MaNongIme`，macOS 用钥匙串加密存在 `~/Library/Application Support/MaNongIme`）；碰到密码框、PIN 框自动停止学习，设置里随时能撤回或一键清空。
- **可选后量子多端协同（默认关闭）**：主要给仓库里的 Android 客户端配对电脑用——**让手机借电脑算力打得更准**，顺带同步个人词频（CRDT 合并）和可选加密剪贴板。两台设备通过 `ML-DSA-87` + `ML-KEM-1024 + AES-256-GCM`（QUIC）直接连；`imehub.socie.link` 只负责配对握手，不转发也不保存你打的任何字。

## 本版本主要提升

- **理科符号、Emoji 与颜文字双通道输入**：
  - 新增 `/` 斜杠符号模式：内置 799 条希腊字母、微积分/线性代数/逻辑集合符号、物理单位、上下标、序号、常用 Emoji 与单行颜文字，支持 LaTeX 助记码（含 `/delta` `δ` / `/Delta` `Δ`、`/R` `ℝ` 等大小写区分）、`/xl` `/sx` `/lj` `/dw` `/jt` `/sup` `/sub` `/xh` `/bq` `/ywz` 分类速查、`/uXXXX` Unicode 码点直输及 `/` 开头自定义短语；连按 `//` 即出顿号 `、`、数字后 `1/2` 保持半角、未主动选词时的 `/usr/` `/var/` `/target/` 等路径自动原样直通、含数字续写编码（`/100` `/sup1` `/xh10` 等）智能避让数字选词；
  - 新增 20 个单声母首音快速召回（`b p m f d t n l g k h j q x z c s r y w`）：按单个声母即预览高频汉字（`空格`/中文标点直出首位，`Tab` 或 `'` 切入数字选词，隔离式 `init:<ch>` 个人习惯记忆），同时保障 `p20`/`gRPC`/`c+`/`c*` 等字母数字代码输入零误触发；
  - 新增拼音伴随符号与表情：无纠错精确命中读音时在第 4–5 位附带符号/Emoji/颜文字候选（并支持个人选择记忆），独立旁路不污染整句解码与下一词预测，在 **7,536** 句冻结评测基线上实现 **0.00% 回归**，密码框自动禁用，繁体（OpenCC `S2t`）下保持符号与颜文字原样不变；
  - Windows 候选框支持 DirectWrite 彩色 Emoji（COLRv1 / COLRv0）渲染，Windows 与 macOS 设置页同步新增「符号与表情候选」「斜杠 `/` 快捷符号」独立开关。
- **中英混输引擎全面升级**：
  - 重构为基于 26 路前缀字典树（Trie）的多段中英混合切分格，结合中英邻字互信息（PMI）与词级语言模型联合消歧，扫描零堆分配、解码延迟更低；
  - 补齐单音节中文岛（如 `bagithubshangdedongxixiazaixialai` → `把GitHub上的东西下载下来`、`zaigithubshang` → `在GitHub上`）、句首英文（`githubshangdedongxi` → `GitHub上的东西`）、句尾渐进混输（`zuoppt` → `做PPT`）、单句多技术词（`conggithubxiazaiapi` → `从GitHub下载API`）及首段混合前缀候选；
  - 支持按 `Shift` 输入大写字母后的驼峰/专名跨段无缝续接（如 `baGitHubshang...`、`baOpenAI...`），修复前文技术词上下文唤醒与重排保位，在 **7,536** 条冻结评测基线上零回归。
- **macOS 26 晋升第一级原生支持**：
  - 原生 `InputMethodKit` 宿主与 SwiftUI 7 页设置窗口正式纳入自动发版（通用 `.pkg` 安装包），Apple Silicon 内置 ONNX Runtime 本地神经重排与钥匙串 `AES-256-GCM` 个人词库加密；
  - 补齐 `Shift+字母` 行内大写混输、小键盘数字透传、75%–200% 界面缩放与多显示器混合 DPI 自适应、状态栏与设置实时同步、打字测速动效及逐键唯一解码代际的个人词频/自造词学习闭环。
- **跨端可靠性与体验打磨**：
  - 修复 Windows 覆盖重装时切换横版/竖版候选排列不生效的问题；
  - 完善个人词库快照原子恢复、跨进程文件锁重试与落盘刷写（`fsync`）可靠性，并同步换新官网（<https://ime.socie.link>）界面与实机预览。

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

1. 去 [GitHub Releases](https://github.com/haloka/manongime/releases) 下载最新的 `Setup.exe`。
2. 双击就能装好——安装包自带词库和运行环境，不用额外装 PowerShell 或 VC++ 运行库；默认字体可选**霞鹜文楷**或**思源黑体**（本机没有的话安装时会校验 SHA-256 自动下载，想完全断网安装改选微软雅黑就行）。装好后在设置里也能随便换本机已有的中文字体。
3. 装完按 `Win + 空格` 切到「当码农想要个输入法」就能打字；不想用了直接在系统「设置 → 应用」里卸载。

> **关于 Windows SmartScreen 拦截提示**：个人开源项目没买很贵的商业 EV 签名证书，首次运行可能会弹出「Windows 已保护你的电脑」。所有安装包都由 [GitHub Actions](https://github.com/haloka/manongime/actions/workflows/release.yml) 从公开源码自动编译，附带 `SHA256SUMS.txt` 校验文件；对一下哈希值后点「更多信息 → 仍要运行」就行，不放心也可以按下面步骤自己编译。

### 2. 安装（macOS 26）

1. 去 [GitHub Releases](https://github.com/haloka/manongime/releases) 下载自动构建的 `MaNongIme-*-macOS.pkg`（Apple Silicon 与 Intel 通用包）。
2. 如果安装包没走 Apple 公证，先对一下 `SHA256SUMS-macos.txt` 哈希，双击安装被拦时到「系统设置 → 隐私与安全性」点「仍要打开」。
3. 到「系统设置 → 键盘 → 输入法」里加上「码农输入法」就能用了；编译、升级和卸载细节见 [`projects/cnime/platforms/macos/README.md`](projects/cnime/platforms/macos/README.md)。

### 3. 常用按键速查

| 操作 | 按键 / 方式 |
| --- | --- |
| 切换中 / 英文 | 短按 `Shift`（打字中途按 `Shift` 会把拼音直接上屏并切英文，可在设置里改） |
| 选词上屏 | `空格`（首选）或数字键 `1`–`5` |
| 候选翻页 | `-` / `=` 或 `PageUp` / `PageDown`（可在设置里换） |
| 敲出的字母直接上屏 / 清空 | `Enter` 原样上屏 / `Esc` 清空当前拼音 |
| 理科符号 / Emoji / 颜文字 | 中文空闲按 `/` 输助记码或分类（如 `/alpha`、`/sum`、`/xl`、`/bq`、`/ywz`、`/u221a`）；连按 `//` 或按 `\` 出顿号 `、` |
| 手动隔开音节 | 撇号 `'`（比如 `xi'an`） |
| 下一词联想选词 | 字上屏后直接按数字键 `1`–`5`（`PageUp` / `PageDown` 翻页，`Esc` 关掉），也能用鼠标点 |
| 切全半角标点 / 简繁输出 | 点悬浮状态栏按钮，或右键任务栏 / 菜单栏的输入法图标 |

### 4. 关于 Android 端（第二级支持 · 实验性）

仓库里带了共用同一套 Rust 核心引擎的 Android 软键盘源码（支持 26 键与九宫格 T9、表情/符号面板、候选注音与扫码配对电脑），详见 [Android 客户端说明](projects/cnime/platforms/android/README.md)。

> **第二级支持说明**：Android 端目前还不稳定，**不自动发安装包**，Bug 修得也没电脑端及时，需要按目录说明自己编译 APK；另外手机端没内置大模型，脱机只能用基础词库，**想达到电脑端的准确度需要和电脑配对**。

---

## 仓库结构

- `projects/cnime/` — Rust 输入法核心引擎、Windows TSF 文本服务、进程外宿主、单文件安装包及测试脚本（内部研发文档见 [`projects/cnime/README.md`](projects/cnime/README.md)）。
- `projects/cnime/platforms/macos/` — 第一级支持的 macOS 26 原生 `InputMethodKit` 输入法宿主、SwiftUI 设置窗口与打包脚本。
- `projects/cnime/platforms/android/` — 第二级支持（实验性）的 Android 软键盘客户端源码。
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
