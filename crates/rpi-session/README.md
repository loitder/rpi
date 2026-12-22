# rpi-session

纯同步的会话域模型、目录型 Schema v4 持久化引擎与无锁会话存储，服务于 `rpi-harness`、`rpi-server` 及离线运维命令。

## 设计边界

- **零异步与零上层依赖红线**：仅依赖 `rpi-protocol`、`serde`、`serde_json`、`sha2`、`tempfile`、`thiserror`，零 `tokio` / `rpi-ai` / `rpi-agent` / `rpi-policy` / `rpi-config` 依赖。
- **单会话自包含目录（Schema v4）**：每个持久化会话对应 `$RPI_HOME/sessions/ses_*/`，包含：
  - `events.jsonl`：唯一真相源追加日志（`SCHEMA_VERSION = 4`，单调递增 `recordSeq`）；
  - `meta.json`：原子写入的可自愈摘要侧车（供列表、搜索与筛选加速）；
  - `artifacts/art_*`：内容寻址的外置大工具输出、媒体与子目录 `AGENTS.md` 载荷（`ArtifactStore`）；
  - `backups/`：崩溃修复截断前保留的损坏尾行备份。
- **读写彻底解耦**：活跃会话由 `SessionLog` 独占写锁并在每次事实落盘时执行 `sync_data`；未加载会话的列举、前缀解析、分页查询、`fork`、脱敏 `export`、`gc` 与 `repair` 由 `SessionStore` 纯只读无锁完成。

## 核心类型

| 类型 | 职责 |
| --- | --- |
| `SessionLog` | 单会话唯一写句柄，封装 `Memory` / `Draft`（延迟物化）/ `Persisted` 存储态、`sync_data` 提交屏障与崩溃恢复 |
| `SessionState` | 从 `events.jsonl` 确定性归约出的内存状态机：同时投影 `Session` 名片、UI `Item`/`Run`/`StepSummary` 流与供给 `build_session_context` 的活动分支原料（含 `effective_prunes`、`window_baseline_env`、`last_step_telemetry`） |
| `SessionTree` / `HistoryNode` | 不可变 Git 风格对话树（`User` / `Assistant` / `ToolResult` / `Compaction` 四类节点）与分支游标（`head`） |
| `ArtifactStore` | 同会话 `art_*` 外置载荷写入、元数据校验与 1-based 按行分页读取 |
| `SessionStore` | 跨会话无锁目录扫描、`meta.json` 自愈、唯一短前缀解析、`fork`（完整继承有效环境基线与引用 Artifact）、脱敏 `export`、`gc` 与 `repair` |

完整存储规范、事件字典与恢复状态机见 [会话管理与 Schema v4 存储规范](../../docs/session-management/README.md)，整体分层见 [整体架构](../../docs/architecture.md)。
