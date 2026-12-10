# cnime-eval

`cnime-eval` 是 CNIME 的离线评测工具。它不进入输入法安装包，也不依赖
Python、Rime 或 ONNX Runtime。

当前命令：

- `inspect-rime`：解析 Rime 主词典的 `import_tables`，统计默认启用词库并输出问题清单。
- `eval-lexicon`：用冻结 TSV 用例评估显式拼音词条的 Top-1、Recall@K 和 MRR。
- `score-ranking`：统一计算候选重排预测文件的排序指标。
- `score-next-word`：统一计算下一词 Top-3、MRR 和覆盖率。
- `score-keystrokes`：评分离线按键动作轨迹和逐步候选快照，输出最终 Top-1、
  Recall@5/16/64、MRR@5、首次可选步骤、按键节省率、Top-1 变化和延迟分位数。
- `build-error-ledger`：强制五轮完全一致后，为每个用例输出唯一的词库、纠错路径、
  生成、代价剪枝、最终剪枝、排序、稳定性或超时归因。
- `assess-models`：依据资源和许可证门槛筛选模型，不冒充质量评测。

工具刻意只使用 Rust 标准库，保证初期在干净 Windows 环境中也能构建。模型
训练、ONNX 导出和量化将在后续 Python 工具包中建立，输出继续交给本工具评分。

按键轨迹命令只读取操作者显式提供的本地 TSV，不采集系统按键，也不进入产品安装包：

```powershell
cargo run -p cnime-eval -- score-keystrokes `
  --cases benchmarks\data\keystroke-quality-smoke.tsv `
  --snapshots benchmarks\fixtures\keystroke-snapshots-smoke.tsv `
  --out artifacts\evaluation\fixture-keystrokes
```

错误账本的诊断 TSV 固定为八列：

```text
case_id correction_kind correction_path lexicon_hit correction_path_available generation_rank after_cost_rank deadline_exceeded
```

空 rank 表示该阶段没有目标；布尔值使用 `0/1`。`--snapshot-rounds` 接收分号
分隔的五个快照文件，同一文件也可用于验证评测器本身的确定性。

运行完整基线：

```powershell
pwsh -File scripts/run-evaluation.ps1 -RimeIcePath C:\tmp\cnime-rime-ice
```
