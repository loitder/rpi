# Codex App Server 协议调研

调研日期：2026-12-09。目标：理解 Codex 如何向桌面应用、IDE 和其他交互客户端暴露 Agent 能力，并为 rpi 后续 server/client 设计提供参考。

证据分为三层：官方在线文档；`openai/codex` 固定源码快照 `6925d03c7eeb18d9fbaa6f0821f101043c23f3a1`（提交时间 2026-12-09 03:42:47 UTC）；本机 `codex-cli 0.174.0` 的 Schema 导出与 stdio 冒烟验证。源码快照不等于本机二进制的构建版本，在线文档也可能先于或落后于二者。下文区分已核验行为、版本差异和面向 rpi 的设计建议。

## 1. 主要结论

Codex App Server 是面向交互产品的、有状态、双向 JSON-RPC 控制接口。它在 Codex 执行引擎之上，统一提供身份认证、会话与历史、任务控制、流式展示、权限审批以及客户端工具回调。官方将其定位为深度产品集成接口；CI、批处理等自动化场景优先使用 Codex SDK。[S1]

对 rpi 最有价值的设计有五点：

1. **以 Thread / Turn / Item 建立客户端模型。** Thread 是长期对话，Turn 是一次用户任务，Item 是消息、命令或工具等可展示单元。客户端不必理解模型服务的原始事件或内部 Agent 循环。
2. **把请求响应、状态通知和服务端请求分开。** `turn/start` 返回受理后的任务身份；最终结果通过 `turn/completed` 表达；审批和工具回调则是需要客户端应答的反向 RPC。
3. **流式展示与历史读取互补。** 增量用于低延迟 UI，完成 Item 用于收敛当前状态，历史分页用于重连与重新打开会话。不能假定所有通知都可从某个持久游标补发。
4. **能力声明和精确版本绑定同样重要。** `experimentalApi` 控制实验接口，CLI 可以生成与自身版本匹配的 TypeScript / JSON Schema。能力开关不等于完整版本协商。
5. **远程协议要保留执行宿主的边界。** 连接鉴权、模型账户认证、工具审批和 OS 沙箱分别解决不同问题，不能通过一个“已登录”或“已批准”状态统一替代。

建议 rpi 借鉴协议结构，优先设计自己的最小控制面；只有明确需要连接 Codex 客户端时，再建立有版本范围的兼容适配器。完整复刻 App Server 会同时引入认证、历史投影、文件系统、进程、插件等大量产品语义。

## 2. 定位及相关接口的区别

```mermaid
flowchart LR
    Client[桌面应用 / IDE / 自定义客户端] <-->|App Server 双向 RPC| Server[Codex App Server]
    Server --> Core[Codex 执行引擎]
    Core --> Model[模型服务]
    Core --> Local[文件 / Shell / 执行环境]
    Core <-->|MCP| Tools[MCP 工具服务]
    SDK[Codex TypeScript SDK] --> Exec[codex exec]
    Exec --> Core
```

| 接口 | 主要对象与责任 | 适用场景 |
| --- | --- | --- |
| 模型 API，例如 Responses | 模型输入、生成、模型侧工具协议；调用方负责业务会话与执行编排 | 自建 Agent 引擎 |
| Codex SDK / `codex exec` | 启动 Codex 执行任务，获取结果或执行事件 | 自动化、CI、脚本 |
| Codex App Server | 长期 Thread、任务控制、历史、审批、配置、认证及客户端回调 | IDE、桌面、交互式产品 |
| MCP | 工具、资源及相关交互；在这里由 Codex 作为 MCP 客户端访问下游服务 | 接入业务工具与外部知识 |

在核对快照中，TypeScript SDK 的 `Codex` 创建 `CodexExec`，`Thread.runStreamed` 再调用其执行接口，因此不能把它直接当作 App Server 的类型化客户端。[S12] App Server 与 MCP 都使用双向消息，并不意味着两者方法、初始化或数据对象兼容。

## 3. 消息封装与传输

### 3.1 JSON-RPC 的实际线格式

官方称其为 JSON-RPC 2.0，但线上消息省略 `"jsonrpc":"2.0"`。接入时需要确认所用 JSON-RPC 库能处理这种格式。[S1]

```json
{"id":"c-1","method":"thread/read","params":{"threadId":"thr_example"}}
{"id":"c-1","result":{"thread":{"id":"thr_example"}}}
{"id":"c-2","error":{"code":-32600,"message":"Not initialized"}}
{"method":"turn/started","params":{"threadId":"thr_example","turn":{"id":"turn_example"}}}
```

以上是封装示意，`Thread` / `Turn` 内容省略了其他字段，不能作为完整响应 Schema。实际类型以目标版本生成物为准。

| 消息形状 | 含义 | 客户端处理 |
| --- | --- | --- |
| 有 `method`，有 `id` | RPC 请求，可能来自任一方向 | 按方法分发，最后回复同一个 `id` |
| 有 `method`，无 `id` | Notification | 更新订阅状态或 UI，不回复 |
| 无 `method`，有 `id` 和 `result` / `error` | RPC 响应 | 匹配本端发出的待完成请求 |

