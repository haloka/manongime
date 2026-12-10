# 当码农想要个输入法 · 官网

网站、窗口及系统输入法列表使用完整中文名；路径、安装包和程序入口简称为 `MaNongIme`。

本目录专门用于输入法官网开发，与 `../cnime/` 中的输入法引擎、Windows 客户端和安装工具并列维护。

## 域名

官网域名确定为 `ime.socie.link`，目标访问地址为 `https://ime.socie.link`。

## 页面内容与 SEO

单页纯原生 HTML 和 CSS，零可执行脚本、零第三方依赖、不加载任何外部字体或 CDN 资源：

- **首屏**：
  - 顶栏：左侧展示 `MaNongIme / 当码农想要个输入法` 与熊猫图标，右侧提供 `特性 · 常见问题 · GPL-3.0 · GITHUB` 快速入口。
  - 左栏：大标题“不联网，照样打得准”、纯本地运行简介，以及指向 GitHub Releases 的下载按钮、多端协同 / 源码 / 隐私说明链接与无联网手动更新提示。
  - 右栏：输入法候选栏静态示例（输入 `dangmanongxiangyaogeshurufa`，首候选“当码农想要个输入法”以图标同款砖橘色 `#D14722` 高亮），下方为 2×2 细线技术规格表（运行方式、引擎核心、个人词库、开源协议）。
- **首屏下方内容（保持瑞士细线网格质感）**：
  - `01 / 核心特性`：6 项特性卡片，覆盖默认零联网、免配置开箱即用、原生 TSF 进程外架构、开发者细节、DPAPI 加密学习与可选后量子多端协同。
  - `02 / 常见问题`：原生 `<details>` 零 JS 折叠问答，覆盖默认离线与多端协同边界、与 Rime/微软拼音差异、SmartScreen 校验说明、平台支持与本地隐私存储。
  - 页脚：项目版权、开源协议与常用链接汇总。
- **搜索与社交分享优化**：
  - 完整 TDK（标题保持以 `当码农想要个输入法` 开头以通过 `check-product-identity.ps1` 检查）、`canonical`、`robots.txt` 与 `sitemap.xml`。
  - 内置 `SoftwareApplication` 与 `FAQPage` 静态 JSON-LD 结构化数据（仅元数据，无运行期脚本）。
  - 完整 Open Graph 与 Twitter Card 标签，配套 `assets/og-cover.png`（1200×630 分享封面图，可直接复用于 GitHub 仓库 Social Preview）。
- **视觉语言**：浅暖灰底（`#F2F2EE`）配 `1px` 细线网格与系统原生无衬线黑体 / 等宽字体；支持深色模式（`prefers-color-scheme: dark`）与移动端单栏响应式排版。

## 本地预览

不依赖 Node.js，也不需要构建步骤；`site/` 本身就是可直接部署的静态站点。

本机用 Python 标准库起一个静态服务即可预览：

```powershell
cd projects\cnime-website
python -m http.server 4173 --bind 127.0.0.1 --directory site
```

打开 `http://127.0.0.1:4173`。如需更换端口，把 `4173` 改成目标端口即可。

## 部署

直接将 `site/` 目录交给任意静态网站托管服务（如 GitHub Pages、Cloudflare Pages、Nginx、Caddy 等），无需编译或打包。
Git 版本管理沿用仓库根目录。

## 内容边界

- 页面上的能力均与主仓实现及 `PRIVACY.md` 保持一致，不虚构未实现功能。
- **动静分离架构**：本静态官网（`https://ime.socie.link`）继续托管于 Cloudflare Pages，保持纯原生 HTML/CSS、零脚本与零 Cookie；仅多端设备关联与端到端握手信令入口跳转至独立动态中心 `https://imehub.socie.link`。
- 默认“100% 本机离线”运行：不启用多端协同时无任何网络请求，个人学习数据在 Windows 本地以 DPAPI 加密存储；可选开启多端算力协同时，设备间通过基于 `ML-KEM-1024` / `ML-DSA-87` 与 `AES-256-GCM` 的 QUIC 直连通信，服务端仅提供握手信令，零转发、零留存输入内容。
- 熊猫图标来自输入法图标资源 `panda.png` 和 `panda-large.png`；`og-cover.png` 为 Open Graph 与 GitHub 社交预览封面图。
