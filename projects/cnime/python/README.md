# CNIME 神经模型训练工具

训练工具使用 Python/PyTorch，产品运行时仍由 Rust 和 ONNX Runtime 承担。隔离环境：

```powershell
python -m venv --system-site-packages .venv-cnime
.\.venv-cnime\Scripts\python.exe -m pip install -r python\requirements-train.txt
$env:PYTHONPATH = "$PWD\python"
python -m unittest discover -s python\tests -v
```

端到端原型：

```powershell
pwsh -File scripts\run-neural-baseline.ps1 -Architecture gru
pwsh -File scripts\run-neural-baseline.ps1 -Architecture transformer
pwsh -File scripts\run-model-benchmark.ps1 -Architecture gru
pwsh -File scripts\run-model-benchmark.ps1 -Architecture transformer
```

流水线同时产出 PyTorch 权重、模型配置、训练指标、模型卡、FP32 ONNX、导出一致性
报告、动态 INT8 ONNX 和量化覆盖报告。量化报告明确统计真正替换的矩阵算子，不把
文件名含 `int8` 当成量化成功。

当前下一词采用离线 causal Transformer 与紧凑 5-gram 插值教师，候选经 compact
phrase mmap index 召回，再由 8,192 特征的 INT8 domain residual shortlist 排序。
早期 GRU、层级边界生成、subword retriever 和动态槽位实现已删除；失败结论保留在
最终证据中。

列表教师仍可使用 `--base-feature-dim 9` 读取基础分、排名、1～5 阶统计分数、
候选词数和候选字数。

9 维是教师专用的特权信息合同；旧产品模型和蒸馏学生默认保持 2 维。教师 logit 通过
`scripts/attach-ranking-teacher-scores.py` 写入离线数据，学生使用温度 KL 与硬标签共同
训练，运行时不需要教师或五阶特征输入。

`--init-model-dir` 可将结构相同的 2 维模型热启动到 9 维教师；共享张量原样加载，新增
特征权重从零开始，避免换数据合同的同时丢掉已经学到的上下文表示。

性能工具保存逐请求原始延迟、冷进程启动、线程设置、模型哈希、Windows 硬件快照、
工作集/私有内存和门控结果。它运行在 Python 宿主中，只用于模型筛选，不能替代后续
Rust 模型宿主、TSF/IPC 端到端和 Low/Target 真机报告。
大型冻结 JSONL 必须用 `--max-cases` 固定延迟夹具规模，避免把整份评测数据的常驻
内存误记为模型宿主开销；报告仍记录实际 case 数、预热、轮次和请求数。
