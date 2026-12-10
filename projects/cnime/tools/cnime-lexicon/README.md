# cnime-lexicon

`cnime-lexicon` 是 CNIME 的 P0 系统词典格式与全拼解码原型。它提供：

- 从两列/三列 TSV 编译版本化二进制词典。
- 从 Rime `*.dict.yaml` 读取显式拼音和活动的 `import_tables`。
- 连续全拼的有界歧义切分，例如 `xianjin` 同时保留 `xian jin` 和 `xi an jin`。
- 相同拼音候选召回、稳定候选 ID 和有界 beam 整句解码。
- 文件长度、条目数、UTF-8、稳定 ID 和 CRC32 损坏校验。

TSV 格式：

```text
term\tpinyin\tweight
先进\txian jin\t300
现金\txian jin\t200
```

运行：

```powershell
cargo run -p cnime-lexicon -- compile --source benchmarks/data/lexicon-prototype.tsv --out artifacts/lexicon/prototype.bin
cargo run -p cnime-lexicon -- query --model artifacts/lexicon/prototype.bin --pinyin xianjin --top-k 5
cargo run -p cnime-lexicon -- decode --model artifacts/lexicon/prototype.bin --pinyin shiyongxianjinmoxing --top-k 5 --beam-width 64
```

没有显式拼音的 Rime 行会统计为 `skipped_missing_pinyin` 并跳过。本工具不猜测多音
字读音；自动注音需要独立、可复核的生成阶段。
