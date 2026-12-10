# cnime-dataset

`cnime-dataset` 从分词后的连续文本生成候选重排 JSONL。每个训练样本包含有限左
上下文、规范拼音、正确词、同音困难候选、稳定候选 ID、基础权重、来源组和冻结
split。多音词在无法从现有数据消歧时会跳过，禁止用最高频读音冒充正确读音。

```powershell
cargo run -p cnime-dataset -- build `
  --source benchmarks/fixtures/dataset `
  --lexicon artifacts/lexicon/prototype.bin `
  --out artifacts/dataset/prototype-ranking.jsonl `
  --domain mixed --source-class synthetic `
  --context-chars 64 --top-k 16 --min-candidates 2 --max-cases 10000

cargo run -p cnime-dataset -- measure-recall `
  --source benchmarks/fixtures/dataset `
  --lexicon artifacts/lexicon/prototype.bin `
  --out artifacts/dataset/prototype-recall.json `
  --top-k 64 --max-tokens 100000

cargo run -p cnime-dataset -- validate-contrast `
  --cases benchmarks/data/homophone-contrast.tsv `
  --lexicon artifacts/lexicon/prototype.bin

cargo run -p cnime-dataset -- mine-insertion-hard-negatives `
  --ranking artifacts/dataset/prototype-ranking.jsonl `
  --lexicon artifacts/lexicon/prototype.bin `
  --out artifacts/dataset/insertion-hard-train.tsv `
  --split train --sample-modulus 10 --max-cases 50000 `
  --top-k 16 --two-insertions true

cargo run -p cnime-dataset -- mine-insertion-hard-negatives `
  --ranking artifacts/dataset/prototype-ranking.jsonl `
  --lexicon artifacts/lexicon/prototype.bin `
  --out artifacts/dataset/all-corrections-hard-train.tsv `
  --split train --sample-modulus 10 --max-cases 100000 `
  --top-k 16 --two-insertions true --all-corrections true
```

输入 `.txt` 每行是一句，词之间用空白分隔。文件名含 `validation`/`valid`/`dev`
或 `test` 时分别进入对应 split，其余进入 `train`。正式语料仍须在更上游按来源、
作者或文档分组，不能仅依赖文件名拆分。

`measure-recall` 不把目标强行插回候选池；OOV、多音字无法消歧以及超过 Top-K 都按未
召回统计。它用于先区分“词库没有目标”和“候选已经存在但排序失败”，不能替代逐键
端到端评测。

v2 平面 TSV/JSONL 还固定 `source_class`、输入模式、纠错种类/代价/次数和分段数。
允许的来源只有 `synthetic`、`licensed`、`consented-deidentified`；当前文本构建器
生成 exact/none/0/0/1，真实轨迹派生器以后必须显式填充，不允许缺字段后假装无纠错。

`mine-insertion-hard-negatives` 不按词表静态猜负例：它对指定 split 的规范拼音施加一到
两处有界 QWERTY 邻键插入，再调用产品 `IncrementalDecoder`；只有“目标仍在候选池、
但真实解码首选错误”的 observed confuser 才写出。训练只能使用 `--split train` 产物；
validation/test 只能独立挖掘后评估，不能并入 `train --hard-negatives`。

`--all-corrections true` 使用同一真实解码器扩展到邻键替换、相邻转置、漏键、多键插入、
模糊声母和模糊韵母。每个变体必须由解码器确认实际纠错类型、目标仍被召回且基础首选
错误后才写入；报告按纠错类型计数。该开关不改变旧的仅插入模式及其稳定 case ID。
