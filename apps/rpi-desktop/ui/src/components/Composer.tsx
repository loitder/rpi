import {
  AlertTriangle,
  CornerDownLeft,
  ImagePlus,
  ListPlus,
  Send,
  Shield,
  ShieldAlert,
  ShieldCheck,
  Sparkles,
  Square,
  X,
} from "lucide-react";
import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type ClipboardEvent,
  type DragEvent,
  type KeyboardEvent,
} from "react";
import type {
  ContentPart,
  ModelInfo,
  PermissionModeDto,
  ReasoningEffort,
  ResourceEntry,
  SendShortcut,
  Session,
  SessionPermissionsView,
} from "../protocol/types";
import { useDesktopStore } from "../store";

interface ComposerProps {
  session: Session;
  models: ModelInfo[];
  permissions: SessionPermissionsView | null;
  skills: ResourceEntry[];
  lockedReadOnly: boolean;
  contentWidthClass: string;
  sendShortcut: SendShortcut;
}

interface AttachedImage {
  id: string;
  mediaType: string;
  data: string;
  previewUrl: string;
  name: string;
}

function fileToAttachedImage(file: File): Promise<AttachedImage | null> {
  if (!file.type.startsWith("image/")) return Promise.resolve(null);
  return new Promise((resolve) => {
    const reader = new FileReader();
    reader.onload = () => {
      const result = typeof reader.result === "string" ? reader.result : "";
      const comma = result.indexOf(",");
      if (comma === -1) {
        resolve(null);
        return;
      }
      const data = result.slice(comma + 1);
      resolve({
        id: `${Date.now()}-${Math.random().toString(36).slice(2)}`,
        mediaType: file.type || "image/png",
        data,
        previewUrl: result,
        name: file.name || "pasted-image.png",
      });
    };
    reader.onerror = () => resolve(null);
    reader.readAsDataURL(file);
  });
}

