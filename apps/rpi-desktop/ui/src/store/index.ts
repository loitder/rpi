import { create } from "zustand";
import type {
  ApprovalDecision,
  ApprovalRequest,
  ArtifactLinesPage,
  ConnectionProfileView,
  ConnectionSnapshot,
  ContentPart,
  DaemonStatus,
  DesktopPreferences,
  DesktopPreferencesPatch,
  HistoryNode,
  IpcErrorPayload,
  Item,
  ModelInfo,
  PermissionModeDto,
  PublicConfig,
  ReasoningEffort,
  Run,
  ServerEvent,
  Session,
  SessionContextView,
  SessionPermissionsView,
  SessionResources,
  SessionTreeView,
  SettingsTab,
  StageView,
  StepSummary,
  UpdateSessionPermissionsRequest,
  UpsertProfileInput,
} from "../protocol/types";
import { parseIpcError } from "../protocol/types";
import type { RpiTransport } from "../transport";
import { defaultTransport } from "../transport/tauri";
import { DeltaCoalescer, type BufferedDeltaBatch } from "./streamBuffer";

export interface SessionViewState {
  items: Item[];
  streamingToolArgs: Record<string, string>;
  streamingToolOutput: Record<string, unknown[]>;
  context: SessionContextView | null;
  contextError: string | null;
  tree: SessionTreeView | null;
  nodeCache: Record<string, HistoryNode>;
  permissions: SessionPermissionsView | null;
  resources: SessionResources | null;
  runs: Run[];
  stepsByRun: Record<string, StepSummary[]>;
  lockedReadOnly: boolean;
  lastEventSeq: bigint | null;
  lastRecordSeq: bigint | null;
  loading: boolean;
}

function emptySessionView(): SessionViewState {
  return {
    items: [],
    streamingToolArgs: {},
    streamingToolOutput: {},
    context: null,
    contextError: null,
    tree: null,
    nodeCache: {},
    permissions: null,
    resources: null,
    runs: [],
    stepsByRun: {},
    lockedReadOnly: false,
    lastEventSeq: null,
    lastRecordSeq: null,
    loading: false,
  };
}

function parseSeq(raw?: string | null): bigint | null {
  if (!raw) return null;
  try {
    return BigInt(raw);
  } catch {
    return null;
  }
}

function sortSessionsByUpdated(sessions: Record<string, Session>): string[] {
  return Object.values(sessions)
    .sort((a, b) => (b.updatedAt > a.updatedAt ? 1 : b.updatedAt < a.updatedAt ? -1 : 0))
    .map((s) => s.id);
}

export interface ToastNotice {
  id: number;
  level: "info" | "warning" | "error";
  message: string;
}

export interface DesktopStore {
  transport: RpiTransport;
  initialized: boolean;
  connecting: boolean;
  connection: ConnectionSnapshot | null;
  connectionError: IpcErrorPayload | null;
  versionMismatch: { running: string; expected: string } | null;
  profiles: ConnectionProfileView[];
  daemonStatus: DaemonStatus | null;
  prefs: DesktopPreferences | null;

  publicConfig: PublicConfig | null;
  models: ModelInfo[];
  sessions: Record<string, Session>;
  sessionOrder: string[];
  showArchived: boolean;
  activeSessionId: string | null;
  sessionData: Record<string, SessionViewState>;
  approvals: Record<string, ApprovalRequest>;

  // Stage View, Modals & Drawers
  activeStageView: StageView;
  highlightedItemId: string | null;
  focusedTreeItemId: string | null;
  focusedInspectorStep: number | null;
  artifactViewer: { sessionId: string; artifactId: string; title?: string } | null;
  commandPaletteOpen: boolean;
  approvalDrawerOpen: boolean;
  settingsModalOpen: boolean;
  settingsTab: SettingsTab;
  toast: ToastNotice | null;

  // Lifecycle & Connection
  bootstrap: () => Promise<void>;
  connectProfile: (profileId: string) => Promise<void>;
  refreshDaemonStatus: () => Promise<void>;
  restartLocalDaemon: (force?: boolean) => Promise<void>;
  upsertProfile: (input: UpsertProfileInput) => Promise<void>;
  deleteProfile: (profileId: string) => Promise<void>;
  updatePreferences: (patch: DesktopPreferencesPatch) => Promise<void>;
  addWorkspace: () => Promise<string | null>;
  unpinWorkspace: (cwd: string) => Promise<void>;

  // Sessions
  refreshSessions: () => Promise<void>;
  setShowArchived: (show: boolean) => Promise<void>;
  selectSession: (sessionId: string) => Promise<void>;
  resyncSession: (sessionId: string) => Promise<void>;
  ensureSessionOpen: (sessionId: string) => Promise<boolean>;
  createSession: (cwd: string) => Promise<Session | null>;
  renameSession: (sessionId: string, title: string) => Promise<void>;
  archiveSession: (sessionId: string, archived: boolean) => Promise<void>;
  forkSession: (sessionId: string, fromItemId?: string, title?: string) => Promise<Session | null>;
  closeSession: (sessionId: string, force?: boolean) => Promise<void>;
  deleteSession: (sessionId: string, force?: boolean) => Promise<void>;

  // Runs, Skills, Permissions, Tree & Compaction
  sendInput: (
    sessionId: string,
    parts: ContentPart[],
    mode: "prompt" | "steer" | "follow_up"
  ) => Promise<void>;
  expandAndRunSkill: (sessionId: string, skillName: string, args: string) => Promise<void>;
  cancelActiveRun: (sessionId: string) => Promise<void>;
  updateSessionModel: (
    sessionId: string,
    modelId?: string,
    reasoning?: ReasoningEffort
  ) => Promise<void>;
  updateSessionPermissions: (
    sessionId: string,
    req: UpdateSessionPermissionsRequest
  ) => Promise<void>;
  toggleSafePermissionMode: () => Promise<void>;
  revokeSessionGrant: (sessionId: string, grantId: string) => Promise<void>;
  clearSessionGrants: (sessionId: string) => Promise<void>;
  loadSessionTree: (sessionId: string) => Promise<void>;
  fetchSessionNode: (sessionId: string, nodeId: string) => Promise<HistoryNode | null>;
  checkoutBranch: (sessionId: string, itemId: string | null) => Promise<void>;
  pruneSession: (sessionId: string, protectRecentTokens?: number) => Promise<void>;
  compactSession: (
    sessionId: string,
    summary?: string,
    retainedFromItemId?: string,
    instructions?: string
  ) => Promise<void>;
  refreshSessionContext: (sessionId: string) => Promise<void>;
  refreshInspectorData: (sessionId: string) => Promise<void>;