本机生成的 `RequestId` 支持字符串或 `int64` 整数，不能只按数字解析。客户端请求和服务端请求属于不同方向；两边可能使用相同数值 ID，分发时必须先判断消息形状。客户端自行生成的 ID 可使用字符串，避免 JavaScript 大整数精度问题。Schema 描述的是单个消息对象；本文未确认 JSON-RPC batch 的支持情况，集成时按逐条消息发送。

### 3.2 传输方式

| 启动选项 | 消息边界 | 主要用途与限制 |
| --- | --- | --- |
| `--listen stdio://`，也是默认值 | 每行一个 JSON 对象，JSONL | 客户端托管本地子进程；stdout 用于协议，stderr 单独处理 |
| `--listen ws://IP:PORT` | 通常每个 WebSocket text frame 一个消息 | 长驻服务及远程客户端；官方仍标注 experimental and unsupported |
| `--listen unix://` / `unix://PATH` | Unix socket 上通过 HTTP Upgrade 建立 WebSocket | 默认 control socket 或指定 socket；不能当作原始 JSONL socket |
| `--listen off` | 不暴露本地 transport | 特殊宿主或其他内部连接场景 |

快照实现还包含可选 WebSocket 压缩，普通客户端可从未协商压缩的基础模式开始。不要把 transport 特有能力写成全部连接都具备的通用保证。[S1][S10]

WebSocket 入口同时提供 `/readyz`、`/healthz`，成功表示相应 HTTP 探针状态，不代表模型账户、工具或任务可用。带 `Origin` 的请求会被中间件拒绝，因此网页中的原生 WebSocket 不能直接假定可连；浏览器产品应通过受控后端接入或另行核实支持方式。[S1][S10]

**文档与源码差异：** 在线文档写非 loopback listener 在 rollout 期间默认可能允许无认证连接；本次源码快照的 `start_websocket_acceptor` 已明确拒绝启动未配置鉴权的非 loopback listener。本文未对已安装二进制验证这一分支，部署时应绑定版本并显式配置鉴权，不依赖默认值。[S1][S10]

## 4. 初始化、能力与版本

每个新连接独立初始化：发送一次 `initialize`，等待响应，再发送 `initialized` notification，之后发业务请求。[S1][S3]

```json
{"id":"init-1","method":"initialize","params":{"clientInfo":{"name":"rpi_research_client","title":"rpi research","version":"0.1.0"},"capabilities":{"experimentalApi":false}}}
{"method":"initialized","params":{}}
```

`initialize` 响应包含 `userAgent`、`codexHome`、`platformFamily`、`platformOs`。`clientInfo` 是客户端身份元数据，会影响上游请求标识；它不是账户认证，也不能替代 transport token。[S3]

主要能力包括：

| 能力 | 作用 | 接入注意点 |
| --- | --- | --- |
| `experimentalApi` | 允许实验方法、字段和相关通知 | 默认关闭；不能据此推断所有新字段或功能都可用 |
| `optOutNotificationMethods` | 按精确方法名抑制本连接通知 | 无通配符或前缀匹配；不要关闭客户端完成判定所需的通知 |
| `requiredHumanApproval` | 支持必须由人进行单次决策的 `humanCommand` 审批 | 快照中要求实验能力；不能提供“会话内全部允许”替代 |
| `requestAttestation` | 接受 `attestation/generate` 反向请求 | 特定宿主集成能力，普通客户端不必启用 |
| MCP extension 声明 | 声明可处理的 MCP 扩展交互 | 当前源码提供 `extensions`；旧的表单能力开关仍有兼容路径 |

能力在源码中按连接保存；initialize processor 的注释也明确指出，共享 Thread 上不同客户端的实验能力可能带来跨客户端问题。多客户端服务不能只考虑发起任务的那个连接。[S3][S9]

协议主业务定义集中于 `protocol/v2/`，初始化仍来自 `v1` 类型，且有遗留方法共存。这里的 v2 是源码和类型组织方式；线上方法使用 `thread/start`，没有统一 `/v2/` URL 或必须填写的版本字段。[S2]

应从将要部署的二进制生成类型并保存：

```sh
codex --version
codex app-server generate-ts --out ./generated/codex
codex app-server generate-json-schema --out ./generated/codex-schema
# 需要实验接口时，单独导出并审查：
codex app-server generate-json-schema --experimental --out ./generated/codex-schema-experimental
```

本机 `0.174.0` 验证了默认导出会过滤 `ThreadStartParams.dynamicTools`，`--experimental` 导出包含该字段。升级时除了更新生成类型，还需要检查默认值、取消、权限作用域和历史分页等行为变化；新增可选字段和语义兼容是两个问题。

## 5. Thread / Turn / Item 数据模型

