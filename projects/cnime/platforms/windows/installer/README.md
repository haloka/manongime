# 单文件 Windows 安装包

Windows 11 x64 离线安装器（GPL-3.0）。安装、卸载和登录后启动都不需要
PowerShell，也不另装 VC++ 运行库：安装器由 Windows 自带的 .NET Framework 4 编译器
`csc.exe` 编成，安装集合自带微软 VC++ 运行库文件和启动器。安装器不重新编译输入引擎，
也不复制用户学习数据、个人设置和运行日志。

## 构建

在产品根目录用 PowerShell 7 执行（只有构建需要 PowerShell）：

1. `./scripts/build-app-local-runtime-install-set.ps1 -BaseInstallSetPath <底包>`：在底包上
   加入静态链接 CRT 的 TIP、启动器 `model-runtime/MaNongImeLauncher.exe` 和 VC++ 运行库文件，
   其余文件逐字节不变；并检查每个 EXE/DLL 的导入都能在系统目录或同目录找到。
2. `./scripts/build-windows-installer.ps1 -InstallSetPath <上一步的集合目录>`：用 Windows
   压缩 API 的 LZMS 打包，先编出不含安装文件的卸载程序，再编出
   `MaNongIme-*-Windows-x64-Setup.exe`。输出在新的 `artifacts/windows-installer/<时间>/`，
   只需把 Setup.exe 交给测试者。加 `-Verify` 会顺带运行 `--verify`。Setup.exe 和卸载程序用
   TIP 的 `app.ico` 作图标。
3. `./scripts/check-windows-installer.ps1 -BuildRoot <上一步的输出目录>`：不安装的验收，见下。

| 源文件 | 内容 |
| --- | --- |
| `Setup.cs` | 入口、界面、安装／卸载流程和失败回滚；构建时填入版本、哈希等常量 |
| `Uninstaller.cs` | 独立无载荷卸载入口，不依赖 `PayloadId`，可与 Rust 二进制同批编译签名 |
| `Machine.cs` | 提权安装部分：Program Files 部署、TSF 注册、`install-state.json`、`engine-current.json` |
| `MachineUninstall.cs` | 提权卸载与共享身份校验（由 `Setup.exe` 与 `Uninstaller.exe` 共用） |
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
  先放进临时目录、自检通过再挪到位，注册失败就恢复原来的注册。
- 当前用户部分：启用 TSF 配置；把输入法加入语言列表（`InstallLayoutOrTip`，不改默认输入法）；
  登录任务 `MaNongImeModelHost` 直接运行启动器（任务计划程序的 COM 接口），启动器拉起 Host，
  等到 Host 报告就绪；开始菜单“当码农想要个输入法 › 设置”；在“已安装的应用”登记卸载入口。
  登录任务只能是窗口程序：注册前检查 PE 子系统，控制台程序一律拒绝，否则每次登录都会弹出
  空白终端窗口（docs/148）。
- 任何一步失败都会回滚：停新 Host，按保存的 XML 恢复启动项，再用恢复的登录任务把原来在跑的 Host 拉起来。
- 不同 generation 拒绝覆盖。卸载程序缓存在 `%LOCALAPPDATA%\MaNongIme\Installer\<版本>\`，
  不含安装文件。卸载保留个人学习数据；被占用的 TIP 文件按原流程提示退出应用后再卸一次。

`MaNongIme.exe` 为设置入口，`model-runtime/MaNongImeHost.exe` 为引擎入口，
`MaNongImeTip.dll` 为注册的 TIP，`MaNongImeControl.exe` 为管理工具。
旧内部文件名保留为逐字节一致的兼容副本，TSF GUID 与 CNIME 协议／schema 不变。

## 验证

`Setup.exe --verify <不存在的输出目录>`：校验整个载荷的 SHA-256，解出全部文件并逐个校验，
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

发布时通过两轮 Authenticode 签名（SignPath Foundation）：先对自有编译的 Rust 二进制与独立
`Uninstaller.exe` 签名，再打包生成 `Setup.exe` 并对其签名；第三方微软 DLL（`onnxruntime.dll` 与
VC++ 运行库）保留原厂签名，不重签。
