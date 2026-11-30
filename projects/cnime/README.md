# 当码农想要个输入法

“当码农想要个输入法”是一个面向 Windows 11 x64 的独立中文拼音输入法项目。
正式名称统一为“当码农想要个输入法”，路径与程序入口简称统一为 `MaNongIme`。
默认安装到 `C:\Program Files\MaNongIme`，用户数据位于 `%LOCALAPPDATA%\MaNongIme`。
现有 crate、诊断协议、清单 schema 和 TSF GUID 保留内部 `CNIME` 兼容身份。
首版以中文全拼为主输入、标准声母简拼为便捷入口，稳定能力包括基础拼音转换、
词语与整句候选、候选重排、下一词预测和本地个性化；开放式长句补全与润色改写属于
默认关闭、单独安装的实验功能。

本目录是仓库中的独立产品子项目。以下命令默认已从仓库根目录进入
`projects\cnime`；Git 元数据仍位于仓库最外层。

本仓库当前处于“设计与技术验证”阶段。M0.1 已建立 x64 TSF DLL、版本化 Program
Files 部署和真实编辑器生命周期基线；M0.2 已接入逻辑 UIElement、条件自绘候选窗、
鼠标/布局与按显示刷新率 pacing。M0.3 的单 worker 本地 IPC、故障矩阵、真实 Notepad
降级和 Windows Search/AppContainer 边界均已完成工程退出；Windows Search 已验证基础
候选列表，但其低完整性 AppContainer 不能连接当前桌面增强宿主，按设计仅使用基础输入。
M0.4 已接入 53.53 MiB 的版本化只读系统词典、全拼切分、确定性召回和有界整句解码；
当前开发机离线质量/延迟门及既有 Notepad、Windows Search 系统词库短冒烟已有证据。
M0.6 已把缩写键从正式全拼 lattice 隔离，并接入逐 composition 的增量切分与 Beam
frontier 缓存；长句逐键 Core 基准已进入亚毫秒级。M0.6.1 又将可见候选冻结为
“最佳整句 → 真实前缀词 → 首音节单字”，隐藏 Beam 分支不再伪装成多条整词；
真实 Notepad 的流畅度、前缀词推进和整体取消均已通过 Target 工程验收。
M0.7 已在精确主链之外接入可关闭的未完整音节真实词补全和一次编辑容错：`nih`
可以提前提示带规范读音标记的真实词，邻键/漏键纠错不会覆盖正确全拼；简拼使用独立的
只读词表和有界词级解码，不把单字母缩写重新混进正式全拼切分；Target 自动门、
内容寻址安装更新和真实 Notepad 短回归均已通过。
M0.7.1 已把完整词库与高质量解码统一收敛到进程外引擎，并加入可热切换的 v2 候选窗
皮肤框架。默认 `manongime-cosmic-cream` 按奶油宇宙参考图实现；每个候选会话冻结当前
皮肤，下一会话才采用新 generation。Chrome 地址栏的逻辑 UIElement 生命周期也已
收敛为一次 Begin、多次 Update、提交/取消时一次 End。Notepad、Chrome 地址栏和
VS Code 编辑器已在同一轮真实跨 generation 更新中保持原 PID 和稳定 TIP DLL：
已打开候选不跳变，新会话采用可识别的新皮肤，三宿主候选/提交与 Chrome 弹窗协调
全部通过。验收后默认 generation 已恢复为奶油宇宙。
2026-08-05 先把中英文模式、中文全角标点和 Shift 策略收敛为宿主统一配置；随后依据
Weasel 的会话模型修正边界：当前中/英文模式属于每个 TIP 会话，中文标点和 Shift 策略
仍由宿主持久化。任务栏只使用随 TIP 激活/停用的标准输入模式项，不再由宿主常驻第二枚
“中/A”通知区域图标。当前用户宿主由
同一 `ime-host-windows.exe` 的 supervisor 监护，异常退出执行退避和 5 次/60 秒熔断；
普通引擎/资源/配置更新仍不要求关闭 Notepad，只有 TIP 桥接安全修复进入自然排空或重启。
该词典来自受控本机 rime-ice 工程资产，不能作为 MIT 发布资产；Low 参考机、完整 P0
应用矩阵和签名仍未完成，因此不能视为可发布输入法。M0.5 已完成候选重排 API、ORT
工程夹具、常驻模型宿主、TIP 异步接入、Target 自动资源/故障门，以及安装集合的纯文件
中断/篡改/回滚事务均已完成，真实 Program Files 内容寻址更新、每用户启动项和当前
Notepad 切片已有证据。Low 真机、完整 M0.5 人工矩阵及正式质量模型仍未完成。

