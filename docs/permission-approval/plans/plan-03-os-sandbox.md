# Plan 03：Phase 3 — OS 级硬沙箱与动态扩权（Sandbox & Escalation）

- **所属阶段**：Phase 3 / 5
- **前置依赖**：[Phase 2：审批状态机、协作模式与多代理集成](./plan-02-approval-broker.md)
- **并行关系**：可与 [Phase 4](./plan-04-hooks-mcp-sdk.md) 并行推进
- **预估周期**：2 周
- **目标状态**：落地 macOS / Linux OS 级物理隔离，支持沙箱内低打扰自动放行 + 沙箱拦截后动态提权（Sandbox Expansion）重跑
- **关联总设计**：[01-technical-design.md](../01-technical-design.md)

---

## 1. 阶段目标与范围边界

### In-Scope（本期交付）
1. `sandbox-runtime` 统一抽象与平台无关 `SandboxProfile` 中间表示（读写路径白名单、强制只读保护目录、敏感目录不可读遮蔽、网络访问开关）。
2. **macOS 后端**：动态生成 Seatbelt (`.sb`) Profile 并通过 `sandbox-exec` 隔离执行 Shell 子进程。
3. **Linux 后端**：优先基于 `bwrap`（Bubblewrap 挂载/网络命名空间）+ Landlock/seccomp 实现无特权隔离，提供运行时环境探测与清晰降级提示。
4. 沙箱与策略引擎联动：支持 `sandbox.auto_allow_bash_if_sandboxed`（在 `WorkspaceWrite` + 禁网沙箱内自动放行常规命令，消除审批疲劳）。
5. **Sandbox Expansion（动态扩权）**：捕获沙箱拦截错误 → 提交 `ApprovalKind::SandboxEscalation` 审批 → 用户批准后仅针对当次调用放宽网络或指定目录权限重跑。

### Out-of-Scope（留待后续或独立演进）
- Windows 原生 AppContainer / Restricted Token 沙箱（可按同一 `SandboxRuntime` Trait 后续扩展）
- 远程云端 Firecracker / Kubernetes 微虚机沙箱（作为远端执行器独立接入）

---

## 2. 核心接口契约

```text
struct SandboxProfile {
    mode: SandboxMode,
    workspace_root: PathBuf,
    readable_paths: Vec<PathBuf>,
    writable_paths: Vec<PathBuf>,
    denied_read_paths: Vec<PathBuf>,   // 如 ~/.ssh, ~/.aws, ~/.gnupg
    protected_ro_paths: Vec<PathBuf>,  // 如 .git/hooks, .git/config, .<harness>
    allow_network: bool,
    env_scrub_keys: Vec<String>,       // 可选：剥离宿主机高危凭据环境变量
}

enum SandboxCapability {
    NetworkAccess,
    ExtraWritablePath(PathBuf),
    ExtraReadablePath(PathBuf),
    UnrestrictedExecution,
}

struct SandboxExecOutput {
    exit_code: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    violation: Option<SandboxViolation>, // 检测到 OS 沙箱拦截时填充
}

#[async_trait]
trait SandboxRuntime: Send + Sync {
    fn probe_capabilities(&self) -> SandboxAvailability;
    async fn execute(&self, cmd: &ShellExecSpec, profile: &SandboxProfile) -> Result<SandboxExecOutput, SandboxError>;
}
```

---

## 3. 可执行任务拆解（Task Breakdown）

### T3.1 统一 `SandboxProfile` 编译器与环境变量脱敏
- [ ] 实现 `SandboxProfileBuilder`：根据 `SandboxMode`、工作区根目录、工具链常见缓存只读路径与用户配置生成规范化 `SandboxProfile`。
- [ ] 内置强制受保护路径：即使在 `WorkspaceWrite` 模式下，默认将 `.git/hooks`、`.git/config`、`.<harness>` 置为只读保护，将 `~/.ssh`、`~/.aws`、`~/.gnupg` 置为不可读不可写。
- [ ] 实现可选子进程环境变量过滤（防止在无网/沙箱内通过 `env` 打印泄露宿主机敏感 API Token）。

### T3.2 macOS Seatbelt 后端（`sandbox-runtime::macos`）
- [ ] 实现 `.sb` 规则模板渲染器：
  - 基于 `(version 1)` + `(deny default)` 最小权限基线。
  - 精确放行系统基础库（`/usr/lib`, `/System/Library`, `/opt/homebrew` 等只读）、进程 fork/exec、PTY/TTY、工作区读写及临时目录。
  - 按 `allow_network` 开关控制 `(allow network*)` / `(deny network*)`。
  - 显式声明高优先级 `(deny file-read* file-write* (subpath ...))` 保护敏感凭据与 `.git/hooks`。
