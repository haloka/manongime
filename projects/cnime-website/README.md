# 当码农想要个输入法 · 官网

网站、窗口及系统输入法列表使用完整中文名；路径、安装包和程序入口简称为 `MaNongIme`。

本目录专门用于输入法官网开发，与 `../cnime/` 中的输入法引擎、Windows 客户端和安装工具并列维护。

## 域名

官网域名确定为 `ime.socie.link`，目标访问地址为 `https://ime.socie.link`。

## 页面内容

单页、一屏，纯原生 HTML 和 CSS，零脚本、零第三方依赖、不加载任何外部字体或 CDN 资源：

- 顶栏：左侧展示 `MaNongIme / 当码农想要个输入法` 与熊猫图标，右侧以等宽字体标注 `WIN11 X64 · GPL-3.0 · GITHUB`。
- 左栏：大标题“不联网，照样打得准”、纯本地运行简介，以及指向 GitHub Releases 的下载按钮和源码 / 隐私说明链接。
- 右栏：输入法候选栏静态示例（输入 `dangmanongxiangyaogeshurufa`，首候选“当码农想要个输入法”以图标同款砖橘色 `#D14722` 高亮），下方为 2×2 细线技术规格表（运行方式、引擎核心、个人词库、开源协议）。
- 底栏：SignPath Foundation 免费代码签名致谢与 `CODE_SIGNING_POLICY.md` 链接。
- 视觉语言：浅暖灰底（`#F2F2EE`）配 `1px` 细线网格与系统原生无衬线黑体 / 等宽字体；支持深色模式（`prefers-color-scheme: dark`）与移动端单栏响应式排版。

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
- “100% 本机离线”的依据：拼音转换、候选排序和个人学习都在本机完成，无云端接口，无遥测；个人学习数据以当前 Windows 用户的 DPAPI 加密存储在本地。
- 熊猫图标来自输入法图标资源 `panda.png` 和 `panda-large.png`。