当前最高战略优先级已经冻结为“质量证据与自研智能输入”：先用真实按键动作和每一步
候选快照建立可信裁判，再依次实现联合噪声信道解码、正式小型重排器、本地个性化/私有
检索，最后才研究可选端侧生成模型。现有约 0.8 MiB 极小词表模型只作运行时夹具，不能
作为质量模型继续包装。完整顺序、隐私停线边界和“超过竞品”的证据门见
[质量优先与自研智能输入路线](docs/30-quality-first-self-research.md)。

Q0 当前无人值守工程进度：五轮交错 A/B 中，联合解码把 synthetic typo Top-1 中位数
从 22.58% 提升到 83.87%，exact 保持 94%；114 条扩展语义集和 570 条真实 IPC 压力
轨迹 Recall@5 均为 100%，压力门 P95/P99 为 1.585/23.699 ms。FTRL/Transformer/INT8
训练打包、热切换与回滚已形成工程闭环；Windows 当前用户 DPAPI、宿主单写者、原子
CRUD 和损坏恢复已落地。正式质量晋级、默认个性化入口和竞品结果仍分别被真实多领域
数据、学习 IPC/UI 和人工在场门阻断，没有被工程夹具冒充完成。

local-ceiling 暴露的多键插入缺口也已完成定向闭环：最多两处有界 QWERTY 邻键插入，
同一 500 条插入切片 Top-1/Recall@5 从 2.8%/4.4% 到 67.2%/93.6%，3,000 条 IPC
回放无超时。训练 split 的真实解码困难负例已进入 FTRL，且上下文特征已接入
`ExtraLetter` 候选 generation；保守置信门、内容寻址加载、真实首选 IPC、热切换和
回滚全部通过。完整证据见
`artifacts/quality/correction-ftrl-v1/closure/final-result.json`。

2026-07-26 的五领域 Q0.6～Q1.0 实验已形成可复现闭环：Q0.8 FTRL exact test
Top-1 达到 85.26%；Q0.7 exact Recall@5 仅 88.08%，Q0.9 下一词 Top-3 仅
23.92%，未达 97%/40% 目标，因此搜狗实验词库、下一词 FTRL 和 GRU 权重均未晋升。
小型 GRU 的 ONNX/INT8 一致性已验证，本地个性化支持撤回最近纠正和清空全部学习，
隐私选择不写入且快照不含原文。聚合结论见
`artifacts/quality/accuracy-association-v2/final/final-result.json`。

Q1.1 已把下一词监督扩展为一至三词 continuation，并比较开放词表教师、9 维列表教师
和 2 维蒸馏学生。冻结 test 上，教师/学生条件 Top-3 为 33.45%/34.21%，学生只有
2,044,097 参数；但候选池总召回 46.82%、二/三词召回仅 6.10%/2.00%，端到端
Top-3 仅 16.02%，所以模型与多词候选池均未晋升。证据见
`artifacts/quality/accuracy-association-v3/continuation-v3/closure/result.json`。

Q1.2～Q1.4 已进一步落地候选无关多词/多参考金标、词/字直接短语索引、53.3M-token
训练扩容、16k/96d 子词双编码器、INT8 桶检索、K128 源配额和验证集 FTRL 选型。
冻结 test 最终 Oracle@128/K48/Top-3/多参考 Hit@3 为
`49.68% / 34.94% / 20.00% / 28.48%`；静态资产约 57.4 MB，双线程 p95
`2.635 ms`，但主质量门和 Python 活动内存门未通过。因此 Q1.5 产品 shadow、IPC
minor 2、安装和三宿主人工门均未启动。证据见
`artifacts/quality/accuracy-association-v4/closure/result.json`。

