# 当码农想要个输入法 · 官网

网站、窗口及系统输入法列表使用完整中文名；路径、安装包和程序入口简称为 `MaNongIme`。

本目录用于输入法官网开发与可视化设计稿维护，与 `../cnime/` 中的输入法引擎和各端客户端并列维护。

## 域名与设计稿

- **官网地址**：`https://ime.socie.link`
- **PaneLoom 设计稿**：[`design/ime-website.ploom.json`](design/ime-website.ploom.json)（Paper & Ink 原型，含 5 个 Web 分段画板、4 帧 Play Mode 动效与 2 个速查/校验浮层，已通过全状态 DOM 与几何审美双体检）

## 页面结构（5 段式 · 零 JS 纯静态）

单页纯原生 HTML + CSS，没有可执行 JS、没有第三方依赖、不加载任何外部字体或 CDN：

1. **Band 1 · 顶栏、居中首屏与 4 模式打字舞台**：
   - 顶栏含熊猫图标、`当码农想要个输入法 MaNongIme`、`v0.10 开源`、页面锚点、`按键速查`、`GitHub ↗` 与 `立即下载`。
   - 首屏展示产品定位（默认不联网、只做全拼、主力支持 Windows 11 与 macOS 26）、双端下载按钮、纯 CSS（隐藏 radio + `:checked`）实现的 **4 模式切换舞台**（整句输入 / 中英混输 / 符号与表情 / 下一词联想）以及 4 项核心实测数据。
2. **Band 2 · 架构与隐私双模式拓扑**：
   - 使用纯 CSS `<input type="checkbox">` 开关交互预览「默认脱机状态（不开端口 / 零上报）」与「可选后量子加密直连（`ML-DSA-87` / `ML-KEM-1024` / `AES-256-GCM`）」，并明确 `imehub.socie.link` 只管交换连接地址、不存任何文字。
3. **Band 3 · 7,536 句深色实测实验台**：
   - 展示 `release-baseline-v1`（`data-2026.12.11`，7,536 句 + 5,249 次按键）6 类场景 Top-1 / Top-3 对比、45 ms 达标线与 60.76 MiB 内存规格。
4. **Band 4 · 4 套皮肤、4 页原生设置与 6 个写代码细节**：
   - 4 套深浅双色皮肤色板与实机截图、4 张原生设置页截图（含 `settings-toolbar.png` 工具条与测速），以及去重后的 6 个写代码痛点细节卡片。
5. **Band 5 · 分级下载、速查表、SHA-256 与 7 条 FAQ**：
   - 区分第一级支持（Windows 11 x64、macOS 26）与第二级支持（Android 源码实验性），页面直接展开常用按键与 `/` 斜杠符号速查表、SHA-256 校验命令，并通过原生 `<details>` 提供 7 条常见问题。

## 本地预览

无需 Node.js 或构建步骤：

```powershell
cd projects\cnime-website
python -m http.server 4173 --bind 127.0.0.1 --directory site
```

打开 `http://127.0.0.1:4173`。

## 部署

直接把 `site/` 目录交给 Cloudflare Pages 等静态托管服务即可；仅多端设备配对入口跳往独立服务 `https://imehub.socie.link`。