| 对象 | 含义 | 身份及生命周期 |
| --- | --- | --- |
| Thread | 用户与 Agent 的长期对话 | `threadId`；可持久化、读取、恢复、分叉、归档 |
| Turn | 一次用户请求及随后 Agent 为此开展的工作 | `turnId`；可能含多次模型生成和多次工具调用 |
| Item | 用户输入、Agent 消息、命令、文件修改、MCP 调用等单元 | `itemId`；通常有开始、增量、完成事件 |
| RPC request | 一次协议调用 | JSON-RPC `id`；与上述业务身份独立 |
| Approval callback | 某一次待决审批 | RPC `id` 用于应答；部分子审批另有 `approvalId` |

重要的是 **Codex Turn 不等于一次模型 completion**。对本仓库，Codex Thread 更接近 rpi Session，Codex Turn 更接近 rpi Run，而不是 `rpi-agent` 内部每次模型请求所在的 Turn。错误映射会造成工具调用后“开始新任务”、取消目标错误及历史分组错误。[S1][S5][S13]

Thread 状态是 `notLoaded`、`idle`、`systemError`，或 `active` 加 `activeFlags`；已核对的 active flag 包括 `waitingOnApproval`、`waitingOnUserInput`。Turn 状态包括 `inProgress`、`completed`、`failed`、`interrupted`。等待审批仍属于运行中的任务，不能显示成已完成。[S4][S5]

Item 的类型化联合包括 `userMessage`、`agentMessage`、`reasoning`、`commandExecution`、`fileChange`、`mcpToolCall`、`dynamicToolCall`、协作调用、搜索和上下文压缩等。客户端应为未知类型提供降级展示，避免升级后整个会话无法读取。[S6]

`agentMessage.phase` 可区分 commentary、partial answer、final answer；具体可用值依版本。不能把任意一条 Agent 文本或一次 `item/completed` 当成整个任务的最终答案。

## 6. 核心 API 与执行流程

### 6.1 API 分组

以下是接入时优先关注的接口，不是全部方法清单。方法和字段是否实验，应检查目标版本生成物。[S1][S2]

| 分组 | 代表方法 / 通知 | 作用 |
| --- | --- | --- |
| 初始化 | `initialize`、`initialized` | 建立连接身份和能力 |
| 会话管理 | `thread/start`、`resume`、`fork`、`read`、`list`、`loaded/list`、`unsubscribe` | 创建、发现、加载和释放会话 |
| 历史 | `thread/turns/list`、`thread/items/list`、`thread/revert` | 分页读取和调整会话历史 |
| 任务控制 | `turn/start`、`turn/steer`、`turn/interrupt` | 开始、追加输入、取消 |
| 运行事件 | `turn/started`、`turn/completed`、`item/started`、`item/completed`、各类 delta | 驱动客户端展示 |
| 审批 | `item/commandExecution/requestApproval`、`item/fileChange/requestApproval`、`item/permissions/requestApproval` | 执行前等待外部授权 |
| 用户及工具回调 | `item/tool/requestUserInput`、`item/tool/call`、`mcpServer/elicitation/request` | 向宿主请求输入或工具执行 |
| 配置与账户 | `model/list`、`config/read`、`configRequirements/read`、`account/read`、`account/login/start` | 选择模型、查看配置与认证 |
| 扩展产品能力 | Skills、Apps、MCP、进程、文件系统、项目及远程控制等接口 | 依集成范围选择实现 |

表格中的 `resume` 等缩写均属于同一行的 `thread/` 前缀。

### 6.2 一次任务的典型交互

```mermaid
sequenceDiagram
    participant C as Client
    participant S as App Server
    participant A as Codex 执行引擎
    C->>S: initialize(id=c1)
    S-->>C: result(id=c1)
    C->>S: initialized
    C->>S: thread/start(id=c2)
    S-->>C: result(thread)
    C->>S: turn/start(id=c3, threadId, input)
    S-->>C: result(turn, inProgress)
    S->>A: 推进任务
    S-->>C: turn/started / item/started
    S-->>C: item/agentMessage/delta
    opt 操作需要审批
        S->>C: item/commandExecution/requestApproval(id=s1)
        C-->>S: result(id=s1, decision)
        S-->>C: serverRequest/resolved
    end
    S-->>C: item/completed
    S-->>C: turn/completed(completed / failed / interrupted)
```

这是典型因果关系，不能据图断言所有 RPC 响应与 Notification 都严格按该排列到达。读取循环应在发送请求前启动，允许响应与事件交错，并按 thread / turn / item 身份归并。

客户端向已初始化且已创建 Thread 的连接发送：

```json
{"id":"run-1","method":"turn/start","params":{"threadId":"thr_example","input":[{"type":"text","text":"检查这个仓库的测试入口"}]}}
```

`turn/start` 返回的是 `Turn`，不是完整执行结果。模型、cwd、approval policy、sandbox 等配置可在适用接口传入，但某些 override 对后续 Turn 也是 sticky 的；快照中的字段注释反复注明 “this turn and subsequent turns”，不能统一理解成只影响本次调用。[S5]

### 6.3 追加输入、并发与取消

`turn/steer` 明确向当前运行 Turn 追加输入，要求 `expectedTurnId` 与当前任务匹配；没有运行任务或身份过期则失败，也不产生新的 `turn/started`。它不接受普通 `turn/start` 的模型、cwd 等覆盖配置。[S1][S5]

