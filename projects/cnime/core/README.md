# CNIME Core

这里放置可被 Windows、macOS、iOS、Android 和 Linux 共同调用的确定性输入内核。

允许：

- 拼音解析、候选召回与排序接口；
- 输入状态机、上下文和 generation/revision 规则；
- 有界数据结构、词典/模型的稳定格式；
- 不依赖操作系统 UI 的单元测试。

禁止：

- TSF/COM、InputMethodKit、UIKit、Android Framework、IBus/Fcitx 类型；
- HWND、文件描述符、注册表、应用生命周期和安装路径；
- 在按键路径内启动线程、进程或执行无界 I/O。

跨语言调用边界在真正实现第二个平台时再冻结。届时优先暴露窄的 C ABI 或经验证的
UniFFI 接口，不让 Swift/Kotlin 直接依赖 Rust 内部类型。

