# cnime-ngram

面向本地输入法实验的标准库 Rust 词级 n-gram 工具：

- `encode`：从已分词的 UTF-8 句子建立有上限词表和紧凑 token ID 文件。
- `train`：训练 1～5 阶计数，按阶频次剪枝，并为每个上下文只保留 Top-K 后继词。
- `evaluate`：在作品/作者隔离的验证或测试 token 上计算 Recall@1/3、MRR@3 和回退阶数。
- `benchmark-runtime`：验证批量 5-gram 查询与有界上下文缓存的结果一致性、冷/热吞吐和命中率。
- `benchmark-int8-shortlist`：生成明确标为非产品候选的格式夹具，验证 INT8
  模型往返、标量/批量一致性和固定 shortlist 吞吐。

运行时模块还提供固定宽度 INT8 shortlist ranker：权重、特征分别带显式
scale，使用 `i32` 点积并支持批量排序。只有通过冻结质量门的排序器才能导出该格式；
被否决的研究模型不得进入产品指针。

模型是“Top 后继预测器”，不是完整 ARPA 概率模型。它直接对应输入法最多显示三个
下一词的职责，体积小于保留所有概率边的通用 KenLM 模型。正式比较仍应补充 KenLM
或其他标准 backoff 实现作为对照。
