import type { components } from "./schema";

type Schemas = components["schemas"];

// =============================================================================
// Authoritative Wire Types (Derived Directly from `rpi serve openapi`)
// =============================================================================

export type ApiErrorBody = Schemas["ApiErrorBody"];
export type ApprovalDecision = Schemas["ApprovalDecision"];
export type ApprovalId = Schemas["ApprovalId"];
export type ApprovalKind = Schemas["ApprovalKind"];
export type ApprovalOutcome = Schemas["ApprovalOutcome"];
export type ApprovalReply = Schemas["ApprovalReply"];
export type ApprovalRequest = Schemas["ApprovalRequest"];
export type ApprovalScope = Schemas["ApprovalScope"];
export type ApprovalStatus = Schemas["ApprovalStatus"];
export type ApprovalStatusFilter = Schemas["ApprovalStatusFilter"];
export type ArchivedFilter = Schemas["ArchivedFilter"];
export type ArtifactId = Schemas["ArtifactId"];
export type ArtifactLinesPage = Schemas["ArtifactLinesPage"];
export type AssistantBlock = Schemas["AssistantBlock"];
export type AssistantNode = Schemas["AssistantNode"];
export type BudgetSource = Schemas["BudgetSource"];
export type CheckoutRequest = Schemas["CheckoutRequest"];
export type CheckoutResponse = Schemas["CheckoutResponse"];
export type ClearInputsResponse = Schemas["ClearInputsResponse"];
export type CloseSessionResponse = Schemas["CloseSessionResponse"];
export type CompactSessionRequest = Schemas["CompactSessionRequest"];
export type CompactSessionResponse = Schemas["CompactSessionResponse"];
export type CompactionNode = Schemas["CompactionNode"];
export type ContentPart = Schemas["ContentPart"];
export type ContextBreakdownView = Schemas["ContextBreakdownView"];
export type ContextBudgetView = Schemas["ContextBudgetView"];
export type ContextNodeStatus = Schemas["ContextNodeStatus"];
export type ContextNodeView = Schemas["ContextNodeView"];
export type ContextTokenBreakdown = Schemas["ContextTokenBreakdown"];
export type ContextToolGroupView = Schemas["ContextToolGroupView"];
export type ContextToolsView = Schemas["ContextToolsView"];
export type ContextTrigger = Schemas["ContextTrigger"];
export type CreateSessionRequest = Schemas["CreateSessionRequest"];
export type DeleteSessionResponse = Schemas["DeleteSessionResponse"];
export type DiscoveredInstruction = Schemas["DiscoveredInstruction"];
export type EffectiveRuleDto = Schemas["EffectiveRuleDto"];
export type EnqueueInputRequest = Schemas["EnqueueInputRequest"];
export type EnqueueInputResponse = Schemas["EnqueueInputResponse"];
export type EnvDelta = Schemas["EnvDelta"];
export type EnvironmentSource = Schemas["EnvironmentSource"];
export type ErrorCode = Schemas["ErrorCode"];
export type ExpandSkillRequest = Schemas["ExpandSkillRequest"];
export type ExpandSkillResponse = Schemas["ExpandSkillResponse"];
export type ForkSessionRequest = Schemas["ForkSessionRequest"];
export type HistoryNode = Schemas["HistoryNode"];
export type Input = Schemas["Input"];
export type InputDelivery = Schemas["InputDelivery"];
export type Item = Schemas["Item"];
export type ItemDelta = Schemas["ItemDelta"];
export type ItemId = Schemas["ItemId"];
export type ItemStatus = Schemas["ItemStatus"];
export type ListMeta = Schemas["ListMeta"];
export type MessagePhase = Schemas["MessagePhase"];
export type ModelCapabilitiesDto = Schemas["ModelCapabilitiesDto"];
export type ModelInfo = Schemas["ModelInfo"];
export type ModelOptionsPatch = Schemas["ModelOptionsPatch"];
export type ModelOrigin = Schemas["ModelOrigin"];
export type NodeKind = Schemas["NodeKind"];
export type OpenSessionRequest = Schemas["OpenSessionRequest"];
export type OpenSessionResponse = Schemas["OpenSessionResponse"];
export type PermissionEffectDto = Schemas["PermissionEffectDto"];
export type PermissionModeDto = Schemas["PermissionModeDto"];
export type PermissionsConfigDto = Schemas["PermissionsConfigDto"];
export type PruneReason = Schemas["PruneReason"];
export type PruneSessionRequest = Schemas["PruneSessionRequest"];
export type PruneSessionResponse = Schemas["PruneSessionResponse"];
export type PublicConfig = Schemas["PublicConfig"];
export type ReasoningEffort = Schemas["ReasoningEffort"];
export type RepoPolicySummaryDto = Schemas["RepoPolicySummaryDto"];
export type ResourceEntry = Schemas["ResourceEntry"];
export type ResyncReason = Schemas["ResyncReason"];
export type RevokeGrantResponse = Schemas["RevokeGrantResponse"];
export type RiskLevelDto = Schemas["RiskLevelDto"];
export type Run = Schemas["Run"];
export type RunId = Schemas["RunId"];
export type RunStatus = Schemas["RunStatus"];
export type RuntimeBlockKind = Schemas["RuntimeBlockKind"];
export type RuntimeBlockView = Schemas["RuntimeBlockView"];
export type Sequence = Schemas["Sequence"];
export type ServerEvent = Schemas["ServerEvent"];
export type ServerEventPayload = Schemas["ServerEventPayload"];
export type ServerInfo = Schemas["ServerInfo"];
export type Session = Schemas["Session"];
export type SessionCloseReason = Schemas["SessionCloseReason"];
export type SessionContextView = Schemas["SessionContextView"];
export type SessionGrantDto = Schemas["SessionGrantDto"];
export type SessionId = Schemas["SessionId"];
export type SessionModelRef = Schemas["SessionModelRef"];
export type SessionPermissionsView = Schemas["SessionPermissionsView"];
export type SessionResources = Schemas["SessionResources"];
export type SessionScopeFilter = Schemas["SessionScopeFilter"];
export type SessionStatus = Schemas["SessionStatus"];
export type SessionTreeNode = Schemas["SessionTreeNode"];
export type SessionTreeView = Schemas["SessionTreeView"];
export type SkillRef = Schemas["SkillRef"];
export type SortOrder = Schemas["SortOrder"];
export type StartRunRequest = Schemas["StartRunRequest"];
export type StepCacheStatsView = Schemas["StepCacheStatsView"];
export type StepContextSummary = Schemas["StepContextSummary"];
export type StepFinishReason = Schemas["StepFinishReason"];
export type StepStatus = Schemas["StepStatus"];
export type StepSummary = Schemas["StepSummary"];
export type StoredPart = Schemas["StoredPart"];
export type SystemBlockKind = Schemas["SystemBlockKind"];
export type SystemBlockView = Schemas["SystemBlockView"];
export type ThinkingStatus = Schemas["ThinkingStatus"];
export type ToolDeclaration = Schemas["ToolDeclaration"];
export type ToolOrigin = Schemas["ToolOrigin"];
export type ToolOriginKind = Schemas["ToolOriginKind"];
export type ToolResultNode = Schemas["ToolResultNode"];
export type TreeNodeKind = Schemas["TreeNodeKind"];
export type UpdateSessionPermissionsRequest = Schemas["UpdateSessionPermissionsRequest"];
export type UpdateSessionRequest = Schemas["UpdateSessionRequest"];
export type Usage = Schemas["Usage"];
export type UserNode = Schemas["UserNode"];
export type WorkingSet = Schemas["WorkingSet"];
export type WorkspaceTrustActionDto = Schemas["WorkspaceTrustActionDto"];

