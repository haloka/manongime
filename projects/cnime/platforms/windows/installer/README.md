# 单文件 Windows 安装包

Windows 11 x64 单文件安装器（GPL-3.0，内置完整引擎与离线词库；安装界面选未安装的开源字体时按需下载并校验 SHA-256）。安装、卸载和登录后启动都不需要
PowerShell，也不另装 VC++ 运行库：安装器由 Windows 自带的 .NET Framework 4 编译器
`csc.exe` 编成，安装集合自带微软 VC++ 运行库文件和启动器。安装器不重新编译输入引擎，
也不复制用户学习数据、个人设置和运行日志。

## 构建

在产品根目录用 PowerShell 7 执行（只有构建需要 PowerShell）：

1. `./scripts/build-app-local-runtime-install-set.ps1 -BaseInstallSetPath <底包>`：在底包上
   加入静态链接 CRT 的 TIP、启动器 `model-runtime/MaNongImeLauncher.exe` 和 VC++ 运行库文件，
   其余文件逐字节不变；并检查每个 EXE/DLL 的导入都能在系统目录或同目录找到。
2. `./scripts/build-windows-installer.ps1 -InstallSetPath <上一步的集合目录> [-Version <版本标签>]`：用 Windows
   压缩 API 的 LZMS 打包，先编出不含安装文件的卸载程序，再编出
   `MaNongIme-<版本>-Windows-x64-Setup.exe`（正式发布流水线传入 Git 标签如 `v2.0.0-alpha`，
   与 macOS/Android 命名统一；本地省略 `-Version` 时默认使用 `yyyy.MM.dd-<payload前12位>`）。输出在新的 `artifacts/windows-installer/<时间>/`，
   只需把 Setup.exe 交给测试者。加 `-Verify` 会顺带运行 `--verify`。Setup.exe 和卸载程序用
   TIP 的 `app.ico` 作图标。
3. `./scripts/check-windows-installer.ps1 -BuildRoot <上一步的输出目录>`：不安装的验收，见下。

| 源文件 | 内容 |
| --- | --- |
| `Setup.cs` | 入口、安装／就地升级／卸载流程和失败回滚；构建时填入版本、哈希等常量 |
| `Uninstaller.cs` | 独立无载荷自愈卸载入口，不依赖 `PayloadId`，可与 Rust 二进制同批独立编译 |
| `InstallerUi.cs` | `Setup.exe` 与 `Uninstaller.exe` 共用的暖纸浅色品牌界面、分段偏好预览与步骤进度页 |
| `Machine.cs` | 提权安装／就地升级／回滚注册：`Program Files` 部署、TSF 注册、`install-state.json`、`engine-current.json` |
| `MachineUninstall.cs` | 提权自愈卸载（含注册表兜底与重启延迟删除）及共享身份校验 |
| `User.cs` | 当前用户部分：Host、登录任务、语言列表、开始菜单、个人数据目录 |
| `Payload.cs` | 载荷格式（每 64 MiB 一块 LZMS，相同文件只存一份）和安装集合校验 |
| `Native.cs` | Win32 调用、JSON、日志 |
| `Packer.cs` | 构建用的打包工具，与安装器共用载荷代码 |
| `InstallerChecks.cs` | 验收用的隔离检查，不进安装包 |

## 安装做什么

正式名称为“当码农想要个输入法”，技术简称 `MaNongIme`。安装目录
`C:\Program Files\MaNongIme`，个人数据 `%LOCALAPPDATA%\MaNongIme`。

- 安装器以当前用户身份运行，只有 Program Files 部署和 TSF 注册这一步用同一个 EXE
  提权执行（`--machine install`），提权部分不碰当前用户的注册表。
