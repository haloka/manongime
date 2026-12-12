# 当码农想要个输入法 · 官网

网站、窗口及系统输入法列表使用完整中文名；路径、安装包和程序入口简称为 `MaNongIme`。

本目录用于输入法官网开发，与 `../cnime/` 中的输入法引擎和各端客户端并列维护。

## 域名

官网地址：`https://ime.socie.link`

## 页面结构

单页纯原生 HTML + CSS，没有可执行 JS、没有第三方依赖、不加载任何外部字体或 CDN：

- **顶栏与居中首屏**：
  - 顶栏含熊猫图标、`当码农想要个输入法 MaNongIme`、页面锚点、`GitHub ↗` 与 `立即下载` 按钮。
  - 首屏居中展示产品定位（默认不联网、只做全拼、支持 Windows 11 与 macOS 26）、双端下载按钮，以及纯 CSS（隐藏 radio + `:checked`）实现的 4 张实机截图切换舞台和 4 项核心实测数据。
- **核心特点 Bento 与深色实测区**：
  - 展示代码中英混输、无广告无统计、联想不抢空格、外壳与引擎分进程运行，以及“只做全拼、不做双拼五笔”的定位。
  - 深色实测区列出 `release-baseline-v1`（`v0.9 · data-2026.12.11`，7,536 句 + 5,249 次按键）的首选率、前三率与响应耗时。
- **皮肤、写代码细节、隐私与下载分级**：
  - 4 套深浅双色皮肤截图与原生设置窗口截图。
  - 写代码常用的 6 个顺手细节。
  - 电脑端完全脱机可用 vs 手机配对电脑借用算力（`ML-DSA-87` / `ML-KEM-1024` / `AES-256-GCM` QUIC 直连，`imehub.socie.link` 只管配对不存文字）。
  - 下载区分两级：第一级支持（Windows 11 x64、macOS 26，自动打包发版、有 Bug 及时修）与第二级支持（Android，还不稳定、不自动发包、需自己编 APK），后接 6 条原生 `<details>` 常见问题和底部下载横幅。
- **SEO 与分享**：
  - 标题以 `当码农想要个输入法` 开头（满足 `check-product-identity.ps1` 检查），含 `SoftwareApplication` / `FAQPage` 静态 JSON-LD、Open Graph 标签及 `assets/screenshots/` 本地截图。

## 本地预览

无需 Node.js 或构建步骤：

```powershell
cd projects\cnime-website
python -m http.server 4173 --bind 127.0.0.1 --directory site
```

打开 `http://127.0.0.1:4173`。

## 部署

直接把 `site/` 目录交给 Cloudflare Pages 等静态托管服务即可；仅多端设备配对入口跳往独立服务 `https://imehub.socie.link`。