export interface ListPage<T> {
  data: T[];
  hasMore: boolean;
  nextCursor?: string | null;
  meta?: ListMeta | null;
}

// =============================================================================
// Desktop Host IPC Types (Tauri Host <-> UI Boundary)
// =============================================================================

export type ProfileKind = "local_daemon" | "unix" | "http";

export interface ConnectionProfileView {
  id: string;
  name: string;
  kind: ProfileKind;
  endpoint?: string | null;
  hasToken: boolean;
}

export interface UpsertProfileInput {
  id: string;
  name: string;
  kind: ProfileKind;
  endpoint?: string | null;
  token?: string | null;
}

export interface ConnectionSnapshot {
  connected: boolean;
  profileId: string;
  profileName: string;
  kind: ProfileKind;
  endpoint: string;
  serverVersion?: string | null;
  protocolVersion?: string | null;
  loadedSessions: number;
}

export interface DaemonStatus {
  running: boolean;
  socket: string;
  pid?: number | null;
  version?: string | null;
  protocolVersion?: string | null;
  loadedSessions: number;
  activeRuns: number;
  versionMismatch: boolean;
}

export type StopDaemonOutcome =
  | { outcome: "stopped"; pid: number }
  | { outcome: "not_running" }
  | { outcome: "busy"; activeRuns: number; sessionIds: string[] };

