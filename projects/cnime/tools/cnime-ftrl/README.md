# cnime-ftrl

`cnime-ftrl` 是候选重排的确定性稀疏线性基线。它只读取 `cnime-dataset` 生成的
平面 TSV，训练时只使用 `split=train`。二进制 feature schema 2 是旧生产特征：包含基础
权重/名次、候选、领域、拼音、输入模式、纠错种类/代价/次数、分段数、上下文长度以及最近
1/2/3/4/6/8 个字符和候选的交叉特征。schema 3 增加 `cnime-context-features-v2`
归一化单元、ASCII/数字类别和单元后缀。新训练固定写 feature schema 4，并增加“最近分句
后缀 + 首音节 + 候选首字”的边界特征；读取器继续兼容 schema 2/3。未通过配对评测和真实
选择 shadow 门的 schema 4 不得接管生产排序。`source_class` 和 `source_group` 只参与审计，
不进入模型。

```powershell
cargo run -p cnime-ftrl -- train `
  --data artifacts/dataset/prototype-ranking.tsv `
  --hard-negatives artifacts/dataset/insertion-hard-train.tsv `
  --out artifacts/ftrl/prototype.ftrl --epochs 30 --dimension 262144

cargo run -p cnime-ftrl -- predict `
  --model artifacts/ftrl/prototype.ftrl `
  --data artifacts/dataset/prototype-ranking.tsv `
  --out artifacts/ftrl/test-predictions.tsv --split test

cargo run -p cnime-ftrl -- evaluate `
  --model artifacts/ftrl/prototype.ftrl `
  --data artifacts/dataset/prototype-ranking.tsv `
  --out artifacts/ftrl/test --split test

cargo run -p cnime-ftrl -- inspect `
  --model artifacts/ftrl/prototype.ftrl

cargo run -p cnime-eval -- score-ranking `
  --predictions artifacts/ftrl/test-predictions.tsv --out artifacts/ftrl/test-score
```

数据加载会拒绝 source group 或相同样本内容跨 split。`evaluate` 同时报告基础排序和
模型的配对改善/回退、MRR、LogLoss、Brier 与 10 桶 ECE；数据审计会把 synthetic、
领域和样本量不足写成产品晋升阻断。`explain` 按候选输出贡献最大的特征。

产品 generation 使用同一 feature schema，但把 domain 固定为 `unknown`：应用名和窗口
信息不属于输入协议。当前 correction ranker 只在 `ExtraLetter` 解码池上运行，且只有
模型置信度至少 `0.90`、相对基础首选领先至少 `0.50` 时才把一个既有候选提到首位；
其他候选保持原顺序，精确输入和其他纠错类型完全不改序。首词边界分支比较有上下文与空上下文
的 logit 增益并记录稳定 ID 名次；生产仅允许短语边界索引确认、相同完整后缀和有界分差的
首字替换，完整 shadow 排名继续用于观察未晋升候选。
