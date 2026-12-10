# cnime-replay

`cnime-replay` 用确定性 TSV 事件重放输入法的组合、候选、异步模型和提交时序。

```powershell
cargo run -p cnime-replay -- run `
  --scenarios benchmarks/fixtures/replay `
  --lexicon artifacts/lexicon/prototype.bin `
  --out artifacts/replay --top-k 16
```

支持的动作：`context`、`key`、`backspace`、`model`、`space`、`navigate`、
`caret`、`focus-lost`、`focus-gained`、`privacy-on`、`privacy-off`。模型结果格式为：

```text
generation;候选=分数|候选=分数
```

只有 generation 与当前 composition 完全一致、仍有焦点、非隐私模式且用户尚未
开始候选交互时才允许更新排序。回放报告把空格提交匹配、迟到结果、交互锁、候选
跳项和模型结果延迟作为独立门控。