export type ThemeMode = "system" | "light" | "dark";
export type LightThemePreset = "paper" | "clean";
export type DarkThemePreset = "graphite" | "slate";
export type AccentPreset = "blue" | "indigo" | "emerald" | "amber" | "rose" | "neutral";
export type FontSizePreset = "compact" | "default" | "comfortable";
export type ContentWidthPreset = "standard" | "wide";
export type SendShortcut = "enter" | "mod_enter";
export type SettingsTab = "appearance" | "general" | "models" | "runtime" | "connections";
export type StageView = "chat" | "context" | "tree";

export interface DesktopPreferences {
  pinnedWorkspaces: string[];
  sidebarCollapsed: boolean;
  rightSurfaceOpen: boolean;
  rightSurfaceTab: string;
  rightSurfaceWidth: number;
  stopIdleDaemonOnExit: boolean;
  activeProfileId: string;
  profiles: Array<{
    id: string;
    name: string;
    kind: ProfileKind;
    endpoint?: string | null;
  }>;
  themeMode: ThemeMode;
  lightTheme: LightThemePreset;
  darkTheme: DarkThemePreset;
  accent: AccentPreset;
  fontSize: FontSizePreset;
  contentWidth: ContentWidthPreset;
  sendShortcut: SendShortcut;
  defaultExpandReasoning: boolean;
  defaultExpandTools: boolean;
  notifyOnApproval: boolean;
  notifyOnRunComplete: boolean;
}

export interface DesktopPreferencesPatch {
  pinnedWorkspaces?: string[];
  sidebarCollapsed?: boolean;
  rightSurfaceOpen?: boolean;
  rightSurfaceTab?: string;
  rightSurfaceWidth?: number;
  stopIdleDaemonOnExit?: boolean;
  themeMode?: ThemeMode;
  lightTheme?: LightThemePreset;
  darkTheme?: DarkThemePreset;
  accent?: AccentPreset;
  fontSize?: FontSizePreset;
  contentWidth?: ContentWidthPreset;
  sendShortcut?: SendShortcut;
  defaultExpandReasoning?: boolean;
  defaultExpandTools?: boolean;
  notifyOnApproval?: boolean;
  notifyOnRunComplete?: boolean;
}

export type ProviderApi = "openai-chat" | "anthropic-messages";

export interface ProviderSettingsItem {
  name: string;
  api: ProviderApi;
  baseUrl: string;
  models: string[];
  maxTokens?: number | null;
  contextWindow?: number | null;
  imageInput: boolean;
  hasApiKey: boolean;
  apiKeyDisplay: string;
}

export interface HostSettingsView {
  configPath: string;
  exists: boolean;
  model?: string | null;
  reasoning?: ReasoningEffort | null;
  permissionMode: "read_only" | "auto" | "full_access";
  sandboxMode: "read-only" | "workspace-write" | "unrestricted";
  idleUnloadSeconds?: number | null;
  maxSteps?: number | null;
  providers: ProviderSettingsItem[];
}

export interface ProviderSettingsPatch {
  name: string;
  api: ProviderApi;
  baseUrl: string;
  models: string[];
  maxTokens?: number | null;
  contextWindow?: number | null;
  imageInput: boolean;
  apiKeyOverride?: string | null;
}

export interface FetchProviderModelsInput {
  providerName?: string | null;
  api: ProviderApi;
  baseUrl: string;
  apiKeyOverride?: string | null;
}

export interface HostSettingsUpdate {
  model?: string | null;
  reasoning?: ReasoningEffort | null;
  permissionMode: "read_only" | "auto" | "full_access";
  sandboxMode: "read-only" | "workspace-write" | "unrestricted";
  idleUnloadSeconds?: number | null;
  maxSteps?: number | null;
  providers: ProviderSettingsPatch[];
}

export interface IpcErrorPayload {
  code: string;
  message: string;
  errorType?: string | null;
  retryable: boolean;
  details?: Record<string, unknown> | null;
}

export type StreamMessage =
  | { kind: "event"; event: ServerEvent }
  | { kind: "error"; message: string }
  | { kind: "closed" };

export function parseIpcError(err: unknown): IpcErrorPayload {
  if (err && typeof err === "object" && "code" in err && "message" in err) {
    const e = err as Partial<IpcErrorPayload>;
    return {
      code: String(e.code ?? "unknown_error"),
      message: String(e.message ?? "Unknown error"),
      errorType: e.errorType ?? null,
      retryable: Boolean(e.retryable),
      details: e.details ?? null,
    };
  }
  if (err instanceof Error) {
    return {
      code: "client_error",
      message: err.message,
      retryable: false,
    };
  }
  return {
    code: "client_error",
    message: String(err),
    retryable: false,
  };
}