Q1.5 已继续实现分 span 短语库存、chain/bridge、索引与神经自回归、CUDA 连续三词
监督，以及 validation 选型的第二个多词优先 5-gram 流。GTX 1660 SUPER 上的 266,465
条连续监督没有让现有 GRU 形成数量级提升；双流 q8 在冻结 test 把二/三词 Oracle 从
`7.47% / 2.32%` 提到 `8.42% / 2.68%`，但整体 Oracle/K48 回退到
`49.17% / 32.69%`。因此生成框架与证据保留，候选配置、模型和产品指针不晋升；
下一轮固定为全量因果序列模型、5-gram 分布蒸馏和 validation 动态槽位。详细证据见
[Q1.2～Q1.5 候选无关标签、短语检索与子词长尾](docs/32-nextword-phrase-retrieval.md)。
该路线已完成全量离线判定：17.05M train 因果位置不抽样流式训练、889 MB Top-8
5-gram 软分布、CUDA Transformer、逐 beam 双源融合与 validation-only 动态槽位均已
落地。frozen test 原始 beam 一/二/三词为 `45.15% / 13.88% / 4.06%`，K48 后为
`42.81% / 5.05% / 2.63%`；Oracle 三门、320 MiB 活动内存和 60/100 ms 延迟门均
失败，排序器在训练前阻断，产品 generation、IPC 与协议保持原指针。

后续 R5～R9 已把多词瓶颈从 Python 实验推进到 Rust 紧凑 mmap 与 640 有界候选池。
R7 依靠 train-only 三词 direct 边界和旧命中保护通过 validation 及不同来源 frozen；
R8 再将无效的大块 context 压为 196,406 条有效二阶证据。R8 validation 二/三词
selected 分别新增 `+6/+1` 且零回退；不同来源 BQ 银行客服 frozen 两词持平、三词
`+1` 且零回退。索引从 R7 standard 的 246,185,992 B 降到 155,255,952 B，
减少 36.94%。R9 再用 BQ train-only 建立 10,619 条 bank-query 专属两词证据，
validation 二词 selected/raw 分别 `+810/+781`、旧五领域零回退；只训练新的
256 参数领域 embedding 后 Recall@64 提升 5.73pp。索引只增加 93,252 B，
不同来源医疗查询 frozen 的 raw/selected/rank 完全不变，证明领域隔离生效。
R9 因而晋级为下一轮离线检索/教师基线，但仍不自动修改 IPC、安装载荷或产品
`current` 指针。完整闭环见
[Q1.2～Q1.5 候选无关标签、短语检索与子词长尾](docs/32-nextword-phrase-retrieval.md)。

## 已冻结范围

- 平台：Windows 11 x64。
- 系统接口：Text Services Framework（TSF），不使用 IMM32。
- 输入语言：简体中文全拼为主，支持 `zg`、`jsj` 一类标准声母简拼；英文字符仅支持直接
  输入和中英文混输，不提供英文预测；不包含日文。
- 基础交互：单独 Shift 切换中/英文；中文模式默认使用全角标点；任务栏语言栏按钮左键
  快速切换中/英文，右键提供模式、中文标点和 Shift 开关菜单；当前用户宿主另提供唯一的
  可拖动/折叠悬浮状态栏，只在本输入法属于前台应用时显示。
- 智能能力：候选重排、整句转换、下一词预测。
- 实验能力：开放式长句补全、润色和改写，默认不安装、不后台运行。
- 本地优先：运行时不依赖网络，不做云同步、语音、手写、跨设备词库。
- 稳定桥接：引擎或 IPC 失效时，TIP 仍可编辑/退格/取消或原样提交拼音，但不在每个
  宿主进程内携带第二份完整词库；中文候选由进程外引擎唯一提供。

## 为什么仍然需要词库

模型不能替代词库。系统词库在进程外引擎中负责拼音到汉字/词语的确定性映射、
低延迟候选召回和专名覆盖；模型负责在已召回候选中排序以及预测后续短语。用户词库
用于保存用户明确添加的词语和最小化的使用权重，不保存完整输入历史。

## 文档入口

设计基线、逐份复核状态和阅读顺序见 [文档索引](docs/README.md)。当前仍需通过实验决定的事项见 [开放决策](docs/12-open-decisions.md)。

## 评测工具

