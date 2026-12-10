# ime-tip-windows

Windows 11 x64 TSF in-process COM DLL。M0.2 原型在 M0.1 composition 生命线上增加逻辑
候选 UIElement、宿主 Behavior 闭环和非激活 GDI popup。所有 COM、Win32、UTF-16、DLL
导出和 `unsafe` 仅允许存在于该 crate，并必须遵守 `docs/17-m0-1-tsf-lifeline.md` 与
`docs/18-m0-2-candidate-ui.md`。

M0.3c 在每个激活的 TextService 内最多建立一个 `cnime-tip-ipc` worker。TSF owner
thread 只向容量 8 的命令槽做非阻塞投递，并通过仅用于通知的 message-only HWND 接收
私有 token；窗口过程不持有或跨线程调用 COM。连接、握手、Health 和 Cancel 全在 worker
执行，结果槽容量同为 8，过期结果不会进入 owner 路径。Deactivate 先禁用通知，再按
100ms 上限停止；若极端情况下超时，worker 生命周期计数继续阻止 DLL 卸载，线程退出后
才归零。宿主缺失或 bridge 启动失败是可用性降级，不得让 TSF Activate 失败。

MSVC 构建通过 `.def` 将两个标准 OLE loader 导出标记为 `PRIVATE`，并使用
`/NOIMPLIB /NOEXP`：产品只分发由 TSF/OLE 动态加载的 DLL，不生成或分发导入库/导出
辅助文件。链接器诊断不被屏蔽，DLL 导出名称仍由提交门禁使用 `dumpbin` 验证。
