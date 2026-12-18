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
import { useMemo, useRef, useState, type ClipboardEvent, type DragEvent, type KeyboardEvent } from "react";
import type {
  ContentPart,
  ModelInfo,
  PermissionModeDto,
  ReasoningEffort,
  ResourceEntry,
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

  const isRunning =
    session.status === "busy" ||
    session.status === "requires_action" ||
    session.status === "cancelling";

  const activeModel = useMemo(
    () => models.find((m) => m.id === session.model.id) ?? null,
    [models, session.model.id]
  );

  // `/` Skill autocomplete when input starts with `/` and has no newline yet.
  const skillQuery = useMemo(() => {
    if (!text.startsWith("/") || text.includes("\n")) return null;
    const afterSlash = text.slice(1);
    const spaceIdx = afterSlash.indexOf(" ");
    if (spaceIdx !== -1) return null; // Already typing arguments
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

    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      void handleSubmit(isRunning ? "steer" : "prompt");
    }
  };

  const mode: PermissionModeDto = permissions?.mode ?? "auto";
  const sandboxWarning =
    permissions !== null && mode !== "full_access" && !permissions.sandboxActive;
  const allowFullAccess = permissions?.allowFullAccess ?? true;

  // Exception-First styling: quiet in default sandboxed `auto`, clear blue in `read_only`,
  // vivid amber/red warning in `full_access` or when OS sandbox is inactive.
  const permSelectStyle =
    mode === "full_access" || sandboxWarning
      ? "border-amber-500/50 bg-amber-500/15 text-amber-200"
      : mode === "read_only"
      ? "border-sky-500/40 bg-sky-500/15 text-sky-200"
      : "border-zinc-800 bg-transparent text-zinc-400 hover:border-zinc-700 hover:text-zinc-200";

  return (
    <div
      onDragOver={(e) => {
        e.preventDefault();
        setDragging(true);
      }}
      onDragLeave={() => setDragging(false)}
      onDrop={handleDrop}
      className="border-t border-zinc-800/80 bg-zinc-950/90 px-6 pt-3 pb-4"
    >
      <div
        className={`relative mx-auto max-w-3xl rounded-2xl border transition-colors ${
          dragging
            ? "border-sky-400 bg-sky-950/20"
            : lockedReadOnly
            ? "border-zinc-800/60 bg-zinc-900/40 opacity-75"
            : "border-zinc-800 bg-zinc-900/75 focus-within:border-zinc-700"
        }`}
      >
        {/* `/` Skill Autocomplete Popover */}
        {matchingSkills.length > 0 ? (
          <div className="absolute right-0 bottom-full left-0 z-20 mb-2 overflow-hidden rounded-xl border border-zinc-800 bg-zinc-900 shadow-xl">
            <div className="border-b border-zinc-800 px-3 py-1.5 text-[10.5px] font-medium uppercase tracking-wider text-zinc-500">
              Skills (Tab / Enter to insert)
            </div>
            {matchingSkills.map((skill, idx) => (
              <button
                key={skill.name}
                type="button"
                onClick={() => {
                  setText(`/${skill.name} `);
                  setSelectedSkillIdx(0);
                }}
                className={`flex w-full items-center gap-2.5 px-3 py-2 text-left text-xs ${
                  idx === selectedSkillIdx
                    ? "bg-zinc-800 text-zinc-100"
                    : "text-zinc-300 hover:bg-zinc-800/50"
                }`}
              >
                <Sparkles className="h-3.5 w-3.5 shrink-0 text-sky-400" />
                <span className="font-mono font-medium">/{skill.name}</span>
                {skill.description ? (
                  <span className="truncate text-zinc-400">{skill.description}</span>
                ) : null}
              </button>
            ))}
          </div>
        ) : null}

        {/* Attached Image Thumbnails */}
        {images.length > 0 ? (
          <div className="flex flex-wrap gap-2 px-3 pt-3">
            {images.map((img) => (
              <div
                key={img.id}
                className="group relative overflow-hidden rounded-lg border border-zinc-700 bg-zinc-950"
              >
                <img
                  src={img.previewUrl}
                  alt={img.name}
                  className="h-16 w-16 object-cover"
                />
                <button
                  type="button"
                  onClick={() => setImages((prev) => prev.filter((x) => x.id !== img.id))}
                  className="absolute top-0.5 right-0.5 rounded-full bg-zinc-950/85 p-0.5 text-zinc-300 hover:text-white"
                >
                  <X className="h-3 w-3" />
                </button>
              </div>
            ))}
          </div>
        ) : null}

        {/* Textarea */}
        <textarea
          value={text}
          disabled={lockedReadOnly}
          onChange={(e) => {
            setText(e.target.value);
            setSelectedSkillIdx(0);
          }}
          onPaste={handlePaste}
          onKeyDown={handleKeyDown}
          rows={2}
          placeholder={
            lockedReadOnly
              ? "Session is locked read-only by another process."
              : isRunning
              ? "Send a steer message at the next step boundary, or queue a follow-up..."
              : "Ask anything... (Enter to send · Shift+Enter newline · / for skills · paste image)"
          }
          className="w-full resize-none bg-transparent px-4 pt-3 pb-2 text-sm text-zinc-100 placeholder-zinc-500 focus:outline-none disabled:cursor-not-allowed"
        />

        {/* Exception-First Footer Bar */}
        <div className="flex flex-wrap items-center justify-between gap-2 border-t border-zinc-800/60 px-3 py-2 text-xs">
          <div className="flex flex-wrap items-center gap-2">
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
              className="rounded-lg p-1.5 text-zinc-400 transition hover:bg-zinc-800 hover:text-zinc-200 disabled:opacity-40"
            >
              <ImagePlus className="h-3.5 w-3.5" />
            </button>

            {/* Model Picker (idle-only PATCH) */}
            <select
              value={session.model.id}
              disabled={isRunning || lockedReadOnly || models.length === 0}
              onChange={(e) =>
                void updateSessionModel(session.id, e.target.value, reasoning || undefined)
              }
              title={isRunning ? "Model can be switched while session is idle" : "Session model"}
              className="max-w-[200px] truncate rounded-lg border border-zinc-800 bg-zinc-950/70 px-2 py-1 font-mono text-[11.5px] text-zinc-300 focus:border-zinc-700 focus:outline-none disabled:opacity-50"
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
                className="rounded-lg border border-zinc-800 bg-zinc-950/70 px-2 py-1 text-[11.5px] text-zinc-400 focus:border-zinc-700 focus:outline-none disabled:opacity-50"
              >
                <option value="">reasoning: default</option>
                <option value="low">low</option>
                <option value="medium">medium</option>
                <option value="high">high</option>
              </select>
            ) : null}

            {/* 3-Tier Permission Switcher (Exception-First) */}
            <div className="inline-flex items-center gap-1">
              <div className={`inline-flex items-center gap-1 rounded-lg border px-2 py-1 ${permSelectStyle}`}>
                {mode === "full_access" || sandboxWarning ? (
                  <ShieldAlert className="h-3.5 w-3.5 shrink-0" />
                ) : mode === "read_only" ? (
                  <Shield className="h-3.5 w-3.5 shrink-0" />
                ) : (
                  <ShieldCheck className="h-3.5 w-3.5 shrink-0 opacity-70" />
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
                  <option value="read_only" className="bg-zinc-900 text-zinc-100">
                    Read-only
                  </option>
                  <option value="auto" className="bg-zinc-900 text-zinc-100">
                    Auto
                  </option>
                  {allowFullAccess ? (
                    <option value="full_access" className="bg-zinc-900 text-amber-300">
                      Full Access
                    </option>
                  ) : null}
                </select>
              </div>
              {sandboxWarning ? (
                <span
                  title={permissions?.sandboxUnavailableReason ?? "OS sandbox is not active"}
                  className="inline-flex items-center gap-1 rounded-md border border-amber-500/40 bg-amber-500/15 px-1.5 py-0.5 text-[10.5px] font-medium text-amber-200"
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
                  className="inline-flex items-center gap-1 rounded-lg border border-zinc-700 bg-zinc-800 px-2.5 py-1.5 text-xs font-medium text-zinc-200 transition hover:bg-zinc-700 disabled:opacity-40"
                >
                  <ListPlus className="h-3.5 w-3.5" />
                  Follow-up
                </button>
                <button
                  type="button"
                  disabled={!text.trim() && images.length === 0}
                  onClick={() => void handleSubmit("steer")}
                  title="Inject steering input at the next step boundary"
                  className="inline-flex items-center gap-1 rounded-lg bg-sky-600 px-2.5 py-1.5 text-xs font-medium text-white transition hover:bg-sky-500 disabled:opacity-40"
                >
                  <CornerDownLeft className="h-3.5 w-3.5" />
                  Steer
                </button>
                <button
                  type="button"
                  onClick={() => void cancelActiveRun(session.id)}
                  className="inline-flex items-center gap-1 rounded-lg border border-rose-500/40 bg-rose-500/15 px-2.5 py-1.5 text-xs font-medium text-rose-200 transition hover:bg-rose-500/25"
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
                className="inline-flex items-center gap-1.5 rounded-lg bg-zinc-100 px-3 py-1.5 text-xs font-semibold text-zinc-950 transition hover:bg-white disabled:bg-zinc-800 disabled:text-zinc-500"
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