仓库已建立无第三方 Rust 依赖的 `cnime-eval` 工具，用于 Rime 词库结构检查、
静态召回基线、候选排序/下一词统一评分、真实按键轨迹评分和模型资源门控。首轮方案与运行方法见
[评测工具链与首轮基线](docs/13-evaluation-toolchain.md)。第三方词库和模型文件只
下载到忽略目录，不进入产品仓库或基础安装包。

本地训练文本先运行 `pwsh -File scripts/run-corpus-audit.ps1`。当前小说批次的技术
与许可结论、清洗顺序和准入清单见
[训练语料治理与小说语料审计](docs/14-corpus-governance-and-audit.md)；持有文本文件
不自动取得训练或派生模型分发权。

本地小说语料的 29 本全量剪枝 5-gram 已形成 17.58 MiB 基线；新增 17 本后又生成
22.87 MiB 和 15.71 MiB 两个内容寻址候选。两者均因固定日常协议 Top-1/MRR 回退而
未晋升。基线分析见[本地小说语料剪枝 5-gram 基线](docs/15-local-ngram-baseline.md)，
更新、恢复、词库门禁和长句算法见
[语料、词库更新与长上下文解码](docs/23-data-update-and-long-context.md)。离线 G2PW、
保守小说补词和精确 MKN 3-gram 已形成研究闭环，但 18 条补词、5-gram 和 MKN 均未
晋升或安装；实测、失败原因和重复入口见
[G2PW、小说补词与 MKN 3-gram 实测](docs/25-g2pw-novel-lexicon-mkn-results.md)。

候选召回、上下文数据生成、异步时序回放、FTRL、GRU/Transformer 训练、ONNX/INT8、
Windows 模型筛选和本地个性化模拟已经形成 P0/P1 工具闭环。实际证据、命令和仍未
完成的产品级事项见 [P0/P1 工具实现与验收](docs/16-p0-p1-tooling.md)。这里的 P0/P1
是工具优先级，不代表产品路线图中的 M0/M1 已经完成；TSF 平台验收、IPC 和产品词典仍未完成。

## M0.1 TSF 原型

跨平台状态机位于 `core/crates/ime-core`；Windows TSF 原型位于
`platforms/windows/crates/ime-tip-windows`，开发注册与只读自检工具位于
`platforms/windows/tools/cnime-tipctl`。安装、更新和卸载脚本使用 Program Files
下的 SHA-256 版本目录，不让 Windows 长期引用 `target\release`。TIP 发生 panic
或恢复失败时只会熔断为 inert、停止消费按键并等待 TSF 正常停用/卸载，绝不主动结束
Notepad、Word、浏览器等宿主进程。工程采集器通过固定无文本共享快照验证 COM、sink
和 composition 归零，不写宿主日志。详细实现边界和未完成验收见
[M0.1 Windows x64 TSF 生命线执行规格](docs/17-m0-1-tsf-lifeline.md)。

## M0.2 候选 UI

候选 UI 已冻结为“TSF 逻辑 UIElement + 宿主允许时显示的非激活 Win32 popup”。确定性
fixture、UIElement/Behavior、非激活 GDI popup、鼠标提交/取消、caret/多屏布局、动态
显示刷新 pacing 和失败收口已经形成组件与 Notepad 证据；完整 P0 宿主矩阵仍按发布门
保留。完整无障碍与高对比度验收按当前产品决定推迟到发布前 P1，不阻塞工程原型。
执行顺序和完成门槛见
[M0.2 Windows x64 候选 UI 执行规格](docs/18-m0-2-candidate-ui.md)，架构决定见
[ADR-007](docs/adr/ADR-007-candidate-ui-hosting.md)。

## M0.3 本地 IPC