export function Composer({
  session,
  models,
  permissions,
  skills,
  lockedReadOnly,
  contentWidthClass,
  sendShortcut,
}: ComposerProps) {
  const sendInput = useDesktopStore((s) => s.sendInput);
  const expandAndRunSkill = useDesktopStore((s) => s.expandAndRunSkill);
  const cancelActiveRun = useDesktopStore((s) => s.cancelActiveRun);
  const updateSessionModel = useDesktopStore((s) => s.updateSessionModel);
  const updateSessionPermissions = useDesktopStore((s) => s.updateSessionPermissions);
  const showToast = useDesktopStore((s) => s.showToast);

  const [text, setText] = useState("");
  const [images, setImages] = useState<AttachedImage[]>([]);
  const [reasoning, setReasoning] = useState<ReasoningEffort | "">("");
  const [dragging, setDragging] = useState(false);
  const [selectedSkillIdx, setSelectedSkillIdx] = useState(0);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);

  const isRunning =
    session.status === "busy" ||
    session.status === "requires_action" ||
    session.status === "cancelling";

  // Auto-grow textarea height smoothly up to 220px.
  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(220, Math.max(48, el.scrollHeight))}px`;
  }, [text]);

  const activeModel = useMemo(
    () => models.find((m) => m.id === session.model.id) ?? null,
    [models, session.model.id]
  );

  // `/` Skill autocomplete when input starts with `/` and has no newline yet.
  const skillQuery = useMemo(() => {
    if (!text.startsWith("/") || text.includes("\n")) return null;
    const afterSlash = text.slice(1);
    const spaceIdx = afterSlash.indexOf(" ");
    if (spaceIdx !== -1) return null;
    return afterSlash.toLowerCase();
  }, [text]);

  const matchingSkills = useMemo(() => {
    if (skillQuery === null) return [];
    return skills
      .filter((s) => s.name.toLowerCase().includes(skillQuery))
      .slice(0, 6);
  }, [skills, skillQuery]);

  const appendImageFiles = async (files: FileList | File[]) => {
    const list = Array.from(files);
    const loaded = await Promise.all(list.map(fileToAttachedImage));
    const valid = loaded.filter((x): x is AttachedImage => x !== null);
    if (valid.length === 0) return;
    if (activeModel && !activeModel.capabilities.imageInput) {
      showToast(
        "warning",
        `Model "${activeModel.id}" does not advertise image_input capability.`
      );
    }
    setImages((prev) => [...prev, ...valid]);
  };

  const handlePaste = (e: ClipboardEvent<HTMLTextAreaElement>) => {
    const items = e.clipboardData?.files;
    if (items && items.length > 0) {
      const imageFiles = Array.from(items).filter((f) => f.type.startsWith("image/"));
      if (imageFiles.length > 0) {
        e.preventDefault();
        void appendImageFiles(imageFiles);
      }
    }
  };

  const handleDrop = (e: DragEvent<HTMLDivElement>) => {
    e.preventDefault();
    setDragging(false);
    if (e.dataTransfer?.files?.length) {
      void appendImageFiles(e.dataTransfer.files);
    }
  };

  const buildParts = (): ContentPart[] => {
    const parts: ContentPart[] = [];
    if (text.trim()) {
      parts.push({ type: "text", text: text.trim() });
    }
    for (const img of images) {
      parts.push({
        type: "image",
        data: img.data,
        mediaType: img.mediaType,
      });
    }
    return parts;
  };

  const handleSubmit = async (delivery: "prompt" | "steer" | "follow_up") => {
    if (lockedReadOnly) return;
    const trimmed = text.trim();

    // Handle `/skillName [args]` expansion via server authoritative endpoint.
    if (trimmed.startsWith("/") && images.length === 0) {
      const rest = trimmed.slice(1);
      const firstSpace = rest.search(/\s/);
      const name = firstSpace === -1 ? rest : rest.slice(0, firstSpace);
      const args = firstSpace === -1 ? "" : rest.slice(firstSpace + 1).trim();
      const matched = skills.find((s) => s.name === name);
      if (matched) {
        setText("");
        await expandAndRunSkill(session.id, matched.name, args);
        return;
      }
    }

    const parts = buildParts();
    if (parts.length === 0) return;
    setText("");
    setImages([]);
    await sendInput(session.id, parts, isRunning ? delivery : "prompt");
  };

  const handleKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (matchingSkills.length > 0) {
      if (e.key === "ArrowDown") {
        e.preventDefault();
        setSelectedSkillIdx((i) => (i + 1) % matchingSkills.length);
        return;
      }
      if (e.key === "ArrowUp") {
        e.preventDefault();
        setSelectedSkillIdx((i) => (i - 1 + matchingSkills.length) % matchingSkills.length);
        return;
      }
      if (e.key === "Tab" || (e.key === "Enter" && !e.shiftKey)) {
        e.preventDefault();
        const chosen = matchingSkills[selectedSkillIdx] ?? matchingSkills[0];
        if (chosen) {
          setText(`/${chosen.name} `);
          setSelectedSkillIdx(0);
        }
        return;
      }
    }

    if (sendShortcut === "mod_enter") {
      if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
        e.preventDefault();
        void handleSubmit(isRunning ? "steer" : "prompt");
      }
    } else if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
      e.preventDefault();
      void handleSubmit(isRunning ? "steer" : "prompt");
    }
  };

  const mode: PermissionModeDto = permissions?.mode ?? "auto";
  const sandboxWarning =
    permissions !== null && mode !== "full_access" && !permissions.sandboxActive;
  const allowFullAccess = permissions?.allowFullAccess ?? true;

  const permBoxStyle =
    mode === "full_access" || sandboxWarning
      ? {
          borderColor: "var(--warning-border)",
          backgroundColor: "var(--warning-bg)",
          color: "var(--warning-text)",
        }
      : mode === "read_only"
      ? {
          borderColor: "var(--accent-border)",
          backgroundColor: "var(--accent-soft)",
          color: "var(--accent-text)",
        }
      : {
          borderColor: "var(--border-subtle)",
          backgroundColor: "transparent",
          color: "var(--text-secondary)",
        };

  const sendHint =
    sendShortcut === "mod_enter" ? "⌘↵ to send · Enter newline" : "Enter to send · ⇧↵ newline";

  return (
    <div
      onDragOver={(e) => {
        e.preventDefault();
        setDragging(true);
      }}
      onDragLeave={() => setDragging(false)}
      onDrop={handleDrop}
      className="bg-[var(--bg-canvas)] px-6 pt-2 pb-5"
    >
      <div
        className={`relative mx-auto ${contentWidthClass} rounded-2xl border transition-all ${
          dragging
            ? "border-[var(--accent)] ring-2 ring-[var(--accent-soft)]"
            : lockedReadOnly
            ? "border-[var(--border-subtle)] opacity-75"
            : "border-[var(--border-default)] focus-within:border-[var(--accent-border)] focus-within:ring-2 focus-within:ring-[var(--accent-soft)]"
        }`}
        style={{
          backgroundColor: dragging ? "var(--accent-soft)" : "var(--bg-surface)",
          boxShadow: "var(--shadow-composer)",
        }}
      >
        {/* `/` Skill Autocomplete Popover */}
        {matchingSkills.length > 0 ? (
          <div
            className="absolute right-0 bottom-full left-0 z-20 mb-2 overflow-hidden rounded-2xl border border-[var(--border-default)] bg-[var(--bg-surface)]"
            style={{ boxShadow: "var(--shadow-modal)" }}
          >
            <div className="border-b border-[var(--border-subtle)] px-3.5 py-1.5 text-[10.5px] font-medium uppercase tracking-wider text-[var(--text-muted)]">
              Skills (Tab / Enter to insert)
            </div>
            <div className="p-1">
              {matchingSkills.map((skill, idx) => (
                <button
                  key={skill.name}
                  type="button"
                  onClick={() => {
                    setText(`/${skill.name} `);
                    setSelectedSkillIdx(0);
                  }}
                  className={`flex w-full items-center gap-2.5 rounded-xl px-3 py-2 text-left text-xs transition ${
                    idx === selectedSkillIdx
                      ? "bg-[var(--bg-surface-hover)] text-[var(--text-primary)]"
                      : "text-[var(--text-secondary)] hover:bg-[var(--bg-surface-subtle)]"
                  }`}
                >
                  <Sparkles className="h-3.5 w-3.5 shrink-0 text-[var(--accent)]" />
                  <span className="font-mono font-medium text-[var(--text-primary)]">
                    /{skill.name}
                  </span>
                  {skill.description ? (
                    <span className="truncate text-[var(--text-muted)]">{skill.description}</span>
                  ) : null}
                </button>
              ))}
            </div>
          </div>
        ) : null}

        {/* Attached Image Thumbnails */}
        {images.length > 0 ? (
          <div className="flex flex-wrap gap-2 px-3.5 pt-3">
            {images.map((img) => (
              <div
                key={img.id}
                className="group relative overflow-hidden rounded-xl border border-[var(--border-default)] bg-[var(--bg-surface-subtle)]"
              >
                <img
                  src={img.previewUrl}
                  alt={img.name}
                  className="h-16 w-16 object-cover"
                />
                <button
                  type="button"
                  onClick={() => setImages((prev) => prev.filter((x) => x.id !== img.id))}
                  className="absolute top-1 right-1 rounded-full bg-[var(--btn-primary-bg)]/85 p-0.5 text-[var(--btn-primary-text)] transition hover:scale-105"
                >
                  <X className="h-3 w-3" />
                </button>
              </div>
            ))}
          </div>
        ) : null}

        {/* Auto-Growing Textarea */}
        <textarea
          ref={textareaRef}
          value={text}
          disabled={lockedReadOnly}
          onChange={(e) => {
            setText(e.target.value);
            setSelectedSkillIdx(0);
          }}
          onPaste={handlePaste}
          onKeyDown={handleKeyDown}
          rows={1}
          placeholder={
            lockedReadOnly
              ? "Session is locked read-only by another process."
              : isRunning
              ? "Send a steer message at the next step boundary, or queue a follow-up..."
              : `Ask anything... (${sendHint} · / for skills · paste image)`
          }
          className="w-full resize-none bg-transparent px-4 pt-3.5 pb-2 text-[14px] leading-relaxed text-[var(--text-primary)] placeholder-[var(--text-muted)] focus:outline-none disabled:cursor-not-allowed"
        />

        {/* Exception-First Footer Bar */}
        <div className="flex flex-wrap items-center justify-between gap-2 border-t border-[var(--border-subtle)] px-3 py-2 text-xs">
          <div className="flex flex-wrap items-center gap-1.5">
            {/* Image Picker */}
            <input
              ref={fileInputRef}
              type="file"
              accept="image/*"
              multiple
              className="hidden"
              onChange={(e) => {
                if (e.target.files) void appendImageFiles(e.target.files);
                e.target.value = "";
              }}
            />
            <button
              type="button"
              disabled={lockedReadOnly}
              onClick={() => fileInputRef.current?.click()}
              title={
                activeModel && !activeModel.capabilities.imageInput
                  ? "Attach image (current model does not advertise image_input)"
                  : "Attach image (or paste/drop)"
              }
              className="rounded-lg p-1.5 text-[var(--text-muted)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)] disabled:opacity-40"
            >
              <ImagePlus className="h-4 w-4" />
            </button>

            {/* Model Picker (idle-only PATCH) */}
            <select
              value={session.model.id}
              disabled={isRunning || lockedReadOnly || models.length === 0}
              onChange={(e) =>
                void updateSessionModel(session.id, e.target.value, reasoning || undefined)
              }
              title={isRunning ? "Model can be switched while session is idle" : "Session model"}
              className="max-w-[210px] truncate rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] px-2.5 py-1 font-mono text-[11.5px] text-[var(--text-secondary)] transition hover:border-[var(--border-default)] hover:text-[var(--text-primary)] focus:border-[var(--accent)] focus:outline-none disabled:opacity-50"
            >
              {!models.some((m) => m.id === session.model.id) ? (
                <option value={session.model.id}>{session.model.id}</option>
              ) : null}
              {models.map((m) => (
                <option key={m.id} value={m.id}>
                  {m.id}
                </option>
              ))}
            </select>

            {/* Reasoning Effort */}
            {activeModel?.capabilities.reasoning ? (
              <select
                value={reasoning}
                disabled={isRunning || lockedReadOnly}
                onChange={(e) => {
                  const next = e.target.value as ReasoningEffort | "";
                  setReasoning(next);
                  if (next) {
                    void updateSessionModel(session.id, undefined, next);
                  }
                }}
                title="Reasoning effort"
                className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] px-2 py-1 text-[11.5px] text-[var(--text-secondary)] transition hover:border-[var(--border-default)] hover:text-[var(--text-primary)] focus:border-[var(--accent)] focus:outline-none disabled:opacity-50"
              >
                <option value="">reasoning: default</option>
                <option value="low">low</option>
                <option value="medium">medium</option>
                <option value="high">high</option>
              </select>
            ) : null}

            {/* 3-Tier Permission Switcher (Exception-First) */}
            <div className="inline-flex items-center gap-1">
              <div
                className="inline-flex items-center gap-1 rounded-lg border px-2 py-1 transition"
                style={permBoxStyle}
              >
                {mode === "full_access" || sandboxWarning ? (
                  <ShieldAlert className="h-3.5 w-3.5 shrink-0" />
                ) : mode === "read_only" ? (
                  <Shield className="h-3.5 w-3.5 shrink-0" />
                ) : (
                  <ShieldCheck className="h-3.5 w-3.5 shrink-0 opacity-75" />
                )}
                <select
                  value={mode}
                  disabled={lockedReadOnly}
                  onChange={(e) =>
                    void updateSessionPermissions(session.id, {
                      mode: e.target.value as PermissionModeDto,
                    })
                  }
                  title="Permission mode (Shift+Tab toggles Auto ↔ Read-only)"
                  className="bg-transparent text-[11.5px] font-medium focus:outline-none"
                >
                  <option value="read_only">Read-only</option>
                  <option value="auto">Auto</option>
                  {allowFullAccess ? <option value="full_access">Full Access</option> : null}
                </select>
              </div>
              {sandboxWarning ? (
                <span
                  title={permissions?.sandboxUnavailableReason ?? "OS sandbox is not active"}
                  className="inline-flex items-center gap-1 rounded-lg border px-1.5 py-0.5 text-[10.5px] font-medium"
                  style={{
                    borderColor: "var(--warning-border)",
                    backgroundColor: "var(--warning-bg)",
                    color: "var(--warning-text)",
                  }}
                >
                  <AlertTriangle className="h-3 w-3" />
                  No sandbox
                </span>
              ) : null}
            </div>
          </div>

          {/* Submit / Running Controls */}
          <div className="flex items-center gap-1.5">
            {isRunning ? (
              <>
                <button
                  type="button"
                  disabled={!text.trim() && images.length === 0}
                  onClick={() => void handleSubmit("follow_up")}
                  title="Queue as follow-up after current run finishes"
                  className="inline-flex items-center gap-1 rounded-xl border border-[var(--border-default)] bg-[var(--bg-surface-subtle)] px-2.5 py-1.5 text-xs font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-surface-hover)] disabled:opacity-40"
                >
                  <ListPlus className="h-3.5 w-3.5" />
                  Follow-up
                </button>
                <button
                  type="button"
                  disabled={!text.trim() && images.length === 0}
                  onClick={() => void handleSubmit("steer")}
                  title="Inject steering input at the next step boundary"
                  className="inline-flex items-center gap-1 rounded-xl bg-[var(--accent)] px-2.5 py-1.5 text-xs font-medium text-[var(--accent-fg)] transition hover:bg-[var(--accent-hover)] disabled:opacity-40"
                >
                  <CornerDownLeft className="h-3.5 w-3.5" />
                  Steer
                </button>
                <button
                  type="button"
                  onClick={() => void cancelActiveRun(session.id)}
                  className="inline-flex items-center gap-1 rounded-xl border px-2.5 py-1.5 text-xs font-medium transition hover:brightness-95"
                  style={{
                    borderColor: "var(--danger-border)",
                    backgroundColor: "var(--danger-bg)",
                    color: "var(--danger-text)",
                  }}
                >
                  <Square className="h-3 w-3 fill-current" />
                  Cancel
                </button>
              </>
            ) : (
              <button
                type="button"
                disabled={lockedReadOnly || (!text.trim() && images.length === 0)}
                onClick={() => void handleSubmit("prompt")}
                className="inline-flex items-center gap-1.5 rounded-xl bg-[var(--btn-primary-bg)] px-3.5 py-1.5 text-xs font-semibold text-[var(--btn-primary-text)] transition hover:bg-[var(--btn-primary-hover)] disabled:cursor-not-allowed disabled:opacity-35"
              >
                <Send className="h-3.5 w-3.5" />
                Send
              </button>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