**容易误用的源码行为：** 当前 `turn_start_inner` 调用 `start_or_steer_turn`，并同时处理 `Started` 和 `Steered` 分支。即已有任务运行时，`turn/start` 可能向已有 Turn 注入输入，响应也可能返回已有 Turn ID；不能假设它必然创建新任务，也不能假定忙时总是拒绝。若产品需要“只给我刚才看到的任务追加输入”，应优先使用带 `expectedTurnId` 的 `turn/steer`。[S8]

不同 Thread 的事件可能交错；同一 Thread 的活动任务及追加输入受服务端状态约束。UI 应以服务端返回的身份为准，不以“第 N 次点击发送”自行推算 Turn ID。

`turn/interrupt` 指定 `threadId` 和 `turnId`。客户端发出后持续处理事件，最终根据对应 `turn/completed` 的状态收敛。当前快照还把 interrupt RPC 的应答与 listener 的终止处理关联，不能把取消固定实现为“收到立即 ACK 就丢掉所有状态”。网络超时、窗口关闭或 RPC future 被丢弃，都不等于服务端已经取消。[S8]

## 7. 流式事件、历史与重连

### 7.1 客户端状态如何收敛

| 信息 | 推荐用途 | 不能假定的内容 |
| --- | --- | --- |
| `item/started` | 建立展示单元 | 此时命令一定已经通过审批并开始执行 |
| `item/*/delta` | 增量文本、推理摘要、命令输出等即时展示 | 可以用来重建永久、无遗漏的日志 |
| `item/completed` | 用完整 Item 替换对应临时状态 | 等于整个 Turn 成功 |
| `turn/completed` | 结算这次任务，检查最终 status / error | 只要收到了就一定是 completed 状态 |
| 历史读取接口 | 重新打开、分页与断线后的状态恢复 | 返回值一定包含全部历史或全部实时草稿 |

官方要求把 `item/completed` 当作该 Item 的权威完成状态。计划的最终文本可能与 delta 拼接不完全相同；`turn/plan/updated` / `turn/diff/updated` 也不能替代完整 Item 流。当前版本已不再发出旧的 `item/fileChange/outputDelta`；`thread/compacted` 也有弃用路径，压缩以相应 Item 表达。[S1]

实现上可按 `(threadId, turnId, itemId)` 保存展示状态；delta 追加，完成 Item 覆盖。服务端请求另按 RPC ID 管理，避免一个命令 Item 对应多个审批时互相覆盖。该客户端组织方式是建议，不表示每个消息都包含相同字段。

### 7.2 读取与恢复不是同一个操作

`thread/read` 读取存储信息，不负责恢复运行时，也不订阅后续事件。`thread/resume` 重新打开 Thread，使后续输入继续追加，并参与事件订阅。`thread/start` 会为创建方建立订阅。[S1][S4]

当前在线文档及源码已倾向分页历史：

- `thread/read` 默认只读摘要；`includeTurns: true` 对分页 Thread 已标记弃用，应优先分页读取。
- `thread/turns/list` 默认从新到旧，返回不透明 cursor；`itemsView` 影响返回的是摘要、完整 Item，还是未加载状态。
- `thread/items/list` 默认从旧到新，可限定 `turnId`；底层历史必须支持 Item 分页，不支持时会返回错误。
- `turns: []` 或未加载 items 不能直接解释为会话从未有过历史。需要结合读取选项和历史模式判断。

`thread/unsubscribe` 移除本连接订阅。官方描述最后一个订阅者离开后，Thread 空闲达到延迟才会卸载，默认 60 秒并可配置；卸载会发 `notLoaded` 状态及 `thread/closed`。取消订阅、卸载、归档、删除和取消执行是不同操作。[S1]

`thread/revert` 调整持久分页会话历史，并不回滚工作区文件；旧的 `thread/rollback` 已不再是新集成应依赖的入口。[S1]

### 7.3 断线恢复策略

建议客户端采用以下步骤：

1. 连接断开时把未完成 RPC 标为结果未知，保留业务身份和草稿。
2. 新连接重新完成初始化；按需要 `thread/resume` 恢复订阅。
3. 读取 Thread / Turn / Item 当前状态，与断开前的缓存按身份合并。
4. 重新展示仍待决的服务端请求；收到 resolved 或终止状态时关闭旧提示。
5. 确认上一次调用是否生效后，再决定是否重新提交有副作用的请求。

当前实现对仍在内存中等待的 server request 保留 callback，并有向重连连接 replay 的路径；这是对待决交互的恢复，不是全部历史 Notification 的无限重放，也不证明审批能跨服务端进程重启继续有效。[S7][S9]

协议未在本文核对范围内建立全局 event sequence、通用 resume cursor 或普遍适用的幂等键保证。`clientUserMessageId` 等字段不能仅凭名字推断为所有操作提供 exactly-once。丢失 `turn/start` 响应后盲目重试，可能开始新任务，也可能向仍在运行的任务追加重复输入。

## 8. 审批与反向 RPC

### 8.1 审批是控制请求

服务端审批的应答例子：

```json
{"id":"server-request-example","result":{"decision":"accept"}}
```