协议、同用户 Win32 命名管道和独立 host/probe 线路已通过。TIP 现已接入每服务最多一个
后台 worker：命令/结果槽各固定为 8，owner thread 只做 `try_send` 和结果读取，连接、
握手与 I/O 均不进入按键或 edit session；Health 截止 45ms，Deactivate 回收预算 100ms。
该段记录 M0.3 过渡原型：当时宿主缺失、队列满、过期或 worker 不可用只跳过增强，
不影响进程内基础候选和 commit。M0.7.1 已把完整词库移出 TIP；当前合同改为保留 raw
composition 安全语义，中文候选由引擎唯一提供。
组件 100 次 Health、服务缺失/坏帧/身份/超时/崩溃/熔断与同 worker 恢复矩阵，以及
真实 Notepad 3 轮正常和宿主崩溃降级 composition/Deactivate 均已通过。M0.3e 进一步
证明普通 Win32 控制组可达，而低完整性和 AppContainer 客户端按当前最小 DACL 不可达；
真实 Windows Search 仍能显示并操作集成候选列表，但增强 IPC 明确降级为不可用。该边界
满足 M0.3 工程退出定义，不代表完整 P0 应用矩阵已经关闭。可重复入口和证据见
[M0.3 Windows x64 本地 IPC 执行规格](docs/20-m0-3-local-ipc.md)。

## M0.4 系统词典

`ime-pinyin` 和 `ime-lexicon` 现为产品核心 crate；词典使用固定小端 v2 格式、CRC32、
稳定候选 ID、严格边界验证和只读映射。当前本机资产包含 891,247 条显式拼音词条，
文件 56,128,354 B；50 条质量集取得 Top‑1 94%、Recall@3 98%、Recall@10 100%，
默认 Beam 32 的 10,000 次基础召回在 i7‑12700F/32 GiB 开发机上为 P95 0.535 ms、
P99 0.635 ms。
Notepad 已验证非旧夹具词语、方向键/数字/鼠标选词、整句、取消、原样提交、原子撤销和
目标进程资源归零；私有内存保守增量约 30.0 MiB。开发机结果不冒充 Low 参考机结果，
rime-ice 派生词典不进入正式发布包。规格、证据入口和剩余门槛见
[M0.4 Windows x64 系统词典与基础召回执行规格](docs/21-m0-4-system-lexicon.md)。

## M0.5 候选重排

模型只在独立每用户宿主中重排完整词池，TIP 先同步显示完整候选 Top-K 和单字回退；45 ms
超时、宿主退出、坏响应、旧 generation 或用户已经开始选择时，一律保留基础顺序。
当前工程 INT8 Transformer 载荷约 0.8 MiB，仅用于证明 `xianjin` 在技术/金融上下文
可翻转和验证运行时接入，不代表正式中文质量。Target 开发机上，常驻宿主 800 次并发
请求门和 5 分钟零轮询空闲门已通过；模型包包含固定哈希、兼容信息及 ONNX Runtime
许可证。版本化安装集合现已接入 M0.5 开发安装、更新、回滚和卸载入口，并有
`-PrepareOnly` 无副作用预检；真实 Program Files 内容寻址更新、每用户宿主启动和当前
Notepad 切片已有证据。剩余 Low 真机、完整 Windows Search/人工宿主矩阵、真实回滚与
卸载生命周期和 OD-002
关闭条件见 [M0.5 候选重排运行时执行规格](docs/22-m0-5-rerank-runtime.md)。

## M0.6 增量长句解码

正式全拼主链不再把 `z/c/h/i/x` 等词典缩写键当作完整音节。`ImeCore` 为当前
composition 持有有界增量解码器：一次前向 lattice 找出稳定完整前缀，追加或退格时复用
共同音节前缀的 Beam frontier，只重算活动尾部；最多缓存 4 条切分、默认 Beam 32、每条
读音边最多扫描 16 项。缓存可随时丢弃并退回无状态解码，不参与提交和模型重排身份。

`zhecixitongshiyongchangju` 的最新 200 轮、5000 次逐键 release Core 样本为 P95
0.412 ms、P99 0.517 ms，最慢前缀 P95 0.864 ms。真实词典可见顺序固定为
“这次系统使用长句、这次、这、着、者……”，低权重“这词”被剔除。真实 Notepad
已验证依次选择“这次、系统”只推进对应拼音，并由 Esc 取消整个 composition。
这些结果不冒充 Low 真机结论；完整证据见
[M0.6 增量长句解码执行规格](docs/26-m0-6-incremental-decoder.md)。

## M0.7 有界补全与容错

