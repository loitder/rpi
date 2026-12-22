# `rpi-desktop`

轻量、多工作区并发的 `rpi` 桌面控制面控制台（Tauri v2 + React 19 + TypeScript + Tailwind CSS v4 + Zustand）。

## 架构要点

- **全端唯一控制面（Daemon-First）**：启动时复用 `rpi_client::daemon::connect_or_spawn` 自动接入或原子拉起本机 `unix://$RPI_HOME/run/rpi.sock`，与 `rpi` CLI 共享同一 `rpi-server`，跨端实时同步、零写锁冲突。
- **极致瘦客户端红线**：`src-tauri/Cargo.toml` 独立于根 Cargo Workspace，仅依赖 `rpi-client`（无 `embedded` feature）、`rpi-protocol`、`rpi-config` 与 `rpi-policy`，**严禁链接** `rpi-server`、`rpi-harness`、`rpi-agent`、`rpi-ai`。
- **协议单一真相源**：前端 `ui/src/protocol/schema.d.ts` 由 `rpi serve openapi` → `openapi-typescript` 自动生成；业务层通过极薄的 `RpiTransport` 接口隔离 Tauri IPC。
- **浏览无锁、上下文同源**：点击未加载历史会话仅调用只读查询（`GET session/items/tree/context`），上下文看板与对话树直接消费后端权威 `SessionContextView`（零前端正则估算 Token），发起写操作或发送消息时再延迟 `open`；遇 `423 session_locked` 自动降级只读横幅。
- **Exception-First 静音安全**：正常沙箱态（`auto`）安静克制；`Shift+Tab` 仅在 `auto ↔ read_only` 间切换；远程 Bearer Token 存入 OS Keychain，纯 UI 偏好存于 `$RPI_HOME/desktop.json`。

## 本地开发

```sh
# 1. 构建本地 rpi CLI（开发期桌面端自动探测 target/debug/rpi）
cargo build -p rpi-cli --locked

# 2. 安装前端依赖并（可选）重新生成 OpenAPI TypeScript 契约
cd apps/rpi-desktop/ui
npm install
npm run gen:protocol

# 3. 启动 Tauri 桌面端开发窗口
npm run tauri:dev
```

## 校验与构建分发

```sh
# 前端类型检查与生产构建
cd apps/rpi-desktop/ui && npm run build

# Tauri Rust 宿主 Lint 与单元测试
cargo clippy --manifest-path apps/rpi-desktop/src-tauri/Cargo.toml --all-targets -- -D warnings
cargo test --manifest-path apps/rpi-desktop/src-tauri/Cargo.toml

# 打包带内置 rpi Sidecar 的 macOS .app / .dmg
apps/rpi-desktop/scripts/bundle-macos.sh
```
