# 第三方许可声明

**当码农想要个输入法（MaNongIme）** 遵循 [GNU General Public License v3.0](LICENSE) 开源协议。

本项目及其安装包、客户端使用或依赖了以下第三方开源组件与公开数据源：

| 组件 / 数据源 | 开源协议 | 来源与用途说明 |
| --- | --- | --- |
| **rime-ice（雾凇拼音）** | GPL-3.0 | <https://github.com/iDvel/rime-ice> — 上游中英文基础词库素材（含日常口语搭配补充层 `cnime-spoken-collocations.bin` 的 `trusted` 层提取来源） |
| **rime-frost / rime-wanxiang（只读参考投票）** | GPL-3.0 / CC-BY-4.0 | <https://github.com/gaboolic/rime-frost> · <https://github.com/amzxyz/rime_wanxiang> — 词库清洗阶段多音字与现代词读音只读参考投票（严格排除未授权细胞词库） |
| **中文维基百科及姊妹项目（zhwiki / zhwikivoyage / zhwikibooks / zhwikiversity）** | CC-BY-SA 4.0 | <https://huggingface.co/datasets/singletongue/wikipedia-paragraphs> · <https://dumps.wikimedia.org/> — 现代百科与散文统计语料来源（经 OpenCC 简繁规范化，用于训练 `lattice-lm.bin` 与 `primary-neural.onnx`） |
| **KdConv / CrossWOZ / DuConv / LCCC-base（train）** | Apache-2.0 / MIT | <https://huggingface.co/datasets/thu-coai/KdConv> · <https://github.com/thu-coai/CrossWOZ> · <https://huggingface.co/datasets/PaddlePaddle/duconv> · <https://huggingface.co/datasets/silver/lccc> — 现代中文人工对话统计语料来源（已彻底剔除任何 CC-BY-NC* 数据集并排除评测集） |
| **AISHELL-1 / AISHELL-3 / AISHELL-4 / THCHS-30 / FLEURS / Common Voice 22.0 zh-CN 文本转写** | Apache-2.0 / CC-BY-4.0 / CC-BY-SA 4.0 / CC0-1.0 | <https://huggingface.co/datasets/AISHELL/AISHELL-1> · <https://huggingface.co/datasets/AISHELL/AISHELL-3> · <https://huggingface.co/datasets/AISHELL/AISHELL-4> · <https://www.openslr.org/18/> · <https://huggingface.co/datasets/google/fleurs> · <https://huggingface.co/datasets/fsicoli/common_voice_22_0> — 现代日常普通话朗读与会议口语转写统计语料（已彻底剔除任何非商用限制数据集） |
| **CSL 中文科学文献语料（neuclir/csl）** | Apache-2.0 | <https://huggingface.co/datasets/neuclir/csl> — 跨学科中文科技摘要统计语料来源 |
| **中华人民共和国公开法律法规汇编（LawRefBook/Laws）** | Public Domain（著作权法第五条） | <https://github.com/LawRefBook/Laws> — 现代书面法规统计语料来源（占比 ≤ 1.2%） |
| **OpenAssistant (oasst1 / oasst2) / Cohere Aya / CMRC 2018 / Belebele / XStoryCloze / XQuAD（zh）** | Apache-2.0 / CC-BY-SA 4.0 | <https://huggingface.co/datasets/OpenAssistant/oasst1> · <https://huggingface.co/datasets/OpenAssistant/oasst2> · <https://huggingface.co/datasets/CohereLabs/aya_dataset> · <https://huggingface.co/datasets/hfl/cmrc2018> · <https://huggingface.co/datasets/facebook/belebele> · <https://huggingface.co/datasets/juletxara/xstory_cloze> · <https://huggingface.co/datasets/google/xquad> — 中文人工问答与日常叙事统计语料来源 |
| **开源中文技术文档集合（132 个仓库）** | Apache-2.0 / MIT / CC-BY-4.0 / BSD-3-Clause | 涵盖 `openharmony/docs`、`kubernetes/website`、`apache/doris-website`、`StarRocks/starrocks`、`kubesphere/website`、`apache/dubbo-website`、`istio/istio.io`、`PaddlePaddle/docs`、`apache/seatunnel`、`cloudwego/cloudwego.github.io`、`tensorflow/docs-l10n`、`GreptimeTeam/docs`、`mindspore-ai/docs`、`apache/iotdb-docs`、`reactjs/zh-hans.react.dev`、`langgenius/dify-docs`、`withastro/docs`、`TarsCloud/TarsDocs`、`nacos-group/nacos-group.github.io`、`kaisery/trpl-zh-cn`、`alibaba/nacos`、`apache/flink`、`kubevela/kubevela.io`、`apache/skywalking-website` 等 132 个宽松许可开源中文文档仓库（逐仓程序化双重核验 `LICENSE*` 与 `README*`，零 NC/ND/商业转载限制） |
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
| **miniz_oxide / adler2** | MIT / Zlib / Apache-2.0 / 0BSD | <https://github.com/Frommi/miniz_oxide> · <https://github.com/oyvindln/adler2> — 纯 Rust 零 `unsafe` DEFLATE 分片压缩与流式有界解压（用于 `ime-user-data` CRDT 增量同步 v2） |
| **if-addrs** | MIT / BSD-3-Clause | <https://github.com/messense/if-addrs> — 跨平台网卡地址枚举（用于桌面端多网卡优先级过滤与 Overlay 接口识别） |
| **mini-sdr（低时延抗丢包后量子加密传输底座）** | MIT OR Apache-2.0 | <https://github.com/haloka/mini-sdr> — 提供 `sdr-wire`、`sdr-fec`（GF(2^8) 系统码 Cauchy Reed-Solomon 小包防合帧前向纠错）、`sdr-crypto`（`ML-DSA-87`/`ML-KEM-1024` 全后量子套件与 `Ed25519`/`X25519MLKEM768` 混合后量子密钥交换单端口物理隔离套件）、`sdr-orchestrator`（Sans-IO 多路径编排、双活 `0 ms` 去重切换与 `SAFE-001` 生命周期/剪贴板墓碑守卫）、`sdr-udp-relay`（`CNUR v2/v3` 全包白化 UDP 密文中继客户端）及 `sdr-quic` 传输层 |
| **Rust 依赖包（Crates）** | MIT / Apache-2.0 / Unicode-3.0 / BSD | 完整依赖清单见 `projects/cnime/Cargo.lock` |
