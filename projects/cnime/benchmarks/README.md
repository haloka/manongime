# CNIME 评测资产

本目录只保存可复现的配置、冻结用例和外部来源锁定信息，不保存第三方词库、
模型权重或正式评测输出。

## 目录

- `config/initial-policy.conf`：与性能预算一致的初始硬门槛。
- `data/lexicon-smoke.tsv`：首轮词库召回与静态权重用例。
- `data/next-word-smoke.tsv`：下一词评测格式和初始用例，尚未冻结为发布集。
- `data/keystroke-quality-smoke.tsv`：合成按键动作轨迹，只验证轨迹评分合同。
- `data/keystroke-quality-v0.tsv`：50 条多领域精确输入、20 条确定性单错、11 条
  联合噪声（双错、相邻颠倒、重复字母）和 5 条编辑轨迹的首份工程冻结集；仍是
  synthetic v0，不替代经同意的真实研究轨迹。
- `data/keystroke-quality-v1.tsv`：完整保留 v0 的 86 条轨迹，再增加用户报告的
  `xunlianma -> 训练吗` 多词边界与句末语气词用例，共 87 条；v0 历史成绩不回写。
- `fixtures/keystroke-snapshots-smoke.tsv`：上述合成轨迹的逐步候选快照，不代表
  当前引擎实测成绩。
- `fixtures/`：只验证评分工具的示例预测，不能作为模型成绩。
- `model-candidates.tsv`：模型工程短名单和许可证状态。
- `sources.lock.tsv`：第三方评测数据源的固定修订。
- `m0-5-runtime.lock.tsv`：M0.5 ONNX Runtime 包、DLL、API 和 Rust 绑定固定版本。
- `m0-5-model.lock.tsv`：M0.5 工程模型的身份、训练数据和四个发布文件哈希；标记为
  `engineering-only`，不得把三例夹具结果描述成正式中文质量。

正式模型质量报告必须使用来源隔离的训练、验证和冻结发布测试集；本目录中的
smoke 用例只负责暴露明显错误和验证流水线。

真实按键质量集只允许三类来源：`synthetic`、权利已核验的 `licensed`，以及通过
独立研究同意、撤回和去标识流程产生的 `consented-deidentified`。产品诊断与自动学习
不得记录原始按键、完整句子、应用名、窗口标题或文档路径；研究原始记录不得直接提交
本仓库。