精确全拼仍是零代价主链。只有精确切分留下一个字母的活动尾部时，系统才枚举最多
32 条规范音节路径并查询真实完整词条；例如 `nih` 会先显示“你会、你好”等
`补全 <pinyin>` 词候选，再保留“你、尼、泥”等精确单字。活动尾部更长且不能精确覆盖
时，独立 lattice 最多接受一次 US-QWERTY 邻键、一次漏键或显式开启的模糊音变换；
触及长度、状态或扩展上限立即回退 M0.6。

简拼是与上述容错 lattice 分开的候选通道：精确全拼能够解析时永远先走全拼；否则才查询
独立 `abbreviation.lexicon`。整词简拼直接返回真实词条；没有整词命中时只返回最长的真实
前缀词并推进对应字母，不把高频词机械拼成假整句。当前阶段保证常用词/短语的召回和低
延迟；任意长句简拼的联合组句与语义 Top-1 属于后续小型列表重排模型的范围。

最新 Target 自动门中，邻键、漏键、`nih` 补全的 Core P95 分别为 0.0331、0.0344、
0.0334 ms；启用产品策略后的长句逐键 P95/P99 为 0.4419/0.7025 ms。内容寻址载荷
`349EE7...EA9E8` 已完成 Program Files 更新，真实 Notepad 已验证补全/纠错、原子撤销、
继续编辑稳定性和长句无回退。Low 真机与完整 P0 宿主矩阵仍是发布门；完整边界和证据见
[M0.7 有界容错输入执行规格](docs/27-m0-7-tolerant-input.md)。

## 常用命令

### 更新：正常使用，自动重新构建

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\update-m0-1.ps1

### 更新：确认 release 已构建时

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\update-m0-1.ps1 -SkipBuild

### 完整卸载

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\uninstall-m0-1.ps1

### 只注销输入法，保留 Program Files 文件

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\uninstall-m0-1.ps1 -RegistrationOnly

### 注销/重装闭环（保留并核对其他输入法与默认输入法）

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\check-m0-1-registration-cycle.ps1

### Notepad P0 首轮验收（会打开交互式 PowerShell 和受控空白 Notepad）

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\run-m0-1-p0-smoke.ps1 -HostName Notepad

### Notepad caret/undo 定向复测

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\run-m0-1-p0-smoke.ps1 -HostName Notepad -CaseSet CaretUndo

### Notepad 激活/提交/内部计数归零定向复测

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\run-m0-1-p0-smoke.ps1 -HostName Notepad -CaseSet Lifecycle

### M0.4 系统词典构建、离线门禁和真实宿主短冒烟

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\build-m0-4-lexicon.ps1
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\check-m0-4-lexicon.ps1
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\run-m0-1-p0-smoke.ps1 -CaseSet M04Lexicon
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\run-m0-4-search-smoke.ps1

### M0.6 增量长句自动门禁

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\check-m0-6-incremental.ps1
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\run-m0-5-notepad-smoke.ps1 -M06LongSentenceOnly -SkipBuild
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\run-m0-5-notepad-smoke.ps1 -M061PrefixWordsOnly -SkipBuild

### M0.7 补全/容错自动门与 Notepad 短冒烟

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\check-m0-7-tolerance.ps1 -SkipBuild
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\run-m0-5-notepad-smoke.ps1 -M07ToleranceOnly -SkipBuild

### M0.7.1 皮肤 generation 与三宿主热更新门

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\build-m0-7-skin-variant.ps1 `
  -BaselineInstallSetPath <validated-install-set> `
  -SkinPath .\assets\skins\candidate-skin.json `
  -SkipBuild

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\run-m0-7-1-p0-hot-update.ps1 `
  -UpdatedInstallSetPath <updated-install-set>

皮肤 v2 字段、默认成品、会话冻结语义和新增皮肤的完整步骤见
[候选窗皮肤框架与奶油宇宙成品](docs/29-candidate-skin-framework.md)。人工热更新门要求
Windows 11 Notepad、Chrome 地址栏和 VS Code 普通编辑器均保持同一进程；Chrome 还需
确认浏览器建议下拉在 CNIME 候选出现时收起，无重叠、闪烁或抢弹窗。

