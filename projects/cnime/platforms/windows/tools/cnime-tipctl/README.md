# cnime-tipctl

M0.1 工程 TIP 的开发注册和只读自检工具。它只识别工程 CLSID/profile/category，不设置系统默认输入法。

```powershell
cnime-tipctl self-check --dll C:\absolute\path\ime_tip_windows.dll
cnime-tipctl status [--json]
cnime-tipctl register --dll C:\absolute\path\ime_tip_windows.dll
cnime-tipctl enable-current-user
cnime-tipctl disable-current-user
cnime-tipctl unregister
```

- `self-check`：只读检查 PE x64 和两个 COM 导出。
- `status`：只读查询 64 位 COM 注册、简体中文 profile 的“已注册/默认启用/当前用户启用”状态和两个 TSF category。
- `register`：写入 per-machine 工程注册并启用 profile，使其可由用户在 Windows 输入切换器中选择；它不会激活或设为系统默认输入法。需要管理员终端；重复执行在状态完整时为 no-op。
- `enable-current-user` / `disable-current-user`：只改变调用者自己的 profile 启用状态；不激活、不设默认，也不改 per-machine 注册。安装脚本会在 UAC 子进程返回后自动调用前者，卸载脚本会在 UAC 前调用后者。
- `unregister`：按 category、profile、COM 的反向顺序移除工程注册，需要管理员终端；缺项按已移除处理。

`register` 自带失败回滚：更新失败恢复原 DLL 路径和原 profile/category 状态，首次注册失败恢复为未注册。它会直接拒绝 `target\debug` 和 `target\release` 路径。注册前必须使用绝对 DLL 路径。当前开发签名门仍未关闭，工具会明确报告 `signature=not_verified`。自动测试不得隐式调用 `register` 或 `unregister`。

不要直接注册 `target\release`。使用仓库脚本部署版本化副本：

```powershell
pwsh -File scripts\install-m0-1.ps1
pwsh -File scripts\update-m0-1.ps1
pwsh -File scripts\uninstall-m0-1.ps1
```

安装/更新先在普通用户权限下构建并自检，请求 UAC 完成 per-machine 注册，然后回到原用户启用 profile。DLL 保存到
`C:\Program Files\CNIME-M0.1\versions\<PAYLOAD-SHA256>\`；载荷 ID 同时覆盖 DLL 与管理工具，注册切换成功后保留一个旧版本用于回滚，
仍被宿主加载的旧 DLL 不会被强制删除。卸载先清除 TSF/COM 注册，再删除未锁定版本；若
宿主仍占用 DLL，脚本返回退出码 `3` 并保留 `uninstall-pending.json`，关闭应用或重启后重跑即可。

部署失败且注册状态未知或仍有任一 TSF/COM 残留时，脚本会保留版本化 DLL 和管理工具，
避免出现“注册还在、修复文件已删”的状态。最近一次部署结果写入
`artifacts\m0-1\deploy-last.json`，只包含路径、哈希、时间、结果码和注册布尔状态，不含输入文本。