这里的 `id` 必须原样使用收到的请求 ID；它不是 `itemId` 或 `approvalId`，也不需要另发 `method: approve`。真实服务端 ID 可能是整数。

| 请求方法 | 对象与关键内容 | 响应语义 |
| --- | --- | --- |
| `item/commandExecution/requestApproval` | thread / turn / item、command、cwd、reason、网络上下文、建议规则等 | 单次批准、会话批准、拒绝、取消；部分类型允许保存规则 |
| `item/fileChange/requestApproval` | 文件变更 Item、reason、可选 grantRoot | 批准 / 会话批准 / 拒绝 / 取消 |
| `item/permissions/requestApproval` | 请求的文件系统、网络等权限 | 返回允许的权限子集及 turn/session scope，不能扩大请求 |
| `item/tool/requestUserInput` | 问题列表、选项及可选自动处理时间 | 按问题 ID 返回答案；它是产品交互，不应统一渲染成危险操作确认 |
| `mcpServer/elicitation/request` | 下游 MCP 发起的 form、URL 等交互 | accept / decline / cancel 及对应内容 |

命令审批中的 `decline` 拒绝该动作，Agent 可以继续调整；`cancel` 会中断整个 Turn。`acceptForSession` 复用的是服务端定义的批准范围，不能在 UI 中解释为“本会话所有操作自动批准”。保存 execpolicy 或网络规则会影响未来匹配动作，属于另一种授权。[S6]

命令 Item 可以先发 started 再发 approval，此时只是可展示的待执行单元。协议 Item 生命周期不能用作工具已经跨过实际执行屏障的证明。

### 8.2 一项动作可能有多个审批身份

`itemId` 标识命令等展示单元；JSON-RPC `id` 标识本次反向调用；可选 `approvalId` 用于同一父 Item 下多个子审批，例如 shell bridge 子命令或 stdin 审批。客户端不能仅以 `itemId` 作为待审批表的唯一键。[S6]

`serverRequest/resolved` 表示某个待决请求已经回答或清理，应据此关闭相应 UI。多客户端可能同时看见提示，一个客户端回答后，其他客户端不能继续把旧请求当作有效授权入口。当前 outgoing sender 以 callback 表串行取出待决项；客户端仍应处理迟到应答或已失效请求。[S7]

若有 `networkApprovalContext`，应显示目标 host / protocol 等网络授权信息，不能一律把 `command` 当成人类应判断的完整动作。服务端还会按网络目标合并部分并发请求。[S1]

### 8.3 能力相关的审批差异

快照中的 `humanCommand` 属于实验接入：客户端需同时声明 `experimentalApi` 和 `requiredHumanApproval`，只允许单次 accept / decline / cancel；没有符合能力的客户端时拒绝该命令。已有会话批准或自动 reviewer 不能满足这种强制人工检查点。[S11]

`additionalPermissions` 和 `availableDecisions` 在当前类型中带实验标记，实际 outbound 字段过滤逻辑又存在专门实现。因此是否展示某按钮，应同时考虑目标 Schema、实际收到的请求以及动作类型，不要把一份固定按钮列表套用到所有版本。[S6][S9]

App connector 的副作用调用还可能通过用户输入交互请求授权，并不全走 command approval。客户端应完整枚举自己支持的反向方法；未知反向请求需要明确返回协议错误或触发受控失败，不能默默忽略、无限等待或自动批准。

### 8.4 审批、沙箱和身份的分工

- **连接鉴权**决定哪个客户端能连到执行宿主。
- **账户认证**决定 Codex 用哪个身份访问模型与账户服务。
- **审批策略和 reviewer**决定某动作是否需要外部决策、由谁决策。
- **沙箱 / permission profile**决定实际执行能够访问哪些文件、网络与系统资源。

`approvalPolicy: never` 表示不向用户发起常规审批，不等于突破 OS 沙箱。配置 `auto_review` 是改变审批处理者，也不是取消权限边界。本仓库当前的审批实现使用宿主执行权限，不能因为协议上能表达 approval 就宣称已经具备 Codex 的 OS 隔离。[S13]

## 9. 客户端工具、MCP 和认证

### 9.1 Dynamic tools

实验接口允许在 `thread/start.dynamicTools` 注册宿主提供的工具。执行时，服务端先发 `dynamicToolCall` Item，再通过 `item/tool/call` 请求客户端执行，客户端返回结果，最后服务端完成对应 Item。[S1][S6]

请求包含 thread / turn / call 身份、工具名、namespace 和 arguments；基本结果格式为：

```json
{"id":"server-tool-request","result":{"contentItems":[{"type":"inputText","text":"查询结果"}],"success":true}}
```

快照还支持特定条件下的结构化结果和错误结果；是否可用应检查请求中的能力提示和目标版本类型。客户端工具是在宿主自身环境执行的，其鉴权、参数校验、取消和副作用去重必须由宿主负责。Codex 服务端的文件沙箱不能自动约束另一个进程或远端客户端所执行的工具。