### M0.5 自动门禁与 Notepad 人工验收

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\check-m0-5-host-rank.ps1
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\check-m0-5-persistent-host.ps1
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\check-m0-5-host-shutdown.ps1
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\check-m0-5-persistent-idle.ps1
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\check-m0-5-model-package.ps1
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\build-m0-5-install-set.ps1
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\check-m0-5-install-set.ps1
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\check-m0-5-install-store.ps1
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\check-m0-5-user-model-host.ps1
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\check-m0-5-deployment-plans.ps1
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\check-m0-5-human-readiness.ps1
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\update-m0-5.ps1 -SkipBuild -PrepareOnly
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\run-m0-5-notepad-smoke.ps1
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\run-m0-5-notepad-smoke.ps1 -SkipBuild -ReportedRegressionOnly

`check-m0-5-install-store.ps1` 只在 artifacts 沙箱演练中断、更新、回滚和篡改；
`check-m0-5-user-model-host.ps1` 只临时启动/正常关闭 artifacts 宿主，不写启动项；
`check-m0-5-deployment-plans.ps1` 验证更新、卸载、完整集合回滚和旧确定性载荷回滚的
只读计划及拒绝路径；`check-m0-5-human-readiness.ps1` 汇总冻结载荷、既有自动证据、
当前安装基线、交互脚本和唯一人工顺序；`-PrepareOnly` 只生成部署计划。最后一项会
打开 Notepad 并要求人工观察；无人值守时必须跳过，不能自动填写通过。
`-ReportedRegressionOnly` 只复测部分选字后的音节推进、连续长句完整解码和
“这次系统使用”上下文中的 `xianjin -> 先进`，不能替代完整 M0.5 人工验收。

### M0.5 真实开发安装生命周期（需要操作者在场）

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\update-m0-5.ps1 -SkipBuild
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\rollback-m0-5.ps1
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\uninstall-m0-5.ps1

这些入口会申请 UAC、切换 TSF 注册、写入/移除当前用户的模型宿主启动项，并按协议
停止或启动模型宿主；无人值守时不得运行。首次从旧 M0.1 载荷升级时也保留精确旧载荷，
允许回滚到无模型的确定性输入路径。

完整人工顺序不要凭记忆执行，以
`artifacts/m0-5/*-human-readiness/result.json` 的 `interactive_steps` 为准。M0.5
Notepad 脚本会先通过 ShutdownRequest/Ack 暂停已安装常驻宿主，只启动本轮自有宿主，
结束后恢复原运行/启动状态，避免两个相同 pipe 宿主冲突；故障注入只终止脚本自己持有
的精确 PID。

### Release DLL 内部计数协议自检

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\test-m0-1-diagnostics.ps1 -Dll .\target\release\ime_tip_windows.dll

### Notepad 焦点切换 dry-run（3 次）

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\run-m0-1-focus-soak.ps1 -Cycles 3

### 焦点采集器启动前自检（不打开窗口）

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\run-m0-1-focus-soak.ps1 -Cycles 3 -ValidateOnly

### Notepad 正式焦点验收（100 次）

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\run-m0-1-focus-soak.ps1 -Cycles 100 -Formal

焦点采集器会同时打开 Notepad 和 `CNIME M0.1 Focus Peer` 两个可编辑窗口。人工只在
Notepad 中选择 CNIME，不输入文字；Peer 完全由采集器控制，用于验证零跨窗口写入。

### Notepad composition soak dry-run（3 次）

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\run-m0-1-composition-soak.ps1 -Cycles 3

### Notepad 正式 composition soak（100 次）

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\run-m0-1-composition-soak.ps1 -Cycles 100 -Formal

### M0.3c TIP worker 组件闭环（100 次 Health）

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\check-m0-3-tip-worker.ps1 -Count 100

### M0.3c 真实 TIP/Notepad 短冒烟（3 次）

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\run-m0-3-tip-smoke.ps1 -Cycles 3

### M0.3d 故障、熔断与同 worker 恢复矩阵

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\check-m0-3-faults.ps1

### M0.3d 真实 TIP/Notepad 宿主崩溃降级冒烟（3 次）

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\run-m0-3-fault-smoke.ps1 -Cycles 3

### M0.3e 完整性/AppContainer 边界矩阵

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\check-m0-3-boundaries.ps1

### M0.3e Windows Search 候选与降级冒烟

pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\run-m0-3-shell-smoke.ps1
