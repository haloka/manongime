# ime-core

确定性、平台无关输入状态机。M0.2 增加固定候选、稳定 ID、分页冻结以及键盘/宿主
Behavior 选择；它仍只产生带 context epoch 和操作序号的文档动作，Windows/TSF 写入由
`ime-tip-windows` 在合法 edit session 中完成。