MCP 是另一条接入路径：Codex 配置并连接 MCP server，再把其执行投影为 `mcpToolCall` Item。Dynamic tool 的客户端回调与 MCP 的 server 工具调用不应混为同一个执行位置。

### 9.2 模型账户认证

常规集成从 `account/read` 查询状态，按需要调用 `account/login/start`，再等待登录完成通知；登录请求被受理不等于登录已完成。[S1]

官方文档覆盖 API key、Codex 托管的 ChatGPT OAuth / device code，以及实验的宿主托管 ChatGPT token 等模式。外部 token 模式需要宿主处理 `account/chatgptAuthTokens/refresh` 反向请求，不是提交一次 token 后就无需维护。当前产品还包含其他 provider 路径，本文不将其展开为统一凭据格式。

这些认证方式负责上游访问。WebSocket 的 `Authorization: Bearer ...` 在连接握手时鉴权，可采用 capability token 或 signed bearer token，并发生在 JSON-RPC 初始化之前。[S1][S10] 它与模型账户 token 的接收位置和用途不同。

远程部署还需要 TLS 或可信隧道，以及明确的执行用户和工作区边界。单个有鉴权 App Server 不自动构成多租户隔离平台；客户端可以获得的账户、配置、文件和进程能力，仍取决于服务实例的宿主范围。

## 10. 错误、背压和可靠性

| 情况 | 已核对的表现 | 客户端建议 |
| --- | --- | --- |
| 初始化前请求 | `-32600` / `Not initialized` | 修复连接状态机 |
| 同连接重复初始化 | `-32600` / `Already initialized` | 每次连接只握手一次 |
| 参数或方法不受支持 | JSON-RPC error；具体 code / data 依方法和版本 | 根据生成物和结构化 data 判断，避免仅匹配错误文本 |
| WebSocket 请求入口满 | 官方文档为 `-32001` / `Server overloaded; retry later.` | 仅对确认未受理的请求退避重试，并加入 jitter |
| graceful shutdown 拒绝新任务 | `-32600`，`data.reason = serverShuttingDown` | 等待宿主恢复或切换实例 |
| 模型临时失败 | `error` notification，可能有 `willRetry: true` | 保留运行态，等待服务端重试或最终完成 |
| 任务失败 | `turn/completed` 的 `status = failed` 及 `turn.error` | 展示业务失败，与连接失败区分 |
| 输出连接过慢 | 源码使用有界队列，某些路径可能断开慢连接；部分可选进度允许丢弃 | 持续读消息，展示异步处理，断线后重同步 |

错误至少分三层：单次 RPC 被拒绝、运行中可重试的执行错误、Turn 的最终失败。一次 `error` notification 不能直接结算全部任务，`turn/completed` 也必须检查具体 status。[S1][S9][S10]

客户端读取循环不能等待某个审批弹窗或慢工具完成后才继续读 stdout，否则会阻塞其他任务、取消和 resolved 通知。写入端应序列化完整 JSON 行 / frame；连接退出时应唤醒所有 pending RPC。不要对超时的副作用操作实施统一无条件重试。

## 11. 对 rpi 的映射与建议

### 11.1 现有结构如何对应

以下基于当前工作区（含未提交的审批相关改动），不表示这些能力已经进入某个 rpi 发布版本。[S13]

| Codex 概念 | rpi 当前对应点 | 需要注意的差异 |
| --- | --- | --- |
| Thread | `SessionId`、Runtime 管理的 Session | 存储存在、运行时加载和连接订阅需要分别表达 |
| Turn | `RunId`、`submit` / `wait` | 不对应 Agent Core 内部 Turn；对外身份要包含 Session 范围 |
| Item | 消息 Entry、工具调用及 `ToolExecutionView` | `EntryId` 不能直接覆盖全部工具 Item；需独立展示身份 |
| steer | `SessionHandle::steer(run_id, input)` | 已有过期 run 校验，适合暴露带前置条件的控制请求 |
| interrupt | `cancel(run_id)` + `wait(run_id)` | 取消请求与最终收尾仍要分开 |
| approval request / response | `ApprovalRequest` / `respond_approval` | rpi 已有独立 ApprovalId 及 pending 快照，可作为可靠入口 |
| 事件与重同步 | `RuntimeEvent`、`event_seq`、`record_seq`、`SessionView` | 展示广播可丢消息，存储提交与展示游标不能混用 |

rpi 已有的 `pending_approvals`、Run 最终结算和可靠 Session 快照适合直接作为 server 的权威状态；无需把 CLI 的终端输出再解析成协议。

### 11.2 推荐的服务边界

```mermaid
flowchart TD
    Client[rpi CLI / GUI / IDE] <-->|双向控制协议| Gateway[rpi server 连接与协议层]
    Gateway --> Registry[连接能力 / 订阅 / pending RPC]
    Gateway --> Runtime[rpi-harness Runtime]
    Runtime --> Session[Session owner]
    Session --> Agent[rpi-agent]
    Session --> Store[提交 / 历史 / 恢复]
```