- [ ] 封装 `sandbox-exec -f <temp_profile>` 执行器，妥善清理临时 profile 文件并处理超时/信号传递。
- [ ] 实现 macOS Seatbelt 违例信号识别（结合退出码、`EPERM`/`Operation not permitted` 错误模式与网络不可达特征）。

### T3.3 Linux `bwrap` + Landlock 后端（`sandbox-runtime::linux`）
- [ ] 实现运行时环境探测 `probe_capabilities()`：检测 `bwrap` 可用性、unprivileged user namespace 支持度、内核 Landlock ABI 版本。
- [ ] 实现 `bwrap` 命令组装器：
  - 只读绑定根文件系统（`--ro-bind / /`），工作区与允许缓存目录 `--bind` 可写。
  - 保护路径使用 `--ro-bind` 覆写（如 `.git/hooks`, `.git/config`），敏感凭据目录使用 `--tmpfs` 遮蔽。
  - `allow_network == false` 时启用 `--unshare-net` 与 `--unshare-pid` + `--die-with-parent`。
- [ ] 在无法使用 `bwrap` 的受限 Linux 容器环境下，支持纯 Landlock LSM 文件系统隔离降级，并明确告知用户当前网络未做内核隔离（绝不静默假装已隔离）。

### T3.4 沙箱与策略引擎联动（低打扰自动放行）
- [ ] 在 `policy-config` 增加 `[sandbox] auto_allow_bash_if_sandboxed = true/false` 配置项。
- [ ] 当 `SandboxRuntime` 实际激活且处于 `WorkspaceWrite`（禁网）或 `ReadOnly` 时，对未命中显式 `Deny`/`Ask` 且非 `Ambiguous` 的常规 Shell 命令，允许按配置自动放行（同时依然受 OS 沙箱内核约束）。
- [ ] 若沙箱不可用或用户选择 `Unrestricted`，自动关闭 `auto_allow_bash_if_sandboxed` 回退到标准审批流程。

### T3.5 Sandbox Expansion（动态扩权与单次重跑）
- [ ] 实现 `SandboxViolationClassifier`：分析失败输出推断受阻原因（如网络不可达 → `NetworkAccess`；写入某目录 `EACCES`/`EROFS` → `ExtraWritablePath(path)`；无法归类 → `UnrestrictedExecution`）。
- [ ] 接入 `ApprovalBroker`：构造 `ApprovalKind::SandboxEscalation`，在弹窗清晰展示“原命令 + 沙箱拦截原因 + 申请临时放宽的具体能力”。
- [ ] 用户批准后，生成**仅本次有效**的临时扩权 `SandboxProfile` 重跑命令；重跑结束后立即销毁临时扩权，不污染后续命令的沙箱基线。
- [ ] 遵守 `DontAsk` / 后台模式原则：非交互环境下捕获沙箱拦截后**不触发扩权弹窗**，直接将沙箱拒绝信息作为工具输出返回模型。

---

## 4. 专项测试与红队验证清单

- [ ] **物理隔离红队测试（macOS & Linux CI）**：
  - 在 `BypassPermissions` + `WorkspaceWrite(network=false)` 下运行 `cat ~/.ssh/id_rsa` → 必须被内核拒绝。
  - 运行 `touch /tmp/outside_unlisted_dir/pwn` 或写宿主机 `$HOME/pwn` → 必须被内核拒绝。
  - 运行 `echo pwn >> .git/hooks/pre-commit` 或修改 `.git/config` → 必须被沙箱只读规则拒绝。
  - 运行 `curl https://example.com` 或发起 TCP 连接 → 必须被网络隔离阻断。
- [ ] **合法开发流兼容性测试**：
  - 在 `WorkspaceWrite` 沙箱内正常执行 `cargo check`、`cargo test`、`git status`、`git diff`、`git commit`（不修改 hooks/config）均能顺畅通过。
- [ ] **Sandbox Expansion 端到端测试**：
  - 模拟禁网沙箱下执行需联网命令失败 → 正确触发 `SandboxEscalation(NetworkAccess)` 弹窗 → 批准后重跑成功 → 下一条联网命令仍被默认沙箱阻断。
- [ ] **无头/降级安全测试**：
  - `DontAsk` 下触发沙箱拦截不会卡死等待审批；沙箱二进制缺失时不会静默启用 `auto_allow_bash_if_sandboxed`。

---

## 5. Exit Criteria（阶段验收标准）

1. macOS（Seatbelt）与 Linux（bwrap/Landlock）双平台通过完整物理隔离红队测试。
2. 常规工作区构建/测试在沙箱内低打扰运行无异常，不破坏开发者日常工作流。
3. Sandbox Expansion 动态扩权与单次恢复基线闭环稳定可用。
