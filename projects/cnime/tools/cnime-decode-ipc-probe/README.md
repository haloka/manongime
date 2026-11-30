# cnime-decode-ipc-probe

M0.7.1c 增强解码组件探针。它连接隔离的真实用户引擎宿主，验证：

- minor 1 会话协商 `CAPABILITY_DECODE` 和非空 engine generation；
- 首次 Decode 返回有界候选，响应 identity 与 frame identity 一致；
- 同一 generation 固定请求继续成功；
- 不同 generation 返回显式 `GenerationUnavailable`，不静默切换语义。
- `--expected-correction keyboard-neighbor|missing-letter|fuzzy-initial|fuzzy-final|none`
  可把纠错类型加入门禁；例如 `nihoutao` 必须命中“猕猴桃”且报告邻键纠错。
- `--expected-top-candidate <词>` 进一步断言首选词，适合证明上下文排序器确实改变了
  generation 首位，而不只是目标词碰巧出现在候选列表中。
- `--cases <keystroke-cases.tsv> --snapshots-out <path> --deadlines-out <path>` 按动作
  顺序通过真实 IPC 重放全部用例，输出 `cnime-keystroke-v1` 逐步 Top-16 候选快照
  和逐 case 超时审计；Backspace、Delete、左右移动、Home/End 和 Esc 在探针内重建
  raw composition，Space/Tab 选择暂不属于重放输入。批量回放记录超过 45 ms 的请求
  后继续完成整轮，普通单用例探针仍把超时视为失败。

轨迹模式只读取显式提供的离线用例，不监听系统按键。该工具只用于工程自动门，不是
发布给终端用户的诊断界面。
