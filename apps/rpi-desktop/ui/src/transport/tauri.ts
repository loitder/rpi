import { Channel, invoke } from "@tauri-apps/api/core";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import {
  isPermissionGranted,
  requestPermission,
  sendNotification,
} from "@tauri-apps/plugin-notification";
import type {
  ApprovalReply,
  ApprovalRequest,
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
  ServerInfo,
  Session,
  SessionContextView,
  SessionPermissionsView,
  SessionResources,
  SessionTreeView,
  SortOrder,
  StartRunRequest,
  StepSummary,
  StopDaemonOutcome,
  StreamMessage,
  UpdateSessionPermissionsRequest,
  UpdateSessionRequest,
  UpsertProfileInput,
} from "../protocol/types";
import type {
  EventStreamHandlers,
  ListApprovalsParams,
  ListItemsParams,
  ListSessionsParams,
  RpiTransport,
} from "./index";

/**
 * Tauri v2 IPC implementation of `RpiTransport`.
 *
 * All Unix domain sockets, Bearer tokens (OS Keychain), and daemon process control stay isolated
 * inside the Rust host; the WebView communicates strictly over typed Tauri commands & channels.
 */
export class TauriIpcTransport implements RpiTransport {
  connectActiveProfile(): Promise<ConnectionSnapshot> {
    return invoke("connect_active_profile");
  }

  connectProfile(profileId: string): Promise<ConnectionSnapshot> {
    return invoke("connect_profile", { profileId });
  }

  getConnectionSnapshot(): Promise<ConnectionSnapshot | null> {
    return invoke("get_connection_snapshot");
  }

  listProfiles(): Promise<ConnectionProfileView[]> {
    return invoke("list_profiles");
  }

  upsertProfile(input: UpsertProfileInput): Promise<ConnectionProfileView[]> {
    return invoke("upsert_profile", { input });
  }

  deleteProfile(profileId: string): Promise<ConnectionProfileView[]> {
    return invoke("delete_profile", { profileId });
  }

  getDaemonStatus(): Promise<DaemonStatus> {
    return invoke("get_daemon_status");
  }

  restartLocalDaemon(force: boolean): Promise<ConnectionSnapshot> {
    return invoke("restart_local_daemon", { force });
  }

  stopLocalDaemon(force: boolean): Promise<StopDaemonOutcome> {
    return invoke("stop_local_daemon", { force });
  }

  readDaemonLogs(lines?: number): Promise<string> {
    return invoke("read_daemon_logs", { lines });
  }

  getDesktopPreferences(): Promise<DesktopPreferences> {
    return invoke("get_desktop_preferences");
  }

  updateDesktopPreferences(patch: DesktopPreferencesPatch): Promise<DesktopPreferences> {
    return invoke("update_desktop_preferences", { patch });
  }

  getHostSettings(): Promise<HostSettingsView> {
    return invoke("get_host_settings");
  }

  updateHostSettings(update: HostSettingsUpdate): Promise<HostSettingsView> {
    return invoke("update_host_settings", { update });
  }

  fetchProviderModels(input: FetchProviderModelsInput): Promise<string[]> {
    return invoke("fetch_provider_models_cmd", { input });
  }

  async pickWorkspaceDirectory(): Promise<string | null> {
    const selected = await openDialog({
      directory: true,
      multiple: false,
      title: "Select Workspace Folder",
    });
    if (typeof selected === "string" && selected.trim().length > 0) {
      return selected;
    }
    return null;
  }

  async notifyUser(title: string, body: string): Promise<void> {
    try {
      let granted = await isPermissionGranted();
      if (!granted) {
        const perm = await requestPermission();
        granted = perm === "granted";
      }
      if (granted) {
        sendNotification({ title, body });
      }
    } catch {
      // Notifications are best-effort in headless or restricted OS environments.
    }
  }

  async updateTraySummary(activeRuns: number, pendingApprovals: number): Promise<void> {
    try {
      await invoke("update_tray_summary", { activeRuns, pendingApprovals });
    } catch {
      // Ignore tray errors when unavailable.
    }
  }

  async focusMainWindow(): Promise<void> {
    await invoke("focus_main_window");
  }

  async subscribeEvents(handlers: EventStreamHandlers): Promise<void> {
    const channel = new Channel<StreamMessage>();
    channel.onmessage = (msg) => {
      if (msg.kind === "event") {
        handlers.onEvent(msg.event);
      } else if (msg.kind === "error") {
        handlers.onError?.(msg.message);
      } else if (msg.kind === "closed") {
        handlers.onClosed?.();
      }
    };
    await invoke("subscribe_global_events", { channel });
  }

  serverInfo(): Promise<ServerInfo> {
    return invoke("server_info");
  }

  publicConfig(): Promise<PublicConfig> {
    return invoke("public_config");
  }

  listModels(cursor?: string, limit?: number): Promise<ListPage<ModelInfo>> {
    return invoke("list_models", { cursor, limit });
  }

  listSessions(params?: ListSessionsParams): Promise<ListPage<Session>> {
    return invoke("list_sessions", { input: params ?? null });
  }

