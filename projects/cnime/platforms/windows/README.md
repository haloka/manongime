# CNIME for Windows

当前目标为 Windows 11 x64。此目录包含：

- `crates/ime-tip-windows`：进程内 TSF COM DLL 与候选窗；
- `crates/ime-host-windows`：每用户后台增强宿主；
- `crates/ime-ipc-protocol`：当前 Windows TIP/宿主线路协议；
- `crates/ime-ipc-windows`：命名管道、安全描述符和身份校验；
- `tools/cnime-tipctl`：注册、注销、安装状态和诊断；
- `tools/cnime-ipc-probe`：独立 IPC 组件验收探针。
- `tools/cnime-tip-worker-probe`：复用 TIP worker 代码的队列、deadline、Health 和有界
  停止验收探针。
- `tools/cnime-ipc-fault-host`：仅供组件/真实降级验收的坏帧、超时、断线和崩溃宿主；
  原始帧注入由独立 Cargo feature 隔离，不进入正式 host/TIP API。

`ime-ipc-protocol` 暂留在 Windows 平台层，因为现有宿主拓扑由 TSF 的进程内限制驱动。
只有其他平台也采用同一协议并通过兼容性测试后，才把它提升到 Core。

产品级安装、验收和语料工具仍由 `projects/cnime/scripts` 统一编排，避免平台脚本自行
猜测仓库根目录或重复构建策略。
