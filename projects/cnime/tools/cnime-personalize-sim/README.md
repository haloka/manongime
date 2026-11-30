# cnime-personalize-sim

该工具验证本地个性化的边界，而不是保存用户原文：

- 只在用户纠正当前首选时更新。
- 特征限定为当前拼音、候选稳定 ID 和最近 1/2/3/4/6/8 个字符的哈希。
- 状态快照只包含数值哈希、权重、更新时间和更新次数，不包含上下文、应用名或历史。
- 隐私模式和空上下文绝不写入。
- 权重按事件步数半衰、绝对值封顶，并按容量淘汰最旧弱特征。
- 最近 128 次纠正可在进程内逐次撤回；用户也可一次清空全部学习。
- 撤回日志不持久化，快照仍只包含当前数值哈希状态。

```powershell
cargo run -p cnime-personalize-sim -- run `
  --scenario benchmarks/fixtures/personalization/xianjin.tsv `
  --out artifacts/personalization `
  --snapshot artifacts/personalization/state.bin
```

这只是 P1 算法/数据最小化模拟器。M3 仍需决定真实物理格式、DPAPI、事务、迁移、
损坏恢复和用户可见的管理界面。