- 提权部分直接从安装器里解压，每个文件都对照编进安装器的安装集合清单校验；
  引擎、词库与运行时放进 `versions\<payload_id>\`，而 COM/TSF 注册的 `MaNongImeTip.dll` 按内容哈希
  部署到 `tips\<tip_sha256>\MaNongImeTip.dll`（在 `tips\.staging-*` 内就地暂存以继承
  `ALL APPLICATION PACKAGES` 读取执行权限），与 `versions\<payload_id>\` 解耦：只要 TIP DLL
  字节未变（例如日常词库、模型、皮肤或候选窗口渲染更新），就地升级免换 CLSID 路径、旧桌面进程无需重启
  且新 UI 立即生效。安装包默认选中霞鹜文楷，并可选思源黑体（`Source Han Sans SC`）或系统自带微软雅黑；若用户选择了本机未安装的开源字体，安装器在普通用户态从官方 GitHub / 公共 CDN 按硬编码字节数、文件头与 SHA-256 校验下载，再由提权部分在 `%WINDIR%\Fonts` 内复核哈希后原子部署注册、广播 `WM_FONTCHANGE`，并将对应许可写入 `licenses\<font_id>\OFL.txt`（下载失败支持重试或改用微软雅黑继续离线安装；若本机已装该字体则跳过下载）。
- 旧代目录清理与卸载（`.trash\<guid>\` NTFS 驱逐与去重重启清理）：`RemoveOldVersions`、`RemoveOldTips`、
  回滚及卸载都先用 `EvictDirectoryTree` 将被占用的单个 DLL 移入 `.trash\<guid>\`，立即删光同目录数百 MB
  未锁定的词库与模型文件；安装／卸载启动及收尾调用 `SweepTrash` 清理已释放的墓碑；确实仍被锁死的极小文件
  通过 `ScheduleDeleteOnRebootOnce` 去重写入 `PendingFileRenameOperations`，避免多代升级产生重复条目。
- 当前用户部分：启用 TSF 配置；把输入法加入语言列表（`InstallLayoutOrTip`，不改默认输入法）；
  登录任务 `MaNongImeModelHost` 直接运行启动器（任务计划程序的 COM 接口），启动器拉起 Host，
  等到 Host 报告就绪；开始菜单“当码农想要个输入法 › 设置”；在“已安装的应用”登记卸载入口。
  登录任务只能是窗口程序：注册前检查 PE 子系统，控制台程序一律拒绝，否则每次登录都会弹出
  空白终端窗口（docs/148）。
- 任何一步失败都会回滚：停新 Host，按保存的 XML 恢复启动项，再用恢复的登录任务把原来在跑的 Host 拉起来。
- 安装器支持从旧 generation 直接就地覆盖更新：停用旧版 Host、部署新版本、更新注册并将上一代记录于
  `previous_*`（`previous_version_directory` / `previous_tip_directory`）以便失败回滚，同时保留用户个人学习数据与设置。
  `TipScan` 按 SHA-256 去重识别真正仍持有旧版 TIP 的进程，并将 Windows 外壳/系统宿主（`explorer.exe`、
  `SearchHost.exe`、`TextInputHost.exe` 等）与用户桌面应用分开提示；完成页仅对用户桌面应用提供可选手动
  “优雅重启上述应用”按钮（通过 Windows Restart Manager 先关闭并在替换就绪后自动恢复，永不自动/强杀外壳进程）。
- 卸载程序缓存在 `%LOCALAPPDATA%\MaNongIme\Installer\<版本>\`，不含安装文件；升级时清理同一缓存根目录下的旧版缓存。卸载保留个人学习数据与系统字体（避免影响其他软件并防止系统锁冲突），并清理 `licenses\lxgw-wenkai\OFL.txt` 与 `licenses\source-han-sans\OFL.txt`；若先前因中途中断丢失管理工具，内建 `HKLM` TSF/COM 兜底注销完成清理；若旧 `MaNongImeTip.dll` 仍被桌面应用占用，通过 `.trash\<guid>\` 驱逐其余占用并通过去重 `MOVEFILE_DELAY_UNTIL_REBOOT` 安排重启自动删除，卸载当场即完成，不影响立即重装新版。

`MaNongIme.exe` 为设置入口，`model-runtime/MaNongImeHost.exe` 为引擎入口并自协议小版本 `12` 起托管跨进程候选窗口（DirectWrite/Win32 皮肤渲染与鼠标点击交互，经由按需 `CandidateUi` 管道和共享 `Data` 管道同步），`MaNongImeTip.dll` 为瘦身后的 TSF/IPC 桥与极简纯 GDI 应急候选条（仅在 Host 不可用或高权限 `WS_EX_TOPMOST` 宿主窗口时兜底），`MaNongImeControl.exe` 为管理工具。
旧内部文件名保留为逐字节一致的兼容副本，TSF GUID 与 CNIME 协议／schema 不变。

## 验证

`Setup.exe --verify <不存在的输出目录>`：校验整个载荷的 SHA-256，解出全部文件并逐个校验（包括内置字体许可哈希与字体下载元数据），
检查安装集合，调用词库检查器，试运行启动器、Host 和管理工具（能否加载 VC++ 运行库），
写出 `plan.json` 和 `engine-current.preview.json`。不注册、不停进程、不写用户配置。
退出码 0 才算通过，`setup.log`、`result.json` 留作证据。

`check-windows-installer.ps1` 在此之上：

- `--verify` 写到带中文和空格的路径；对已存在的输出目录必须拒绝；
- 用构建时的常量编出 `InstallerChecks.exe`，在硬链接的隔离安装根上真实走一遍：
  写 `engine-current.json`，用测试任务名注册登录任务、由启动器拉起 Host（测试端点）、
  关闭、按保存的 XML 恢复，以及快捷方式、个人数据目录校验、改动文件后校验报错；
- 与 PowerShell 实现对照：`engine-current.json` 内容、Host 启动参数；
- 结束后核对已安装状态、启动项、语言列表、正在运行的 Host 都没有变。

提权安装、TSF 注册、语言列表增删只在真实安装时执行，验收不覆盖。

打包时，第三方微软 DLL（`onnxruntime.dll` 与 VC++ 运行库）保留原厂微软 Authenticode 签名并做签名校验，不做修改或重签。