  // Approvals
  replyApproval: (
    approvalId: string,
    decision: ApprovalDecision,
    reason?: string
  ) => Promise<void>;

  // UI toggles
  setActiveStageView: (view: StageView) => void;
  jumpToChatItem: (itemId: string) => void;
  jumpToTreeNode: (itemId: string) => void;
  jumpToInspectorStep: (globalStepIndex: number) => void;
  clearFocusedInspectorStep: () => void;
  openArtifactViewer: (sessionId: string, artifactId: string, title?: string) => void;
  closeArtifactViewer: () => void;
  readArtifactLines: (
    sessionId: string,
    artifactId: string,
    offset?: number,
    limit?: number
  ) => Promise<ArtifactLinesPage>;
  setCommandPaletteOpen: (open: boolean) => void;
  setApprovalDrawerOpen: (open: boolean) => void;
  openSettings: (tab?: SettingsTab) => void;
  setSettingsModalOpen: (open: boolean) => void;
  setSettingsTab: (tab: SettingsTab) => void;
  showToast: (level: ToastNotice["level"], message: string) => void;
  clearToast: () => void;

  // Internal event ingestion
  _handleServerEvent: (event: ServerEvent) => void;
  _applyDeltaBatches: (batches: BufferedDeltaBatch[]) => void;
  _syncTray: () => void;
}

let toastSeq = 0;
let reconnectTimer: number | null = null;
let coalescer: DeltaCoalescer | null = null;

function getCoalescer(storeGet: () => DesktopStore): DeltaCoalescer {
  if (!coalescer) {
    coalescer = new DeltaCoalescer((batches) => {
      storeGet()._applyDeltaBatches(batches);
    }, 30);
  }
  return coalescer;
}

function applyDeltaToItem(item: Item, batch: BufferedDeltaBatch): Item {
  if (item.type === "assistant_message" && batch.textAppend) {
    const content = [...item.content];
    const last = content[content.length - 1];
    if (last && last.type === "text") {
      content[content.length - 1] = { ...last, text: last.text + batch.textAppend };
    } else {
      content.push({ type: "text", text: batch.textAppend });
    }
    return { ...item, content };
  }
  if (item.type === "reasoning" && batch.reasoningAppend) {
    return { ...item, text: (item.text ?? "") + batch.reasoningAppend };
  }
  return item;
}

