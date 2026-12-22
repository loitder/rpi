import type {
  ApprovalReply,
  ApprovalRequest,
  ApprovalStatusFilter,
  ArchivedFilter,
  ArtifactLinesPage,
  CheckoutRequest,
  CheckoutResponse,
  ClearInputsResponse,
  CloseSessionResponse,
  CompactSessionRequest,
  CompactSessionResponse,
  ConnectionProfileView,
  ConnectionSnapshot,
  CreateSessionRequest,
  DaemonStatus,
  DeleteSessionResponse,
  DesktopPreferences,
  DesktopPreferencesPatch,
  EnqueueInputRequest,
  EnqueueInputResponse,
  ExpandSkillRequest,
  ExpandSkillResponse,
  FetchProviderModelsInput,
  ForkSessionRequest,
  HistoryNode,
  HostSettingsUpdate,
  HostSettingsView,
  Item,
  ListPage,
  ModelInfo,
  OpenSessionRequest,
  OpenSessionResponse,
  PruneSessionRequest,
  PruneSessionResponse,
  PublicConfig,
  RevokeGrantResponse,
  Run,
  ServerEvent,
  ServerInfo,
  Session,
  SessionContextView,
  SessionPermissionsView,
  SessionResources,
  SessionScopeFilter,
  SessionTreeView,
  SortOrder,
  StartRunRequest,
  StepSummary,
  StopDaemonOutcome,
  UpdateSessionPermissionsRequest,
  UpdateSessionRequest,
  UpsertProfileInput,
} from "../protocol/types";

export interface ListSessionsParams {
  scope?: SessionScopeFilter;
  cwd?: string;
  archived?: ArchivedFilter;
  cursor?: string;
  limit?: number;
}

export interface ListItemsParams {
  cursor?: string;
  limit?: number;
  order?: SortOrder;
}

export interface ListApprovalsParams {
  sessionId?: string;
  runId?: string;
  status?: ApprovalStatusFilter;
  cursor?: string;
  limit?: number;
}

export interface EventStreamHandlers {
  onEvent: (event: ServerEvent) => void;
  onError?: (message: string) => void;
  onClosed?: () => void;
}

/**
 * Pure frontend transport boundary mirroring `rpi_client::RpiClient` plus desktop host services.
 *
 * UI components and Zustand stores depend exclusively on this interface and never import
 * `@tauri-apps/api` directly, keeping a pure browser `HttpSseTransport` pluggable in the future.
 */
export interface RpiTransport {
  // Connection, Profiles & Local Daemon
  connectActiveProfile(): Promise<ConnectionSnapshot>;
  connectProfile(profileId: string): Promise<ConnectionSnapshot>;
  getConnectionSnapshot(): Promise<ConnectionSnapshot | null>;
  listProfiles(): Promise<ConnectionProfileView[]>;
  upsertProfile(input: UpsertProfileInput): Promise<ConnectionProfileView[]>;
  deleteProfile(profileId: string): Promise<ConnectionProfileView[]>;
  getDaemonStatus(): Promise<DaemonStatus>;
  restartLocalDaemon(force: boolean): Promise<ConnectionSnapshot>;
  stopLocalDaemon(force: boolean): Promise<StopDaemonOutcome>;
  readDaemonLogs(lines?: number): Promise<string>;

  // Desktop UI Preferences (`$RPI_HOME/desktop.json`) & Host Config (`$RPI_HOME/config.toml`)
  getDesktopPreferences(): Promise<DesktopPreferences>;
  updateDesktopPreferences(patch: DesktopPreferencesPatch): Promise<DesktopPreferences>;
  getHostSettings(): Promise<HostSettingsView>;
  updateHostSettings(update: HostSettingsUpdate): Promise<HostSettingsView>;
  fetchProviderModels(input: FetchProviderModelsInput): Promise<string[]>;

  // OS Integrations
  pickWorkspaceDirectory(): Promise<string | null>;
  notifyUser(title: string, body: string): Promise<void>;
  updateTraySummary(activeRuns: number, pendingApprovals: number): Promise<void>;
  focusMainWindow(): Promise<void>;

  // Global SSE Stream
  subscribeEvents(handlers: EventStreamHandlers): Promise<void>;

  // Control-Plane RpiClient Contract
  serverInfo(): Promise<ServerInfo>;
  publicConfig(): Promise<PublicConfig>;
  listModels(cursor?: string, limit?: number): Promise<ListPage<ModelInfo>>;

  listSessions(params?: ListSessionsParams): Promise<ListPage<Session>>;
  createSession(req: CreateSessionRequest): Promise<Session>;
  getSession(sessionId: string): Promise<Session>;
  updateSession(sessionId: string, req: UpdateSessionRequest): Promise<Session>;
  openSession(sessionId: string, req?: OpenSessionRequest): Promise<OpenSessionResponse>;
  closeSession(sessionId: string, force?: boolean): Promise<CloseSessionResponse>;
  deleteSession(sessionId: string, force?: boolean): Promise<DeleteSessionResponse>;
  forkSession(sessionId: string, req?: ForkSessionRequest): Promise<Session>;
  sessionResources(sessionId: string): Promise<SessionResources>;
  expandSkill(
    sessionId: string,
    name: string,
    req?: ExpandSkillRequest
  ): Promise<ExpandSkillResponse>;

  getSessionPermissions(sessionId: string): Promise<SessionPermissionsView>;
  updateSessionPermissions(
    sessionId: string,
    req: UpdateSessionPermissionsRequest
  ): Promise<SessionPermissionsView>;
  revokeSessionGrant(sessionId: string, grantId: string): Promise<RevokeGrantResponse>;
  clearSessionGrants(sessionId: string): Promise<RevokeGrantResponse>;

  listItems(sessionId: string, params?: ListItemsParams): Promise<ListPage<Item>>;
  getSessionContext(sessionId: string): Promise<SessionContextView>;
  readArtifactLines(
    sessionId: string,
    artifactId: string,
    offset?: number,
    limit?: number
  ): Promise<ArtifactLinesPage>;
  pruneSession(sessionId: string, req?: PruneSessionRequest): Promise<PruneSessionResponse>;
  compactSession(
    sessionId: string,
    req?: CompactSessionRequest
  ): Promise<CompactSessionResponse>;
  sessionTree(sessionId: string): Promise<SessionTreeView>;
  sessionNode(sessionId: string, nodeId: string): Promise<HistoryNode>;
  checkoutSession(sessionId: string, req: CheckoutRequest): Promise<CheckoutResponse>;

  listRuns(sessionId: string, cursor?: string, limit?: number): Promise<ListPage<Run>>;
  startRun(
    sessionId: string,
    req: StartRunRequest,
    idempotencyKey?: string
  ): Promise<Run>;
  listSteps(
    sessionId: string,
    params?: { runId?: string; order?: SortOrder; cursor?: string; limit?: number }
  ): Promise<ListPage<StepSummary>>;
  enqueueInput(
    sessionId: string,
    runId: string,
    req: EnqueueInputRequest
  ): Promise<EnqueueInputResponse>;
  clearInputs(sessionId: string, runId: string): Promise<ClearInputsResponse>;
  cancelRun(sessionId: string, runId: string): Promise<Run>;

  listApprovals(params?: ListApprovalsParams): Promise<ListPage<ApprovalRequest>>;
  replyApproval(approvalId: string, reply: ApprovalReply): Promise<ApprovalRequest>;
}
