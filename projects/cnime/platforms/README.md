# CNIME Platform Adapters

每个平台目录只负责把 CNIME Core 接入操作系统输入框架、绘制候选 UI、管理平台进程
生命周期并生成安装包。平台适配器不得复制拼音解析或排序逻辑。

计划边界：

```text
platforms/
├─ windows/                  # 已实现：TSF/COM + Win32 + 每用户宿主
├─ apple/                    # 未来
│  ├─ shared/               # Swift/Rust 桥接与可共享视图模型
│  ├─ macos/                # InputMethodKit 输入法
│  └─ ios/                  # Custom Keyboard Extension
├─ android/                  # InputMethodService + Kotlin/JNI
└─ linux/                    # IBus/Fcitx5 adapter + distro packaging
```

未开始的平台不创建空工程或假接口。第二个平台接入时，先以现有 Core API 做一次真实
适配；只有两端都需要的抽象才提升为稳定跨平台接口。