建议增加独立 server 应用或 crate，负责消息编解码、连接认证、能力、请求路由和事件订阅；业务操作委托 `rpi-harness`，授权决策继续由 Session owner 维护。`rpi-agent` 保持通用执行循环；`rpi-protocol` 增加稳定的远程数据契约，避免直接暴露内部 Agent 状态、凭据或存储结构。

若采用 Codex 风格的反向审批 RPC，可让 wire request ID 与已存在的 ApprovalId 关联，但不能把连接断线直接解释为业务审批已经允许或永久失效。审批是否继续等待、转交其他客户端、超时拒绝或取消，应有明确的宿主策略。

rpi 的 RunId 是会话内序号，对外可用字符串或 `(sessionId, runId)` 组合；不要转成可能在 JavaScript 中损失精度的裸 `u64`。Entry、工具调用、审批请求和 wire request 应保留各自身份。

### 11.3 分阶段范围

**第一阶段：本地客户端协议。** 优先 stdio，具备初始化、会话创建/读取/恢复、任务提交/steer/cancel、完成状态、Item 展示和审批应答。历史返回显式区分未加载与空集合，先定义快照与事件的同步规则。

**第二阶段：长驻服务。** 增加 WebSocket 或 Unix socket、连接订阅、鉴权、多客户端审批竞争、慢消费者断开、历史分页及进程退出清理。保留 rpi 的 `event_seq` 与 `record_seq` 区别；若承诺游标补发，需另建有期限的 replay 存储，不能仅依赖 broadcast。

**第三阶段：外部兼容。** 有明确消费方后再建立 Codex adapter，注明支持的 Codex 版本及方法子集。特别验证 `turn/start` 忙时行为、权限枚举、Item 类型、历史读取和反向请求。仅复用方法名和 JSON-RPC 封装不足以声称完整兼容。

不建议第一阶段直接加入账户 OAuth、远程 control plane、全部 fs/process 方法或动态客户端工具。这些能力分别引入凭据归属、跨进程副作用和新的取消模型，应按真实需求扩展。

## 12. 本次验证与后续验收

### 12.1 已执行

本机在独立短生命周期 stdio 子进程中完成以下验证，没有发起模型任务或执行 Agent 工具：

| 检查 | 观测结果 |
| --- | --- |
| `codex --version` | `codex-cli 0.174.0` |
| 稳定与实验 JSON Schema 导出 | 均成功；默认导出不含 `dynamicTools` 字段，实验导出包含 |
| 初始化前 `thread/loaded/list` | `-32600`，`Not initialized` |
| `initialize` | 成功，响应具有 `codexHome` / `platformFamily` / `platformOs` / `userAgent` |
| 发出 `initialized` 后重复 initialize | `-32600`，`Already initialized` |
| 初始化后 `thread/loaded/list` | 成功，独立新进程返回空列表 |

传输冒烟验证只证明本机版本这些基础行为；本文中的真实模型流式输出、审批、断线 replay、WebSocket 鉴权和多客户端竞态均依据文档与固定源码核对，未逐项进行端到端实测。没有把“Schema 可生成”当作全部功能可运行的证据。

### 12.2 可复现的最小握手

下面的 Python 3 示例只初始化并查询已加载会话，不发起模型调用。它适合手工 smoke check；生产客户端还需要 RPC 超时、未知反向请求处理、重连和更完整的进程生命周期管理。

```python
import json
import subprocess

process = subprocess.Popen(
    ["codex", "app-server", "--listen", "stdio://"],
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=None,
    text=True,
    bufsize=1,
)


def send(message):
    process.stdin.write(json.dumps(message) + "\n")
    process.stdin.flush()


try:
    send({
        "id": "init",
        "method": "initialize",
        "params": {
            "clientInfo": {"name": "rpi_protocol_probe", "version": "0.1.0"},
        },
    })
    for line in process.stdout:
        message = json.loads(line)
        if "method" in message and "id" in message:
            send({
                "id": message["id"],
                "error": {"code": -32601, "message": "Unsupported in probe"},
            })
            continue
        if "method" not in message and "error" in message:
            raise RuntimeError(message["error"])
        if message.get("id") == "init":
            send({"method": "initialized", "params": {}})
            send({"id": "loaded", "method": "thread/loaded/list", "params": {}})
        elif message.get("id") == "loaded":
            print(json.dumps(message["result"], ensure_ascii=False))
            break
    else:
        raise RuntimeError("Server closed before replying")
finally:
    process.stdin.close()
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait()
```

### 12.3 实际集成的验收重点

后续实施时应补充有行为价值的协议契约验证：

- start 响应与通知交错；不同 Thread 并行；完成 Item 覆盖增量；失败和取消正确结算。
- 运行中 `turn/start` 与显式 steer 的实际差异，过期 expected ID 被拒绝。
- 审批拒绝后继续与取消整个任务的区别；同 Item 多审批；多客户端回答竞争；断线后旧提示失效。
- 响应丢失后的重复提交、慢消费者、背压、退出和服务端重启；不依赖假设的 exactly-once。
- 分页历史的摘要 / 完整 / 未加载区别，恢复订阅时事件与快照的衔接。
- 远程连接鉴权，以及客户端工具是否具有独立的权限和取消边界。

