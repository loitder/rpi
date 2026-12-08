# rpi-protocol

本地调用与后续远程接入共用的最小公共数据契约，仅依赖 serde 和 serde_json。

- `PromptInput`：新的文本任务。
- `SessionId`：稳定会话标识，支持格式校验与日志恢复。
- `RunId / EntryId`：会话内递增的运行、树节点标识；不能当作跨会话身份。
- `RunResult / RunOutcome`：已结算任务的结果、最后一个不含工具调用的完整回答、请求计数和失败诊断；包括恢复时的 `Interrupted`。
- `DisplayEvent`：有界、尽力投递的运行、文本与工具展示事件。开始通知和最终结算结果有明确区别。

类型不包含模型凭证、Core AgentState、存储条目或网络请求封装。Runtime 的 `SessionView / RuntimeEvent` 由 `rpi-harness` 导出；`record_seq` 是已提交事实位置，`event_seq` 是临时展示游标。远程协议尚未实现。