  createSession(req: CreateSessionRequest): Promise<Session> {
    return invoke("create_session", { req });
  }

  getSession(sessionId: string): Promise<Session> {
    return invoke("get_session", { sessionId });
  }

  updateSession(sessionId: string, req: UpdateSessionRequest): Promise<Session> {
    return invoke("update_session", { sessionId, req });
  }

  openSession(sessionId: string, req?: OpenSessionRequest): Promise<OpenSessionResponse> {
    return invoke("open_session", { sessionId, req: req ?? null });
  }

  closeSession(sessionId: string, force?: boolean): Promise<CloseSessionResponse> {
    return invoke("close_session", { sessionId, force });
  }

  deleteSession(sessionId: string, force?: boolean): Promise<DeleteSessionResponse> {
    return invoke("delete_session", { sessionId, force });
  }

  forkSession(sessionId: string, req?: ForkSessionRequest): Promise<Session> {
    return invoke("fork_session", { sessionId, req: req ?? null });
  }

  sessionResources(sessionId: string): Promise<SessionResources> {
    return invoke("session_resources", { sessionId });
  }

  expandSkill(
    sessionId: string,
    name: string,
    req?: ExpandSkillRequest
  ): Promise<ExpandSkillResponse> {
    return invoke("expand_skill", { sessionId, name, req: req ?? null });
  }

  getSessionPermissions(sessionId: string): Promise<SessionPermissionsView> {
    return invoke("get_session_permissions", { sessionId });
  }

  updateSessionPermissions(
    sessionId: string,
    req: UpdateSessionPermissionsRequest
  ): Promise<SessionPermissionsView> {
    return invoke("update_session_permissions", { sessionId, req });
  }

  revokeSessionGrant(sessionId: string, grantId: string): Promise<RevokeGrantResponse> {
    return invoke("revoke_session_grant", { sessionId, grantId });
  }

  clearSessionGrants(sessionId: string): Promise<RevokeGrantResponse> {
    return invoke("clear_session_grants", { sessionId });
  }

  listItems(sessionId: string, params?: ListItemsParams): Promise<ListPage<Item>> {
    return invoke("list_items", { sessionId, input: params ?? null });
  }

  getSessionContext(sessionId: string): Promise<SessionContextView> {
    return invoke("get_session_context", { sessionId });
  }

  readArtifactLines(
    sessionId: string,
    artifactId: string,
    offset?: number,
    limit?: number
  ): Promise<ArtifactLinesPage> {
    return invoke("read_artifact_lines", { sessionId, artifactId, offset, limit });
  }

  pruneSession(sessionId: string, req?: PruneSessionRequest): Promise<PruneSessionResponse> {
    return invoke("prune_session", { sessionId, req: req ?? null });
  }

  compactSession(
    sessionId: string,
    req?: CompactSessionRequest
  ): Promise<CompactSessionResponse> {
    return invoke("compact_session", { sessionId, req: req ?? null });
  }

  sessionTree(sessionId: string): Promise<SessionTreeView> {
    return invoke("session_tree", { sessionId });
  }

  sessionNode(sessionId: string, nodeId: string): Promise<HistoryNode> {
    return invoke("session_node", { sessionId, nodeId });
  }

  checkoutSession(sessionId: string, req: CheckoutRequest): Promise<CheckoutResponse> {
    return invoke("checkout_session", { sessionId, req });
  }

  listRuns(sessionId: string, cursor?: string, limit?: number): Promise<ListPage<Run>> {
    return invoke("list_runs", { sessionId, cursor, limit });
  }

  startRun(
    sessionId: string,
    req: StartRunRequest,
    idempotencyKey?: string
  ): Promise<Run> {
    return invoke("start_run", { sessionId, req, idempotencyKey });
  }

  listSteps(
    sessionId: string,
    params?: { runId?: string; order?: SortOrder; cursor?: string; limit?: number }
  ): Promise<ListPage<StepSummary>> {
    return invoke("list_steps", {
      sessionId,
      runId: params?.runId,
      order: params?.order,
      cursor: params?.cursor,
      limit: params?.limit,
    });
  }

  enqueueInput(
    sessionId: string,
    runId: string,
    req: EnqueueInputRequest
  ): Promise<EnqueueInputResponse> {
    return invoke("enqueue_input", { sessionId, runId, req });
  }

  clearInputs(sessionId: string, runId: string): Promise<ClearInputsResponse> {
    return invoke("clear_inputs", { sessionId, runId });
  }

  cancelRun(sessionId: string, runId: string): Promise<Run> {
    return invoke("cancel_run", { sessionId, runId });
  }

  listApprovals(params?: ListApprovalsParams): Promise<ListPage<ApprovalRequest>> {
    return invoke("list_approvals", { input: params ?? null });
  }

  replyApproval(approvalId: string, reply: ApprovalReply): Promise<ApprovalRequest> {
    return invoke("reply_approval", { approvalId, reply });
  }
}

export const defaultTransport: RpiTransport = new TauriIpcTransport();
