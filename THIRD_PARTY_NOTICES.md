# 第三方许可声明

**当码农想要个输入法（MaNongIme）** 遵循 [GNU General Public License v3.0](LICENSE) 开源协议。

本项目及其安装包、客户端使用或依赖了以下第三方开源组件与公开数据源：

| 组件 / 数据源 | 开源协议 | 来源与用途说明 |
| --- | --- | --- |
| **rime-ice（雾凇拼音）** | GPL-3.0 | <https://github.com/iDvel/rime-ice> — 上游中英文基础词库素材（含日常口语搭配补充层 `cnime-spoken-collocations.bin` 的 `trusted` 层提取来源） |
| **ECDICT** | MIT | <https://github.com/skywind3000/ECDICT> — 英汉词汇关联数据 |
| **Wikidata 标签与维基媒体中文浏览量** | CC0-1.0 | <https://www.wikidata.org/> · <https://dumps.wikimedia.org/> — 专有名词补充词层（`cnime-world-names.bin`） |
| **chinese-poetry（中华古诗词数据库）** | MIT | <https://github.com/chinese-poetry/chinese-poetry> — 古诗词与蒙学补充层加工来源（`cnime-classics.bin`） |
| **ONNX Runtime（`onnxruntime.dll`）** | MIT | <https://github.com/microsoft/onnxruntime> — 来自 Microsoft 官方 NuGet 分发包，保留原微软 Authenticode 数字签名 |
| **Microsoft Visual C++ App-Local 运行时** | Microsoft Visual Studio Redistributable Terms（适用 GPL-3.0 系统库例外） | `vcruntime140.dll`、`vcruntime140_1.dll`、`msvcp140.dll`、`msvcp140_1.dll`，随安装包本地携带并保留原微软数字签名 |
| **霞鹜文楷（LXGW WenKai）** | SIL Open Font License 1.1 | <https://github.com/lxgw/LxgwWenKai> — Windows 客户端默认候选窗与悬浮状态栏可选字体（`LXGWWenKai-Regular.ttf`；若用户安装时选择且系统未安装，由安装器按锁定 SHA-256 自动下载并部署许可全文至 `licenses/lxgw-wenkai/OFL.txt`） |
| **思源黑体（Source Han Sans SC）** | SIL Open Font License 1.1 | <https://github.com/adobe-fonts/source-han-sans> — Windows 客户端候选窗与悬浮状态栏可选字体（`SourceHanSansSC-Regular.otf`；若用户安装时选择且系统未安装，由安装器按锁定 SHA-256 自动下载并部署许可全文至 `licenses/source-han-sans/OFL.txt`） |
| **OpenCC 繁简转换词表** | Apache-2.0 | <https://github.com/BYVoid/OpenCC> — 简体/繁体词级转换表 |
| **Unicode Emoji 15.1 & CLDR 45** | Unicode License v3 | 桌面端符号词表（`projects/cnime/assets/lexicon/cnime-symbols.tsv`）与 Android 客户端表情分组、中文关键词与字符名称数据（许可全文见 `projects/cnime/platforms/android/app/src/main/assets/licenses/cldr-LICENSE.txt`） |
| **mozillazg/pinyin-data** | MIT | <https://github.com/mozillazg/pinyin-data> — 桌面端符号读音生成与 Android 客户端候选注音单字带调读音数据（许可全文见 `projects/cnime/platforms/android/app/src/main/assets/licenses/pinyin-data-LICENSE.txt`） |
| **Rust 依赖包（Crates）** | MIT / Apache-2.0 / Unicode-3.0 / BSD | 完整依赖清单见 `projects/cnime/Cargo.lock` |
