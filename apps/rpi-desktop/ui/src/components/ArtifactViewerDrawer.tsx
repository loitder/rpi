import {
  AlertCircle,
  Check,
  ChevronLeft,
  ChevronRight,
  Copy,
  FileText,
  Loader2,
  X,
} from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import type { ArtifactLinesPage } from "../protocol/types";
import { parseIpcError } from "../protocol/types";
import { useDesktopStore } from "../store";

const PAGE_LIMIT = 200;

export function ArtifactViewerDrawer() {
  const artifactViewer = useDesktopStore((s) => s.artifactViewer);
  const closeArtifactViewer = useDesktopStore((s) => s.closeArtifactViewer);
  const readArtifactLines = useDesktopStore((s) => s.readArtifactLines);

  const [offset, setOffset] = useState(1);
  const [page, setPage] = useState<ArtifactLinesPage | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  const loadPage = useCallback(
    async (sessionId: string, artifactId: string, startOffset: number) => {
      setLoading(true);
      setError(null);
      try {
        const res = await readArtifactLines(sessionId, artifactId, startOffset, PAGE_LIMIT);
        setPage(res);
        setOffset(res.offset);
      } catch (err) {
        setError(parseIpcError(err).message);
      } finally {
        setLoading(false);
      }
    },
    [readArtifactLines]
  );

  useEffect(() => {
    if (!artifactViewer) {
      setPage(null);
      setError(null);
      setOffset(1);
      return;
    }
    void loadPage(artifactViewer.sessionId, artifactViewer.artifactId, 1);
  }, [artifactViewer, loadPage]);

  useEffect(() => {
    if (!artifactViewer) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        closeArtifactViewer();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [artifactViewer, closeArtifactViewer]);

  if (!artifactViewer) return null;

  const handleCopy = async () => {
    if (!page) return;
    try {
      await navigator.clipboard.writeText(page.lines.join("\n"));
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1500);
    } catch {
      // Ignore clipboard failures.
    }
  };

  const endLine = page ? page.offset + Math.max(0, page.lines.length - 1) : offset;

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-end bg-black/40 backdrop-blur-[2px]"
      onClick={closeArtifactViewer}
    >
      <div
        className="flex h-full w-full max-w-3xl flex-col border-l border-[var(--border-default)] bg-[var(--bg-surface)]"
        style={{ boxShadow: "var(--shadow-modal)" }}
        onClick={(e) => e.stopPropagation()}
      >
        {/* Header */}
        <div className="flex items-center justify-between gap-3 border-b border-[var(--border-subtle)] px-5 py-3.5">
          <div className="min-w-0">
            <div className="flex items-center gap-2">
              <FileText className="h-4 w-4 shrink-0 text-[var(--accent)]" />
              <span className="truncate font-mono text-xs font-semibold text-[var(--text-primary)]">
                artifact://{artifactViewer.artifactId}
              </span>
              {page?.mediaType ? (
                <span className="rounded bg-[var(--bg-surface-subtle)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--text-muted)]">
                  {page.mediaType}
                </span>
              ) : null}
            </div>
            {artifactViewer.title ? (
              <p className="mt-0.5 truncate text-[11px] text-[var(--text-secondary)]">
                {artifactViewer.title}
              </p>
            ) : null}
          </div>

          <div className="flex items-center gap-1.5">
            {page ? (
              <button
                type="button"
                onClick={() => void handleCopy()}
                className="inline-flex items-center gap-1 rounded-lg border border-[var(--border-default)] bg-[var(--bg-surface-subtle)] px-2.5 py-1 text-[11px] font-medium text-[var(--text-secondary)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
              >
                {copied ? (
                  <Check className="h-3 w-3 text-[var(--success-text)]" />
                ) : (
                  <Copy className="h-3 w-3" />
                )}
                {copied ? "已复制本页" : "复制本页"}
              </button>
            ) : null}
            <button
              type="button"
              onClick={closeArtifactViewer}
              title="关闭 (Esc)"
              className="rounded-lg p-1.5 text-[var(--text-muted)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
            >
              <X className="h-4 w-4" />
            </button>
          </div>
        </div>

        {/* Body */}
        <div className="min-h-0 flex-1 overflow-auto bg-[var(--bg-code)] p-4">
          {loading ? (
            <div className="flex h-full items-center justify-center gap-2 text-xs text-[var(--text-secondary)]">
              <Loader2 className="h-4 w-4 animate-spin text-[var(--accent)]" />
              <span>正在从 ArtifactStore 分页加载...</span>
            </div>
          ) : error ? (
            <div
              className="flex items-start gap-2 rounded-xl border p-3.5 text-xs"
              style={{
                borderColor: "var(--danger-border)",
                backgroundColor: "var(--danger-bg)",
                color: "var(--danger-text)",
              }}
            >
              <AlertCircle className="mt-0.5 h-4 w-4 shrink-0" />
              <span>{error}</span>
            </div>
          ) : page && page.lines.length > 0 ? (
            <div className="font-mono text-[11.5px] leading-relaxed">
              {page.lines.map((line, i) => (
                <div
                  key={`${page.offset + i}`}
                  className="flex gap-3 hover:bg-[var(--bg-surface-hover)]/40"
                >
                  <span className="w-12 shrink-0 select-none text-right text-[10.5px] text-[var(--text-muted)] tabular-nums">
                    {page.offset + i}
                  </span>
                  <span className="min-w-0 flex-1 whitespace-pre-wrap break-all text-[var(--text-primary)]">
                    {line}
                  </span>
                </div>
              ))}
            </div>
          ) : (
            <div className="flex h-full items-center justify-center text-xs text-[var(--text-muted)]">
              此 Artifact 为空或无可读文本行。
            </div>
          )}
        </div>

        {/* Pagination Footer */}
        <div className="flex items-center justify-between border-t border-[var(--border-subtle)] bg-[var(--bg-surface)] px-5 py-2.5 text-xs">
          <span className="font-mono text-[11px] text-[var(--text-secondary)] tabular-nums">
            {page
              ? `第 ${page.offset} – ${endLine} 行 · 共 ${page.totalLines.toLocaleString()} 行`
              : "—"}
          </span>

          <div className="flex items-center gap-1.5">
            <button
              type="button"
              disabled={loading || offset <= 1}
              onClick={() =>
                void loadPage(
                  artifactViewer.sessionId,
                  artifactViewer.artifactId,
                  Math.max(1, offset - PAGE_LIMIT)
                )
              }
              className="inline-flex items-center gap-1 rounded-lg border border-[var(--border-default)] bg-[var(--bg-surface-subtle)] px-2.5 py-1 text-[11px] font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-surface-hover)] disabled:opacity-40"
            >
              <ChevronLeft className="h-3.5 w-3.5" />
              上一页
            </button>
            <button
              type="button"
              disabled={loading || !page?.hasMore}
              onClick={() =>
                void loadPage(
                  artifactViewer.sessionId,
                  artifactViewer.artifactId,
                  offset + PAGE_LIMIT
                )
              }
              className="inline-flex items-center gap-1 rounded-lg border border-[var(--border-default)] bg-[var(--bg-surface-subtle)] px-2.5 py-1 text-[11px] font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-surface-hover)] disabled:opacity-40"
            >
              下一页
              <ChevronRight className="h-3.5 w-3.5" />
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
