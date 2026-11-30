# 当码农想要个输入法 · 官网

网站、窗口及系统输入法列表使用完整中文名；路径、安装包和程序入口简称为 `MaNongIme`。

本目录专门用于输入法官网开发，与 `../cnime/` 中的输入法引擎、Windows 客户端和安装工具并列维护。

## 域名

官网域名确定为 `ime.socie.link`，目标访问地址为 `https://ime.socie.link`。
当前版本用于本地审阅，尚未部署到正式域名，也没有修改 DNS。

## 页面内容

单页、一屏，原生 HTML 和 CSS，没有脚本和第三方依赖，也不加载外部资源（国内访问不到的字体服务一律不用）。

- 右边是一张朱丝栏信笺，竖写标语“不联网 / 照样打得准”，落款“当码农想要个输入法”，信笺左下角盖“码农之印”。
- 左边是一句说明“专注于安全与流畅的纯本地拼音输入法”、“100% 本地运行”和下载按钮。
- 没有导航：网站只有这一页，以后有了别的页面再加。

版式按用户给的 1376 × 768 参考图还原：`styles.css` 里每个尺寸都是参考图上的像素乘以 `--s`，
任何桌面尺寸下比例都和参考图一致；竖屏或窄于 760 px 时改成信笺在上、说明在下。
打开页面时标语逐字显现、最后盖印；系统设置了减少动态效果时不播放。
深色模式把信笺换成乌丝栏的样子：深底浅字，格线变暗。
纸纹是 `site/assets/paper.svg`，用固定随机种子生成，叠在整页最上层。

标语不点名其他输入法。点名对比容易被认定为贬低竞品（《广告法》第十三条），引用数据还要能注明出处（第十一条）。
“比微软拼音准”只作为内部及格线，在同一份句子上实测确认，不写进网页。

## 字体

| 用途 | 字体 | 文件 |
| --- | --- | --- |
| 竖排标语、落款 | 霞鹜文楷 Medium v1.522，<https://github.com/lxgw/LxgwWenKai> | `site/assets/fonts/wenkai-display.woff2` |
| 其余文字和数字 | 思源宋体 Noto Serif SC Medium，<https://github.com/notofonts/noto-cjk> | `site/assets/fonts/noto-serif.woff2` |

两者都是 SIL Open Font License 1.1，许可文本随字体放在 `site/assets/fonts/OFL-*.txt`。
两个子集都只含页面正文里出现的字，加上可打印 ASCII 和常用中文标点。
标语用 `-webkit-text-stroke` 加粗，接近参考图里的粗楷。

改了页面上任何文字后都要重新生成子集（需要 `pip install fonttools brotli`）：

```powershell
python scripts\subset-font.py <下载目录>\LXGWWenKai-Medium.ttf <下载目录>\NotoSerifSC-Medium.otf
```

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

- 页面上的能力都按 `../cnime/README.md` 和 `docs/` 中已验证的结论写；没有验证过的能力不写。
- “100% 本地运行”的依据：拼音转换、候选排序和个人学习都在本机完成，输入法没有云端接口，也没有云同步。
- 尚无公开安装包，下载按钮写“安装包还没公开”并保持禁用，没有虚构下载链接。
- 熊猫图标复制自输入法现有的 `app-128.png` 和 `app-256.png`，用作网页图标。
- 2026-10-05 的逐键演示页（录制的候选窗、六段试打）在提交 `571369e` 里，需要时可以找回。