export const useDesktopStore = create<DesktopStore>((set, get) => {
  const startGlobalStream = async () => {
    const { transport } = get();
    if (reconnectTimer !== null) {
      window.clearTimeout(reconnectTimer);
      reconnectTimer = null;
    }
    try {
      await transport.subscribeEvents({
        onEvent: (event) => get()._handleServerEvent(event),
        onError: () => {
          scheduleReconnect();
        },
        onClosed: () => {
          scheduleReconnect();
        },
      });
    } catch {
      scheduleReconnect();
    }
  };

  const scheduleReconnect = () => {
    if (reconnectTimer !== null) return;
    reconnectTimer = window.setTimeout(async () => {
      reconnectTimer = null;
      const { connection } = get();
      if (!connection?.connected) return;
      await startGlobalStream();
      await get().refreshSessions();
      const activeId = get().activeSessionId;
      if (activeId) {
        await get().resyncSession(activeId);
      }
    }, 1500);
  };

  const loadPostConnectData = async () => {
    const { transport } = get();
    const [cfg, modelsPage, approvalsPage] = await Promise.all([
      transport.publicConfig().catch(() => null),
      transport.listModels(undefined, 200).catch(() => ({ data: [], hasMore: false })),
      transport
        .listApprovals({ status: "pending", limit: 200 })
        .catch(() => ({ data: [], hasMore: false })),
    ]);

    const approvalMap: Record<string, ApprovalRequest> = {};
    for (const apr of approvalsPage.data) {
      if (apr.status === "pending") {
        approvalMap[apr.id] = apr;
      }
    }

    set({
      publicConfig: cfg,
      models: modelsPage.data,
      approvals: approvalMap,
    });

    await get().refreshSessions();
    await startGlobalStream();
    get()._syncTray();

    // Auto-select most recent session if none selected yet.
    const { activeSessionId, sessionOrder } = get();
    if (!activeSessionId && sessionOrder.length > 0) {
      await get().selectSession(sessionOrder[0]);
    }
  };

  return {
    transport: defaultTransport,
    initialized: false,
    connecting: false,
    connection: null,
    connectionError: null,
    versionMismatch: null,
    profiles: [],
    daemonStatus: null,
    prefs: null,

    publicConfig: null,
    models: [],
    sessions: {},
    sessionOrder: [],
    showArchived: false,
    activeSessionId: null,
    sessionData: {},
    approvals: {},

    activeStageView: "chat",
    highlightedItemId: null,
    focusedTreeItemId: null,
    focusedInspectorStep: null,
    artifactViewer: null,
    commandPaletteOpen: false,
    approvalDrawerOpen: false,
    settingsModalOpen: false,
    settingsTab: "appearance",
    toast: null,

    bootstrap: async () => {
      const { transport } = get();
      set({ connecting: true, connectionError: null, versionMismatch: null });
      try {
        const [prefs, profiles] = await Promise.all([
          transport.getDesktopPreferences(),
          transport.listProfiles(),
        ]);
        set({ prefs, profiles });

        const snapshot = await transport.connectActiveProfile();
        set({
          connection: snapshot,
          connecting: false,
          initialized: true,
          connectionError: null,
          versionMismatch: null,
        });

        await loadPostConnectData();
        void get().refreshDaemonStatus();
      } catch (err) {
        const parsed = parseIpcError(err);
        const versionMismatch =
          parsed.code === "version_mismatch" && parsed.details
            ? {
                running: String(parsed.details.running ?? "unknown"),
                expected: String(parsed.details.expected ?? "v1"),
              }
            : null;
        set({
          connecting: false,
          initialized: true,
          connectionError: parsed,
          versionMismatch,
        });
        void get().refreshDaemonStatus();
      }
    },

    connectProfile: async (profileId) => {
      const { transport } = get();
      getCoalescer(get).clearAll();
      set({
        connecting: true,
        connectionError: null,
        versionMismatch: null,
        sessions: {},
        sessionOrder: [],
        sessionData: {},
        activeSessionId: null,
        approvals: {},
      });
      try {
        const snapshot = await transport.connectProfile(profileId);
        const [prefs, profiles] = await Promise.all([
          transport.getDesktopPreferences(),
          transport.listProfiles(),
        ]);
        set({
          connection: snapshot,
          prefs,
          profiles,
          connecting: false,
        });
        await loadPostConnectData();
        void get().refreshDaemonStatus();
        get().showToast("info", `Connected to ${snapshot.profileName}`);
      } catch (err) {
        const parsed = parseIpcError(err);
        set({
          connecting: false,
          connectionError: parsed,
        });
        get().showToast("error", parsed.message);
      }
    },

    refreshDaemonStatus: async () => {
      try {
        const daemonStatus = await get().transport.getDaemonStatus();
        set({ daemonStatus });
      } catch {
        // Best-effort status check.
      }
    },

    restartLocalDaemon: async (force = false) => {
      const { transport } = get();
      set({ connecting: true, connectionError: null, versionMismatch: null });
      try {
        const snapshot = await transport.restartLocalDaemon(force);
        set({ connection: snapshot, connecting: false });
        await loadPostConnectData();
        await get().refreshDaemonStatus();
        get().showToast("info", "Local daemon restarted.");
      } catch (err) {
        const parsed = parseIpcError(err);
        set({ connecting: false, connectionError: parsed });
        get().showToast("error", parsed.message);
      }
    },

    upsertProfile: async (input) => {
      try {
        const profiles = await get().transport.upsertProfile(input);
        set({ profiles });
        get().showToast("info", `Saved connection profile "${input.name}"`);
      } catch (err) {
        get().showToast("error", parseIpcError(err).message);
        throw err;
      }
    },

    deleteProfile: async (profileId) => {
      try {
        const profiles = await get().transport.deleteProfile(profileId);
        set({ profiles });
        if (get().connection?.profileId === profileId) {
          await get().connectProfile("local");
        }
      } catch (err) {
        get().showToast("error", parseIpcError(err).message);
      }
    },

    updatePreferences: async (patch) => {
      try {
        const prefs = await get().transport.updateDesktopPreferences(patch);
        set({ prefs });
      } catch (err) {
        get().showToast("error", parseIpcError(err).message);
      }
    },

    addWorkspace: async () => {
      const { transport, prefs } = get();
      const picked = await transport.pickWorkspaceDirectory();
      if (!picked) return null;
      const existing = prefs?.pinnedWorkspaces ?? [];
      if (!existing.includes(picked)) {
        await get().updatePreferences({ pinnedWorkspaces: [...existing, picked] });
      }
      return picked;
    },

    unpinWorkspace: async (cwd) => {
      const existing = get().prefs?.pinnedWorkspaces ?? [];
      await get().updatePreferences({
        pinnedWorkspaces: existing.filter((p) => p !== cwd),
      });
    },

    refreshSessions: async () => {
      const { transport, showArchived } = get();
      const map: Record<string, Session> = {};
      let cursor: string | undefined;
      for (let i = 0; i < 10; i++) {
        const page = await transport.listSessions({
          archived: showArchived ? "all" : "false",
          limit: 200,
          cursor,
        });
        for (const s of page.data) {
          map[s.id] = s;
        }
        if (page.hasMore && page.nextCursor) {
          cursor = page.nextCursor;
        } else {
          break;
        }
      }
      set({
        sessions: map,
        sessionOrder: sortSessionsByUpdated(map),
      });
      get()._syncTray();
    },

    setShowArchived: async (show) => {
      set({ showArchived: show });
      await get().refreshSessions();
    },

    // Browse Lock-Free: reading session metadata, items, and tree NEVER calls `openSession`.
    selectSession: async (sessionId) => {
      set({ activeSessionId: sessionId });
      await get().resyncSession(sessionId);
    },

    resyncSession: async (sessionId) => {
      const { transport } = get();
      getCoalescer(get).clearSession(sessionId);
      set((state) => ({
        sessionData: {
          ...state.sessionData,
          [sessionId]: {
            ...(state.sessionData[sessionId] ?? emptySessionView()),
            loading: true,
          },
        },
      }));

      try {
        // Lock-free offline-capable endpoints: session, items, tree, context, runs, steps, permissions, resources, approvals.
        const [session, itemsPage, tree, context, runsPage, stepsPage, permissions, resources, approvalsPage] = await Promise.all([
          transport.getSession(sessionId),
          transport.listItems(sessionId, { limit: 200, order: "asc" }),
          transport.sessionTree(sessionId).catch(() => null),
          transport.getSessionContext(sessionId).catch(() => null),
          transport.listRuns(sessionId, undefined, 100).catch(() => ({ data: [], hasMore: false })),
          transport.listSteps(sessionId, { order: "asc", limit: 200 }).catch(() => ({ data: [], hasMore: false, nextCursor: null })),
          transport.getSessionPermissions(sessionId).catch(() => null),
          transport.sessionResources(sessionId).catch(() => null),
          transport
            .listApprovals({ sessionId, status: "pending", limit: 100 })
            .catch(() => ({ data: [], hasMore: false })),
        ]);

        // Load full pages if history exceeds 200 items.
        const allItems = [...itemsPage.data];
        let cursor = itemsPage.hasMore ? itemsPage.nextCursor ?? undefined : undefined;
        while (cursor) {
          const next = await transport.listItems(sessionId, {
            limit: 200,
            order: "asc",
            cursor,
          });
          allItems.push(...next.data);
          cursor = next.hasMore ? next.nextCursor ?? undefined : undefined;
        }

        // Load full pages if session exceeds 200 steps (single session-level endpoint, zero N+1).
        const allSteps = [...stepsPage.data];
        let stepCursor = stepsPage.hasMore ? stepsPage.nextCursor ?? undefined : undefined;
        while (stepCursor) {
          const next = await transport.listSteps(sessionId, {
            order: "asc",
            cursor: stepCursor,
            limit: 200,
          });
          allSteps.push(...next.data);
          stepCursor = next.hasMore ? next.nextCursor ?? undefined : undefined;
        }
        const stepsByRun: Record<string, StepSummary[]> = {};
        for (const step of allSteps) {
          (stepsByRun[step.runId] ??= []).push(step);
        }
        const runs = runsPage.data;

        set((state) => {
          const nextSessions = { ...state.sessions, [session.id]: session };
          const nextApprovals = { ...state.approvals };
          // Refresh pending approvals for this session.
          for (const key of Object.keys(nextApprovals)) {
            if (nextApprovals[key].sessionId === sessionId) {
              delete nextApprovals[key];
            }
          }
          for (const apr of approvalsPage.data) {
            if (apr.status === "pending") {
              nextApprovals[apr.id] = apr;
            }
          }

          const prev = state.sessionData[sessionId] ?? emptySessionView();
          return {
            sessions: nextSessions,
            sessionOrder: sortSessionsByUpdated(nextSessions),
            approvals: nextApprovals,
            sessionData: {
              ...state.sessionData,
              [sessionId]: {
                ...prev,
                items: allItems,
                streamingToolArgs: {},
                streamingToolOutput: {},
                context: context ?? prev.context,
                tree,
                permissions: permissions ?? prev.permissions,
                resources: resources ?? prev.resources,
                runs,
                stepsByRun,
                lockedReadOnly: session.loaded ? false : prev.lockedReadOnly,
                lastEventSeq: parseSeq(session.eventSeq),
                lastRecordSeq: parseSeq(session.recordSeq),
                loading: false,
              },
            },
          };
        });
        get()._syncTray();
      } catch (err) {
        const parsed = parseIpcError(err);
        set((state) => ({
          sessionData: {
            ...state.sessionData,
            [sessionId]: {
              ...(state.sessionData[sessionId] ?? emptySessionView()),
              loading: false,
            },
          },
        }));
        get().showToast("error", parsed.message);
      }
    },

    // Act Lazy-Open: acquire write lock only when performing a mutation or starting a run.
    ensureSessionOpen: async (sessionId) => {
      const existing = get().sessions[sessionId];
      if (existing?.loaded) return true;
      try {
        const opened = await get().transport.openSession(sessionId, {});
        set((state) => {
          const nextSessions = { ...state.sessions, [opened.session.id]: opened.session };
          return {
            sessions: nextSessions,
            sessionOrder: sortSessionsByUpdated(nextSessions),
            sessionData: {
              ...state.sessionData,
              [sessionId]: {
                ...(state.sessionData[sessionId] ?? emptySessionView()),
                lockedReadOnly: false,
              },
            },
          };
        });
        void get().refreshInspectorData(sessionId);
        return true;
      } catch (err) {
        const parsed = parseIpcError(err);
        if (parsed.code === "session_locked") {
          set((state) => ({
            sessionData: {
              ...state.sessionData,
              [sessionId]: {
                ...(state.sessionData[sessionId] ?? emptySessionView()),
                lockedReadOnly: true,
              },
            },
          }));
          get().showToast(
            "warning",
            "Session is locked by another process (for example `rpi --embedded`). Viewing read-only."
          );
          return false;
        }
        get().showToast("error", parsed.message);
        return false;
      }
    },

    createSession: async (cwd) => {
      try {
        const created = await get().transport.createSession({ cwd });
        set((state) => {
          const nextSessions = { ...state.sessions, [created.id]: created };
          return {
            sessions: nextSessions,
            sessionOrder: sortSessionsByUpdated(nextSessions),
            activeSessionId: created.id,
          };
        });
        await get().resyncSession(created.id);
        return created;
      } catch (err) {
        get().showToast("error", parseIpcError(err).message);
        return null;
      }
    },

    renameSession: async (sessionId, title) => {
      const trimmed = title.trim();
      if (!trimmed) return;
      try {
        const updated = await get().transport.updateSession(sessionId, { title: trimmed });
        set((state) => {
          const nextSessions = { ...state.sessions, [updated.id]: updated };
          return {
            sessions: nextSessions,
            sessionOrder: sortSessionsByUpdated(nextSessions),
          };
        });
      } catch (err) {
        get().showToast("error", parseIpcError(err).message);
      }
    },

    archiveSession: async (sessionId, archived) => {
      try {
        const updated = await get().transport.updateSession(sessionId, { archived });
        set((state) => {
          const nextSessions = { ...state.sessions };
          if (archived && !state.showArchived) {
            delete nextSessions[sessionId];
          } else {
            nextSessions[updated.id] = updated;
          }
          const order = sortSessionsByUpdated(nextSessions);
          return {
            sessions: nextSessions,
            sessionOrder: order,
            activeSessionId:
              state.activeSessionId === sessionId && archived && !state.showArchived
                ? order[0] ?? null
                : state.activeSessionId,
          };
        });
      } catch (err) {
        get().showToast("error", parseIpcError(err).message);
      }
    },

    forkSession: async (sessionId, fromItemId, title) => {
      try {
        const forked = await get().transport.forkSession(sessionId, {
          fromItemId: fromItemId ?? null,
          title: title ?? null,
        });
        set((state) => {
          const nextSessions = { ...state.sessions, [forked.id]: forked };
          return {
            sessions: nextSessions,
            sessionOrder: sortSessionsByUpdated(nextSessions),
            activeSessionId: forked.id,
          };
        });
        await get().resyncSession(forked.id);
        get().showToast("info", "Forked into new session.");
        return forked;
      } catch (err) {
        get().showToast("error", parseIpcError(err).message);
        return null;
      }
    },

    closeSession: async (sessionId, force = false) => {
      try {
        await get().transport.closeSession(sessionId, force);
        const refreshed = await get().transport.getSession(sessionId).catch(() => null);
        set((state) => {
          const nextSessions = { ...state.sessions };
          if (refreshed) {
            nextSessions[refreshed.id] = refreshed;
          }
          return {
            sessions: nextSessions,
            sessionOrder: sortSessionsByUpdated(nextSessions),
          };
        });
        get().showToast("info", "Session unloaded and write lock released.");
      } catch (err) {
        get().showToast("error", parseIpcError(err).message);
      }
    },

    deleteSession: async (sessionId, force = false) => {
      try {
        await get().transport.deleteSession(sessionId, force);
        set((state) => {
          const nextSessions = { ...state.sessions };
          delete nextSessions[sessionId];
          const nextData = { ...state.sessionData };
          delete nextData[sessionId];
          const nextApprovals = { ...state.approvals };
          for (const key of Object.keys(nextApprovals)) {
            if (nextApprovals[key].sessionId === sessionId) {
              delete nextApprovals[key];
            }
          }
          const order = sortSessionsByUpdated(nextSessions);
          return {
            sessions: nextSessions,
            sessionOrder: order,
            sessionData: nextData,
            approvals: nextApprovals,
            activeSessionId:
              state.activeSessionId === sessionId ? order[0] ?? null : state.activeSessionId,
          };
        });
        get()._syncTray();
      } catch (err) {
        get().showToast("error", parseIpcError(err).message);
        throw err;
      }
    },

    sendInput: async (sessionId, parts, mode) => {
      const opened = await get().ensureSessionOpen(sessionId);
      if (!opened) return;
      const session = get().sessions[sessionId];
      const activeRunId = session?.activeRunId;

      try {
        if (activeRunId && (mode === "steer" || mode === "follow_up")) {
          await get().transport.enqueueInput(sessionId, activeRunId, {
            delivery: mode,
            input: parts,
          });
          get().showToast("info", mode === "steer" ? "Steering input queued." : "Follow-up queued.");
        } else {
          const idempotencyKey =
            typeof crypto !== "undefined" && "randomUUID" in crypto
              ? crypto.randomUUID()
              : `run-${Date.now()}-${Math.random().toString(36).slice(2)}`;
          await get().transport.startRun(
            sessionId,
            { input: parts },
            idempotencyKey
          );
        }
      } catch (err) {
        get().showToast("error", parseIpcError(err).message);
      }
    },

    expandAndRunSkill: async (sessionId, skillName, args) => {
      const opened = await get().ensureSessionOpen(sessionId);
      if (!opened) return;
      try {
        const expanded = await get().transport.expandSkill(sessionId, skillName, {
          arguments: args.trim() ? args : null,
        });
        const session = get().sessions[sessionId];
        const mode = session?.activeRunId ? "steer" : "prompt";
        await get().sendInput(sessionId, [{ type: "text", text: expanded.expandedText }], mode);
      } catch (err) {
        get().showToast("error", parseIpcError(err).message);
      }
    },

    cancelActiveRun: async (sessionId) => {
      const runId = get().sessions[sessionId]?.activeRunId;
      if (!runId) return;
      try {
        await get().transport.cancelRun(sessionId, runId);
      } catch (err) {
        get().showToast("error", parseIpcError(err).message);
      }
    },

    updateSessionModel: async (sessionId, modelId, reasoning) => {
      const opened = await get().ensureSessionOpen(sessionId);
      if (!opened) return;
      try {
        const updated = await get().transport.updateSession(sessionId, {
          modelId: modelId ?? null,
          options: reasoning ? { reasoning } : null,
        });
        set((state) => ({
          sessions: { ...state.sessions, [updated.id]: updated },
        }));
        void get().refreshSessionContext(sessionId);
      } catch (err) {
        get().showToast("error", parseIpcError(err).message);
      }
    },

    updateSessionPermissions: async (sessionId, req) => {
      const opened = await get().ensureSessionOpen(sessionId);
      if (!opened) return;
      try {
        const view = await get().transport.updateSessionPermissions(sessionId, req);
        set((state) => ({
          sessionData: {
            ...state.sessionData,
            [sessionId]: {
              ...(state.sessionData[sessionId] ?? emptySessionView()),
              permissions: view,
            },
          },
        }));
      } catch (err) {
        get().showToast("error", parseIpcError(err).message);
      }
    },

    // Shift+Tab cycles ONLY between `auto` and `read_only`, never accidentally entering `full_access`.
    toggleSafePermissionMode: async () => {
      const sessionId = get().activeSessionId;
      if (!sessionId) return;
      const currentMode = get().sessionData[sessionId]?.permissions?.mode ?? "auto";
      const nextMode: PermissionModeDto = currentMode === "read_only" ? "auto" : "read_only";
      await get().updateSessionPermissions(sessionId, { mode: nextMode });
    },

    revokeSessionGrant: async (sessionId, grantId) => {
      try {
        await get().transport.revokeSessionGrant(sessionId, grantId);
        await get().refreshInspectorData(sessionId);
      } catch (err) {
        get().showToast("error", parseIpcError(err).message);
      }
    },

    clearSessionGrants: async (sessionId) => {
      try {
        await get().transport.clearSessionGrants(sessionId);
        await get().refreshInspectorData(sessionId);
      } catch (err) {
        get().showToast("error", parseIpcError(err).message);
      }
    },

    loadSessionTree: async (sessionId) => {
      try {
        const tree = await get().transport.sessionTree(sessionId);
        set((state) => ({
          sessionData: {
            ...state.sessionData,
            [sessionId]: {
              ...(state.sessionData[sessionId] ?? emptySessionView()),
              tree,
            },
          },
        }));
      } catch (err) {
        get().showToast("error", parseIpcError(err).message);
      }
    },

    fetchSessionNode: async (sessionId, nodeId) => {
      const cached = get().sessionData[sessionId]?.nodeCache[nodeId];
      if (cached) return cached;
      try {
        const node = await get().transport.sessionNode(sessionId, nodeId);
        set((state) => {
          const prev = state.sessionData[sessionId] ?? emptySessionView();
          return {
            sessionData: {
              ...state.sessionData,
              [sessionId]: {
                ...prev,
                nodeCache: { ...prev.nodeCache, [nodeId]: node },
              },
            },
          };
        });
        return node;
      } catch (err) {
        get().showToast("error", parseIpcError(err).message);
        return null;
      }
    },

    checkoutBranch: async (sessionId, itemId) => {
      const opened = await get().ensureSessionOpen(sessionId);
      if (!opened) return;
      try {
        await get().transport.checkoutSession(sessionId, { itemId });
        await get().resyncSession(sessionId);
        await get().loadSessionTree(sessionId);
        get().showToast("info", itemId ? `Checked out ${itemId}` : "Checked out root branch");
      } catch (err) {
        get().showToast("error", parseIpcError(err).message);
      }
    },

    pruneSession: async (sessionId, protectRecentTokens) => {
      const opened = await get().ensureSessionOpen(sessionId);
      if (!opened) return;
      try {
        const res = await get().transport.pruneSession(sessionId, {
          protectRecentTokens: protectRecentTokens ?? null,
        });
        await get().refreshSessionContext(sessionId);
        if (res.prunedCount === 0) {
          get().showToast("info", "Nothing eligible to prune within protection window.");
        } else {
          get().showToast(
            "info",
            `Pruned ${res.prunedCount} tool output(s), saved ~${res.savedTokens.toLocaleString()} tokens.`
          );
        }
      } catch (err) {
        get().showToast("error", parseIpcError(err).message);
      }
    },

    compactSession: async (sessionId, summary, retainedFromItemId, instructions) => {
      const opened = await get().ensureSessionOpen(sessionId);
      if (!opened) return;
      try {
        await get().transport.compactSession(sessionId, {
          summary: summary ?? null,
          retainedFromItemId: retainedFromItemId ?? null,
          instructions: instructions ?? null,
        });
        await get().resyncSession(sessionId);
        get().showToast("info", "Context compacted.");
      } catch (err) {
        get().showToast("error", parseIpcError(err).message);
      }
    },

    refreshSessionContext: async (sessionId) => {
      try {
        const context = await get().transport.getSessionContext(sessionId);
        set((state) => ({
          sessionData: {
            ...state.sessionData,
            [sessionId]: {
              ...(state.sessionData[sessionId] ?? emptySessionView()),
              context,
              contextError: null,
            },
          },
        }));
      } catch (err) {
        const message = parseIpcError(err).message;
        set((state) => ({
          sessionData: {
            ...state.sessionData,
            [sessionId]: {
              ...(state.sessionData[sessionId] ?? emptySessionView()),
              contextError: message,
            },
          },
        }));
      }
    },

    refreshInspectorData: async (sessionId) => {
      const { transport } = get();
      let contextError: string | null = null;
      const [context, runsPage, stepsPage, permissions, resources] = await Promise.all([
        transport.getSessionContext(sessionId).catch((err) => {
          contextError = parseIpcError(err).message;
          return null;
        }),
        transport.listRuns(sessionId, undefined, 100).catch(() => ({ data: [], hasMore: false })),
        transport.listSteps(sessionId, { order: "asc", limit: 200 }).catch(() => ({ data: [], hasMore: false, nextCursor: null })),
        transport.getSessionPermissions(sessionId).catch(() => null),
        transport.sessionResources(sessionId).catch(() => null),
      ]);
      const allSteps = [...stepsPage.data];
      let stepCursor = stepsPage.hasMore ? stepsPage.nextCursor ?? undefined : undefined;
      while (stepCursor) {
        const next = await transport.listSteps(sessionId, {
          order: "asc",
          cursor: stepCursor,
          limit: 200,
        });
        allSteps.push(...next.data);
        stepCursor = next.hasMore ? next.nextCursor ?? undefined : undefined;
      }
      const stepsByRun: Record<string, StepSummary[]> = {};
      for (const step of allSteps) {
        (stepsByRun[step.runId] ??= []).push(step);
      }
      set((state) => ({
        sessionData: {
          ...state.sessionData,
          [sessionId]: {
            ...(state.sessionData[sessionId] ?? emptySessionView()),
            context: context ?? state.sessionData[sessionId]?.context ?? null,
            contextError: context ? null : contextError,
            permissions: permissions ?? state.sessionData[sessionId]?.permissions ?? null,
            resources: resources ?? state.sessionData[sessionId]?.resources ?? null,
            runs: runsPage.data,
            stepsByRun,
          },
        },
      }));
    },

    replyApproval: async (approvalId, decision, reason) => {
      try {
        const resolved = await get().transport.replyApproval(approvalId, {
          decision,
          reason: reason?.trim() ? reason.trim() : null,
        });
        set((state) => {
          const nextApprovals = { ...state.approvals };
          delete nextApprovals[resolved.id];
          return { approvals: nextApprovals };
        });
        get()._syncTray();
        if (decision === "allow_session" || decision === "allow_always" || decision === "deny_always") {
          void get().refreshInspectorData(resolved.sessionId);
        }
      } catch (err) {
        get().showToast("error", parseIpcError(err).message);
      }
    },

    setActiveStageView: (view) => {
      set({ activeStageView: view });
      const activeId = get().activeSessionId;
      if (!activeId) return;
      if (view === "context") {
        void get().refreshInspectorData(activeId);
      } else if (view === "tree") {
        void get().loadSessionTree(activeId);
        void get().refreshSessionContext(activeId);
      }
    },

    jumpToChatItem: (itemId) => {
      set({ activeStageView: "chat", highlightedItemId: itemId });
      window.setTimeout(() => {
        if (get().highlightedItemId === itemId) {
          set({ highlightedItemId: null });
        }
      }, 3000);
    },

    jumpToTreeNode: (itemId) => {
      set({ activeStageView: "tree", focusedTreeItemId: itemId });
      const activeId = get().activeSessionId;
      if (activeId) {
        void get().loadSessionTree(activeId);
        void get().refreshSessionContext(activeId);
      }
    },

    jumpToInspectorStep: (globalStepIndex) => {
      set({ activeStageView: "context", focusedInspectorStep: globalStepIndex });
      const activeId = get().activeSessionId;
      if (activeId) {
        void get().refreshInspectorData(activeId);
      }
    },

    clearFocusedInspectorStep: () => set({ focusedInspectorStep: null }),

    openArtifactViewer: (sessionId, artifactId, title) =>
      set({ artifactViewer: { sessionId, artifactId, title } }),

    closeArtifactViewer: () => set({ artifactViewer: null }),

    readArtifactLines: (sessionId, artifactId, offset, limit) =>
      get().transport.readArtifactLines(sessionId, artifactId, offset, limit),

    setCommandPaletteOpen: (open) => set({ commandPaletteOpen: open }),
    setApprovalDrawerOpen: (open) => set({ approvalDrawerOpen: open }),
    openSettings: (tab) =>
      set((state) => ({
        settingsModalOpen: true,
        settingsTab: tab ?? state.settingsTab,
      })),
    setSettingsModalOpen: (open) => set({ settingsModalOpen: open }),
    setSettingsTab: (tab) => set({ settingsTab: tab }),

    showToast: (level, message) => {
      const id = ++toastSeq;
      set({ toast: { id, level, message } });
      window.setTimeout(() => {
        if (get().toast?.id === id) {
          set({ toast: null });
        }
      }, 5000);
    },

    clearToast: () => set({ toast: null }),

    _syncTray: () => {
      const { sessions, approvals, transport } = get();
      const activeRuns = Object.values(sessions).filter(
        (s) => s.status === "busy" || s.status === "requires_action" || s.status === "cancelling"
      ).length;
      const pendingApprovals = Object.keys(approvals).length;
      void transport.updateTraySummary(activeRuns, pendingApprovals);
    },

    _applyDeltaBatches: (batches) => {
      set((state) => {
        const nextSessionData = { ...state.sessionData };
        for (const batch of batches) {
          const view = nextSessionData[batch.sessionId];
          if (!view) continue;
          const idx = view.items.findIndex((it) => it.id === batch.itemId);
          let nextItems = view.items;
          if (idx >= 0 && (batch.textAppend || batch.reasoningAppend)) {
            nextItems = [...view.items];
            nextItems[idx] = applyDeltaToItem(nextItems[idx], batch);
          }
          let nextToolArgs = view.streamingToolArgs;
          if (batch.toolArgsAppend) {
            nextToolArgs = {
              ...view.streamingToolArgs,
              [batch.itemId]: (view.streamingToolArgs[batch.itemId] ?? "") + batch.toolArgsAppend,
            };
          }
          let nextToolOutput = view.streamingToolOutput;
          if (batch.toolOutputUpdates.length > 0) {
            nextToolOutput = {
              ...view.streamingToolOutput,
              [batch.itemId]: [
                ...(view.streamingToolOutput[batch.itemId] ?? []),
                ...batch.toolOutputUpdates,
              ],
            };
          }
          nextSessionData[batch.sessionId] = {
            ...view,
            items: nextItems,
            streamingToolArgs: nextToolArgs,
            streamingToolOutput: nextToolOutput,
          };
        }
        return { sessionData: nextSessionData };
      });
    },

    _handleServerEvent: (event) => {
      const sid = event.sessionId;
      const evSeq = parseSeq(event.eventSeq);
      const recSeq = parseSeq(event.recordSeq);

      // Handle resync signal immediately before dedup checks.
      if (event.type === "stream.resync_required") {
        void get().refreshSessions();
        if (get().activeSessionId === sid) {
          void get().resyncSession(sid);
        }
        return;
      }

      // Per-session `eventSeq` deduplication for live loaded frames.
      const prevView = get().sessionData[sid];
      if (
        prevView?.lastEventSeq !== null &&
        prevView?.lastEventSeq !== undefined &&
        evSeq !== null &&
        event.type !== "stream.connected" &&
        evSeq <= prevView.lastEventSeq
      ) {
        return;
      }

      if (event.type === "item.delta") {
        set((state) => ({
          sessionData: {
            ...state.sessionData,
            [sid]: {
              ...(state.sessionData[sid] ?? emptySessionView()),
              lastEventSeq: evSeq ?? state.sessionData[sid]?.lastEventSeq ?? null,
            },
          },
        }));
        getCoalescer(get).push(sid, event.itemId, event.delta);
        return;
      }

      // Flush pending deltas before committing authoritative item/run transitions.
      getCoalescer(get).flushNow();

      const isBackground = document.hidden || get().activeSessionId !== sid;

      switch (event.type) {
        case "stream.connected": {
          set((state) => {
            const nextSessions = { ...state.sessions, [event.session.id]: event.session };
            const nextApprovals = { ...state.approvals };
            for (const apr of event.pendingApprovals ?? []) {
              if (apr.status === "pending") {
                nextApprovals[apr.id] = apr;
              }
            }
            return {
              sessions: nextSessions,
              sessionOrder: sortSessionsByUpdated(nextSessions),
              approvals: nextApprovals,
              sessionData: {
                ...state.sessionData,
                [sid]: {
                  ...(state.sessionData[sid] ?? emptySessionView()),
                  lastEventSeq: evSeq,
                  lastRecordSeq: recSeq,
                },
              },
            };
          });
          get()._syncTray();
          break;
        }

        case "session.updated": {
          set((state) => {
            const nextSessions = { ...state.sessions, [event.session.id]: event.session };
            return {
              sessions: nextSessions,
              sessionOrder: sortSessionsByUpdated(nextSessions),
              sessionData: {
                ...state.sessionData,
                [sid]: {
                  ...(state.sessionData[sid] ?? emptySessionView()),
                  lastEventSeq: evSeq,
                  lastRecordSeq: recSeq,
                },
              },
            };
          });
          get()._syncTray();
          break;
        }

        case "session.closed": {
          set((state) => {
            const existing = state.sessions[sid];
            if (!existing) return state;
            const updated: Session = {
              ...existing,
              loaded: false,
              status: "closed",
              activeRunId: null,
            };
            const nextSessions = { ...state.sessions, [sid]: updated };
            return {
              sessions: nextSessions,
              sessionOrder: sortSessionsByUpdated(nextSessions),
              sessionData: {
                ...state.sessionData,
                [sid]: {
                  ...(state.sessionData[sid] ?? emptySessionView()),
                  lastEventSeq: null,
                },
              },
            };
          });
          get()._syncTray();
          break;
        }

        case "run.created":
        case "run.started":
        case "run.requires_action":
        case "run.completed": {
          const run = event.run;
          set((state) => {
            const existing = state.sessions[sid];
            const nextSessions = { ...state.sessions };
            if (existing) {
              const status =
                event.type === "run.requires_action"
                  ? "requires_action"
                  : event.type === "run.completed"
                  ? "idle"
                  : "busy";
              nextSessions[sid] = {
                ...existing,
                status,
                activeRunId: event.type === "run.completed" ? null : run.id,
              };
            }
            const view = state.sessionData[sid] ?? emptySessionView();
            const existingRunIdx = view.runs.findIndex((r) => r.id === run.id);
            const nextRuns =
              existingRunIdx >= 0
                ? view.runs.map((r, i) => (i === existingRunIdx ? run : r))
                : [run, ...view.runs];
            return {
              sessions: nextSessions,
              sessionOrder: sortSessionsByUpdated(nextSessions),
              sessionData: {
                ...state.sessionData,
                [sid]: {
                  ...view,
                  runs: nextRuns,
                  lastEventSeq: evSeq,
                  lastRecordSeq: recSeq,
                },
              },
            };
          });
          if (event.type === "run.completed") {
            const session = get().sessions[sid];
            const notifyComplete = get().prefs?.notifyOnRunComplete ?? true;
            if (isBackground && notifyComplete) {
              const title = session?.title || sid;
              void get().transport.notifyUser(
                `Run ${run.status}: ${title}`,
                run.outputText?.slice(0, 120) || `Session ${title} finished (${run.status}).`
              );
            }
            if (get().activeSessionId === sid) {
              void get().refreshInspectorData(sid);
            }
          }
          get()._syncTray();
          break;
        }

        case "step.completed": {
          const step = event.step;
          set((state) => {
            const view = state.sessionData[sid] ?? emptySessionView();
            const prevSteps = view.stepsByRun[step.runId] ?? [];
            const idx = prevSteps.findIndex((s) => s.stepIndex === step.stepIndex);
            const nextSteps =
              idx >= 0
                ? prevSteps.map((s, i) => (i === idx ? step : s))
                : [...prevSteps, step];
            return {
              sessionData: {
                ...state.sessionData,
                [sid]: {
                  ...view,
                  stepsByRun: { ...view.stepsByRun, [step.runId]: nextSteps },
                  lastEventSeq: evSeq,
                  lastRecordSeq: recSeq,
                },
              },
            };
          });
          void get().refreshSessionContext(sid);
          break;
        }

        case "context.pruned": {
          set((state) => ({
            sessionData: {
              ...state.sessionData,
              [sid]: {
                ...(state.sessionData[sid] ?? emptySessionView()),
                lastEventSeq: evSeq,
                lastRecordSeq: recSeq,
              },
            },
          }));
          void get().refreshSessionContext(sid);
          break;
        }

        case "item.started":
        case "item.completed": {
          const item = event.item;
          set((state) => {
            const view = state.sessionData[sid] ?? emptySessionView();
            const idx = view.items.findIndex((it) => it.id === item.id);
            const nextItems =
              idx >= 0
                ? view.items.map((it, i) => (i === idx ? item : it))
                : [...view.items, item];
            const nextToolArgs = { ...view.streamingToolArgs };
            const nextToolOutput = { ...view.streamingToolOutput };
            if (event.type === "item.completed") {
              delete nextToolArgs[item.id];
              delete nextToolOutput[item.id];
            }
            return {
              sessionData: {
                ...state.sessionData,
                [sid]: {
                  ...view,
                  items: nextItems,
                  streamingToolArgs: nextToolArgs,
                  streamingToolOutput: nextToolOutput,
                  lastEventSeq: evSeq,
                  lastRecordSeq: recSeq,
                },
              },
            };
          });
          if (event.type === "item.completed" && item.type === "compaction") {
            void get().refreshSessionContext(sid);
          }
          break;
        }

        case "approval.requested": {
          const apr = event.approval;
          set((state) => ({
            approvals: { ...state.approvals, [apr.id]: apr },
            sessionData: {
              ...state.sessionData,
              [sid]: {
                ...(state.sessionData[sid] ?? emptySessionView()),
                lastEventSeq: evSeq,
                lastRecordSeq: recSeq,
              },
            },
          }));
          const notifyApproval = get().prefs?.notifyOnApproval ?? true;
          if (isBackground && notifyApproval) {
            const session = get().sessions[sid];
            void get().transport.notifyUser(
              `Approval required (${apr.toolName})`,
              `${session?.title || sid}: ${apr.reason}`
            );
          }
          get()._syncTray();
          break;
        }

        case "approval.resolved": {
          const apr = event.approval;
          set((state) => {
            const nextApprovals = { ...state.approvals };
            delete nextApprovals[apr.id];
            return {
              approvals: nextApprovals,
              sessionData: {
                ...state.sessionData,
                [sid]: {
                  ...(state.sessionData[sid] ?? emptySessionView()),
                  lastEventSeq: evSeq,
                  lastRecordSeq: recSeq,
                },
              },
            };
          });
          get()._syncTray();
          break;
        }

        default: {
          set((state) => ({
            sessionData: {
              ...state.sessionData,
              [sid]: {
                ...(state.sessionData[sid] ?? emptySessionView()),
                lastEventSeq: evSeq,
                lastRecordSeq: recSeq,
              },
            },
          }));
        }
      }
    },
  };
});