## 13. 来源与源码索引

以下 GitHub 链接固定到本次核对提交；在线文档是动态页面。文档中 `[Sx]` 对应这里的证据入口。

| 编号 | 来源 | 主要核对内容 |
| --- | --- | --- |
| S1 | [官方 Codex App Server 文档](https://learn.chatgpt.com/docs/app-server)，[开发者入口](https://developers.openai.com/codex/app-server) 当前重定向至前者 | 定位、传输、生命周期、历史、事件、审批和认证 |
| S2 | [protocol/common.rs](https://github.com/openai/codex/blob/6925d03c7eeb18d9fbaa6f0821f101043c23f3a1/codex-rs/app-server-protocol/src/protocol/common.rs) | 客户端方法、服务端请求及 Notification 的枚举与方法名 |
| S3 | [protocol/v1.rs](https://github.com/openai/codex/blob/6925d03c7eeb18d9fbaa6f0821f101043c23f3a1/codex-rs/app-server-protocol/src/protocol/v1.rs)、[initialize_processor.rs](https://github.com/openai/codex/blob/6925d03c7eeb18d9fbaa6f0821f101043c23f3a1/codex-rs/app-server/src/request_processors/initialize_processor.rs) | 初始化字段、能力及连接状态 |
| S4 | [protocol/v2/thread.rs](https://github.com/openai/codex/blob/6925d03c7eeb18d9fbaa6f0821f101043c23f3a1/codex-rs/app-server-protocol/src/protocol/v2/thread.rs) | Thread、读取/恢复、分页、状态及实验字段 |
| S5 | [protocol/v2/turn.rs](https://github.com/openai/codex/blob/6925d03c7eeb18d9fbaa6f0821f101043c23f3a1/codex-rs/app-server-protocol/src/protocol/v2/turn.rs) | Turn 状态、start / steer / interrupt 及 sticky override |
| S6 | [protocol/v2/item.rs](https://github.com/openai/codex/blob/6925d03c7eeb18d9fbaa6f0821f101043c23f3a1/codex-rs/app-server-protocol/src/protocol/v2/item.rs)、[permissions.rs](https://github.com/openai/codex/blob/6925d03c7eeb18d9fbaa6f0821f101043c23f3a1/codex-rs/app-server-protocol/src/protocol/v2/permissions.rs) | Item、审批决策、权限及动态工具格式 |
| S7 | [outgoing_message.rs](https://github.com/openai/codex/blob/6925d03c7eeb18d9fbaa6f0821f101043c23f3a1/codex-rs/app-server/src/outgoing_message.rs) | 服务端 callback、请求路由、回答及 replay |
| S8 | [turn_processor.rs](https://github.com/openai/codex/blob/6925d03c7eeb18d9fbaa6f0821f101043c23f3a1/codex-rs/app-server/src/request_processors/turn_processor.rs) | start-or-steer、expected turn 校验及 interrupt 处理 |
| S9 | [thread_state.rs](https://github.com/openai/codex/blob/6925d03c7eeb18d9fbaa6f0821f101043c23f3a1/codex-rs/app-server/src/thread_state.rs)、[transport.rs](https://github.com/openai/codex/blob/6925d03c7eeb18d9fbaa6f0821f101043c23f3a1/codex-rs/app-server/src/transport.rs) | 订阅状态、请求撤回、连接能力及输出队列 |
| S10 | [WebSocket transport](https://github.com/openai/codex/blob/6925d03c7eeb18d9fbaa6f0821f101043c23f3a1/codex-rs/app-server-transport/src/transport/websocket.rs)、[Unix socket transport](https://github.com/openai/codex/blob/6925d03c7eeb18d9fbaa6f0821f101043c23f3a1/codex-rs/app-server-transport/src/transport/unix_socket.rs) | 鉴权检查、Origin、健康探针与传输 |
| S11 | [app-server/README.md](https://github.com/openai/codex/blob/6925d03c7eeb18d9fbaa6f0821f101043c23f3a1/codex-rs/app-server/README.md) | humanCommand、实验能力与补充协议说明；本快照 README 主要是专题增补 |
| S12 | [SDK codex.ts](https://github.com/openai/codex/blob/6925d03c7eeb18d9fbaa6f0821f101043c23f3a1/sdk/typescript/src/codex.ts)、[SDK thread.ts](https://github.com/openai/codex/blob/6925d03c7eeb18d9fbaa6f0821f101043c23f3a1/sdk/typescript/src/thread.ts) | SDK 使用 CodexExec 的执行路径 |
| S13 | 本仓库[整体架构](architecture.md)、[Session handle](../crates/rpi-harness/src/session/handle.rs)、[Session view](../crates/rpi-harness/src/session/view.rs)、[公共协议](../crates/rpi-protocol/src/lib.rs)、[审批类型](../crates/rpi-protocol/src/approval.rs) | 当前 rpi 的 Session / Run、提交与事件、审批及快照 |

进一步了解工具权限的横向比较，见[工具调用权限审批调研](tool-approval-research.md)；rpi 当前审批方案见[权限审批设计](tool-approval-design.md)。
