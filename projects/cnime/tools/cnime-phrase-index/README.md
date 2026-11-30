# cnime-phrase-index

R4 紧凑短语索引的只读 Rust 工具。索引通过 `memmap2` 映射，不在启动时展开为
Rust 堆对象。

命令：

- `inspect`：校验 header/section/桶范围，可选完整前缀词典审计；
- `parity`：对比 Python 导出的跨 section 查询夹具；
- `benchmark`：测量 release 查询延迟、映射大小和 Windows 进程工作集。

该工具当前证明 mmap 格式、跨语言一致性和桶查询资源门；完整 hybrid 合并、RRF 与
产品 next-word 调度仍需在后续轮次下沉 Rust。
