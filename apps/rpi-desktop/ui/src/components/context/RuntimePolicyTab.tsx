import {
  Activity,
  AlertTriangle,
  BookOpen,
  FileText,
  Shield,
  Sparkles,
  Trash2,
  Wrench,
} from "lucide-react";
import { useState } from "react";
import { formatCompactTokens, type InspectorAnalytics } from "../../analytics/contextMetrics";
import type { Session } from "../../protocol/types";
import { useDesktopStore, type SessionViewState } from "../../store";

interface RuntimePolicyTabProps {
  session: Session;
  view: SessionViewState;
  analytics: InspectorAnalytics;
}

type RuleFilter = "all" | "deny" | "ask" | "allow";

export function RuntimePolicyTab({ session, view, analytics }: RuntimePolicyTabProps) {
  const ensureSessionOpen = useDesktopStore((s) => s.ensureSessionOpen);
  const revokeSessionGrant = useDesktopStore((s) => s.revokeSessionGrant);
  const clearSessionGrants = useDesktopStore((s) => s.clearSessionGrants);

  const [ruleFilter, setRuleFilter] = useState<RuleFilter>("all");

  const permissions = view.permissions;
  const resources = view.resources;
  const shadowedWarnings = permissions?.shadowedWarnings ?? [];
  const sessionGrants = permissions?.sessionGrants ?? [];
  const effectiveRules = permissions?.effectiveRules ?? [];

  const filteredRules =
    ruleFilter === "all"
      ? effectiveRules
      : effectiveRules.filter((r) => r.effect === ruleFilter);

  const agentsFiles = analytics.systemBlocks.filter((b) => b.kind === "agents_md");
  const skills = resources?.skills ?? [];

  return (
    <div className="grid grid-cols-1 gap-4 xl:grid-cols-12">
      {/* Left 6 cols: Permissions, OS Sandbox & Grants */}
      <section
        className="flex flex-col gap-3.5 rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4 xl:col-span-6"
        style={{ boxShadow: "var(--shadow-xs)" }}
      >
        <div className="flex items-center justify-between">
          <div className="flex items-center gap-2">
            <Shield className="h-4 w-4 text-[var(--text-secondary)]" />
            <h3 className="text-[13px] font-semibold text-[var(--text-primary)]">
              权限、OS 沙箱与策略规则
            </h3>
          </div>
          <span
            className="rounded-full px-2 py-0.5 font-mono text-[10px] font-medium"
            style={{
              backgroundColor: permissions?.live ? "var(--success-bg)" : "var(--bg-surface-subtle)",
              color: permissions?.live ? "var(--success-text)" : "var(--text-muted)",
            }}
          >
            {permissions?.live ? "live · loaded" : "offline · lock-free"}
          </span>
        </div>

        {permissions ? (
          <>
            {!permissions.live ? (
              <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-dashed border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)]/60 px-3 py-2 text-[11px] text-[var(--text-secondary)]">
                <span>
                  离线无锁静态推导结果（不占用写锁）；如需管理会话临时授权或修改权限模式，请加载会话。
                </span>
                <button
                  type="button"
                  onClick={() => void ensureSessionOpen(session.id)}
                  className="inline-flex shrink-0 items-center gap-1 rounded-lg bg-[var(--btn-primary-bg)] px-2.5 py-1 text-[11px] font-semibold text-[var(--btn-primary-text)] transition hover:bg-[var(--btn-primary-hover)]"
                >
                  <Activity className="h-3 w-3" />
                  加载会话
                </button>
              </div>
            ) : null}
            <div className="grid grid-cols-3 gap-2.5 text-xs">
              <div className="rounded-xl bg-[var(--bg-surface-subtle)] px-3 py-2">
                <div className="text-[10px] text-[var(--text-muted)]">3 档权限模式</div>
                <div
                  className="mt-0.5 font-mono font-semibold"
                  style={{
                    color:
                      permissions.mode === "full_access"
                        ? "var(--danger-text)"
                        : permissions.mode === "read_only"
                        ? "var(--accent-text)"
                        : "var(--text-primary)",
                  }}
                >
                  {permissions.mode}
                </div>
              </div>
              <div className="rounded-xl bg-[var(--bg-surface-subtle)] px-3 py-2">
                <div className="text-[10px] text-[var(--text-muted)]">OS 沙箱</div>
                <div
                  className="mt-0.5 truncate font-mono font-semibold"
                  style={{
                    color: permissions.sandboxActive
                      ? "var(--success-text)"
                      : "var(--warning-text)",
                  }}
                >
                  {permissions.sandboxMode} ({permissions.sandboxActive ? "on" : "off"})
                </div>
              </div>
              <div className="rounded-xl bg-[var(--bg-surface-subtle)] px-3 py-2">
                <div className="text-[10px] text-[var(--text-muted)]">工作区信任</div>
                <div className="mt-0.5 font-mono font-semibold text-[var(--text-primary)]">
                  {permissions.workspaceTrust}
                </div>
              </div>
            </div>

            {permissions.sandboxUnavailableReason ? (
              <div
                className="flex items-start gap-2 rounded-xl border p-2.5 text-xs"
                style={{
                  borderColor: "var(--warning-border)",
                  backgroundColor: "var(--warning-bg)",
                  color: "var(--warning-text)",
                }}
              >
                <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0" />
                <span>{permissions.sandboxUnavailableReason}</span>
              </div>
            ) : null}

            {shadowedWarnings.length > 0 ? (
              <div
                className="rounded-xl border p-2.5 text-xs"
                style={{
                  borderColor: "var(--warning-border)",
                  backgroundColor: "var(--warning-bg)",
                  color: "var(--warning-text)",
                }}
              >
                <div className="font-medium">
                  {shadowedWarnings.length} 条策略规则被更高优先级规则遮蔽（Deny &gt; Ask &gt; Allow）
                </div>
                <ul className="mt-1 list-disc space-y-0.5 pl-4 font-mono text-[11px]">
                  {shadowedWarnings.slice(0, 5).map((w, i) => (
                    <li key={i}>{w}</li>
                  ))}
                </ul>
              </div>
            ) : null}

            {/* Session Grants */}
            <div className="border-t border-[var(--border-subtle)] pt-3">
              <div className="flex items-center justify-between text-xs">
                <span className="font-medium text-[var(--text-primary)]">
                  会话临时授权 ({sessionGrants.length})
                </span>
                {sessionGrants.length > 0 ? (
                  <button
                    type="button"
                    onClick={() => void clearSessionGrants(session.id)}
                    className="text-[11px] hover:underline"
                    style={{ color: "var(--danger-text)" }}
                  >
                    全部撤销
                  </button>
                ) : null}
              </div>
              {sessionGrants.length === 0 ? (
                <div className="mt-1.5 text-xs text-[var(--text-muted)]">当前无临时会话授权</div>
              ) : (
                <div className="mt-2 max-h-36 space-y-1.5 overflow-y-auto">
                  {sessionGrants.map((grant) => (
                    <div
                      key={grant.id}
                      className="flex items-center justify-between gap-2 rounded-lg bg-[var(--bg-surface-subtle)] px-2.5 py-1.5"
                    >
                      <span className="truncate font-mono text-[11px] text-[var(--text-primary)]">
                        {grant.summary}
                      </span>
                      <button
                        type="button"
                        onClick={() => void revokeSessionGrant(session.id, grant.id)}
                        title="撤销此授权"
                        className="rounded p-1 text-[var(--text-muted)] hover:bg-[var(--bg-surface-hover)] hover:text-[var(--danger-text)]"
                      >
                        <Trash2 className="h-3.5 w-3.5" />
                      </button>
                    </div>
                  ))}
                </div>
              )}
            </div>

            {/* Effective Rules */}
            <div className="border-t border-[var(--border-subtle)] pt-3">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="text-xs font-medium text-[var(--text-primary)]">
                  生效策略规则 ({effectiveRules.length})
                </span>
                <div className="flex items-center gap-1 text-[10.5px]">
                  {(["all", "deny", "ask", "allow"] as RuleFilter[]).map((k) => (
                    <button
                      key={k}
                      type="button"
                      onClick={() => setRuleFilter(k)}
                      className={`rounded px-2 py-0.5 font-mono uppercase transition ${
                        ruleFilter === k
                          ? "bg-[var(--accent)] text-[var(--accent-fg)]"
                          : "bg-[var(--bg-surface-subtle)] text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
                      }`}
                    >
                      {k}
                    </button>
                  ))}
                </div>
              </div>
              {filteredRules.length === 0 ? (
                <div className="mt-2 text-xs text-[var(--text-muted)]">无匹配规则</div>
              ) : (
                <div className="mt-2 max-h-56 space-y-1 overflow-y-auto">
                  {filteredRules.map((rule) => (
                    <div
                      key={`${rule.tier}-${rule.id}`}
                      className="flex items-center justify-between gap-2 rounded-lg bg-[var(--bg-surface-subtle)] px-2.5 py-1.5 text-[11px]"
                    >
                      <div className="min-w-0">
                        <span className="font-mono text-[var(--text-primary)]">{rule.id}</span>
                        <span className="ml-2 font-mono text-[10px] text-[var(--text-muted)]">
                          [{rule.tier}]
                        </span>
                      </div>
                      <span
                        className="shrink-0 font-mono font-semibold uppercase"
                        style={{
                          color:
                            rule.effect === "deny"
                              ? "var(--danger-text)"
                              : rule.effect === "allow"
                              ? "var(--success-text)"
                              : "var(--warning-text)",
                        }}
                      >
                        {rule.effect}
                      </span>
                    </div>
                  ))}
                </div>
              )}
            </div>
          </>
        ) : (
          <div className="text-xs text-[var(--text-muted)]">正在加载权限诊断...</div>
        )}
      </section>

      {/* Right 6 cols: Mounted Resources (AGENTS.md, Skills, Tools) */}
      <section
        className="flex flex-col gap-4 rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4 xl:col-span-6"
        style={{ boxShadow: "var(--shadow-xs)" }}
      >
        <div className="flex items-center gap-2">
          <BookOpen className="h-4 w-4 text-[var(--text-secondary)]" />
          <h3 className="text-[13px] font-semibold text-[var(--text-primary)]">
            生效会话资源
          </h3>
        </div>

        {/* AGENTS.md Instructions */}
        <div>
          <div className="flex items-center justify-between text-xs">
            <span className="inline-flex items-center gap-1.5 font-medium text-[var(--text-primary)]">
              <FileText className="h-3.5 w-3.5 text-[var(--text-secondary)]" />
              AGENTS.md 规范链 ({agentsFiles.length})
            </span>
          </div>
          {agentsFiles.length === 0 ? (
            <div className="mt-1.5 text-xs text-[var(--text-muted)]">未挂载项目指令文件</div>
          ) : (
            <div className="mt-2 space-y-1.5">
              {agentsFiles.map((f, idx) => (
                <div
                  key={idx}
                  className="flex items-center justify-between gap-2 rounded-lg bg-[var(--bg-surface-subtle)] px-2.5 py-1.5 font-mono text-[11px]"
                >
                  <span className="truncate text-[var(--text-primary)]">{f.path ?? "AGENTS.md"}</span>
                  <span className="shrink-0 text-[var(--text-muted)] tabular-nums">
                    {formatCompactTokens(f.tokens)} tok
                  </span>
                </div>
              ))}
            </div>
          )}
        </div>

        {/* Skills */}
        <div className="border-t border-[var(--border-subtle)] pt-3">
          <div className="flex items-center justify-between text-xs">
            <span className="inline-flex items-center gap-1.5 font-medium text-[var(--text-primary)]">
              <Sparkles className="h-3.5 w-3.5 text-[var(--text-secondary)]" />
              可用 Skills ({skills.length})
            </span>
          </div>
          {skills.length === 0 ? (
            <div className="mt-1.5 text-xs text-[var(--text-muted)]">
              {session.loaded ? "当前工作区无已发现 Skill" : "加载会话后可列出完整 Skill 元数据"}
            </div>
          ) : (
            <div className="mt-2 max-h-48 space-y-1.5 overflow-y-auto">
              {skills.map((sk) => (
                <div
                  key={sk.name}
                  className="rounded-lg bg-[var(--bg-surface-subtle)] px-2.5 py-1.5 text-xs"
                >
                  <div className="flex items-center justify-between gap-2">
                    <span className="font-mono font-semibold text-[var(--text-primary)]">
                      /{sk.name}
                    </span>
                    {sk.path ? (
                      <span className="max-w-[60%] truncate rounded bg-[var(--bg-surface)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--text-muted)]">
                        {sk.path}
                      </span>
                    ) : null}
                  </div>
                  {sk.description ? (
                    <p className="mt-0.5 line-clamp-2 text-[11px] text-[var(--text-secondary)]">
                      {sk.description}
                    </p>
                  ) : null}
                </div>
              ))}
            </div>
          )}
        </div>

        {/* Tools */}
        <div className="border-t border-[var(--border-subtle)] pt-3">
          <div className="flex items-center justify-between text-xs">
            <span className="inline-flex items-center gap-1.5 font-medium text-[var(--text-primary)]">
              <Wrench className="h-3.5 w-3.5 text-[var(--text-secondary)]" />
              工具声明 ({analytics.toolsTotalCount})
            </span>
          </div>
          <div className="mt-2 space-y-1.5">
            {analytics.toolGroups.map((grp, idx) => {
              const label =
                grp.origin === "mcp"
                  ? `mcp:${grp.server}`
                  : grp.origin === "extension"
                  ? `ext:${grp.extension}`
                  : grp.origin;
              return (
                <div
                  key={`${label}-${idx}`}
                  className="flex items-center justify-between gap-2 rounded-lg bg-[var(--bg-surface-subtle)] px-2.5 py-1.5 text-xs"
                >
                  <span className="font-mono text-[var(--text-primary)]">
                    {label}{" "}
                    <span className="text-[var(--text-muted)]">({grp.count})</span>
                  </span>
                  <span className="font-mono text-[11px] text-[var(--text-secondary)] tabular-nums">
                    {formatCompactTokens(grp.tokens)} tok
                  </span>
                </div>
              );
            })}
          </div>
        </div>
      </section>
    </div>
  );
}
