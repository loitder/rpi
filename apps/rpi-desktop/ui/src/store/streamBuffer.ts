import type { ItemDelta } from "../protocol/types";

export interface BufferedDeltaBatch {
  sessionId: string;
  itemId: string;
  textAppend: string;
  reasoningAppend: string;
  toolArgsAppend: string;
  toolOutputUpdates: unknown[];
}

/**
 * 30ms requestAnimationFrame coalescing buffer for high-frequency `item.delta` frames.
 *
 * Merges burst token deltas per `(sessionId, itemId)` before committing to Zustand so streaming
 * stays smooth at 60fps even across multiple concurrent sessions.
 */
export class DeltaCoalescer {
  private pending = new Map<string, BufferedDeltaBatch>();
  private timerId: number | null = null;
  private rafId: number | null = null;
  private readonly flushIntervalMs: number;
  private readonly onFlush: (batches: BufferedDeltaBatch[]) => void;

  constructor(onFlush: (batches: BufferedDeltaBatch[]) => void, flushIntervalMs = 30) {
    this.onFlush = onFlush;
    this.flushIntervalMs = flushIntervalMs;
  }

  push(sessionId: string, itemId: string, delta: ItemDelta): void {
    const key = `${sessionId}::${itemId}`;
    let entry = this.pending.get(key);
    if (!entry) {
      entry = {
        sessionId,
        itemId,
        textAppend: "",
        reasoningAppend: "",
        toolArgsAppend: "",
        toolOutputUpdates: [],
      };
      this.pending.set(key, entry);
    }

    if (delta.type === "text_delta") {
      entry.textAppend += delta.text;
    } else if (delta.type === "reasoning_delta") {
      entry.reasoningAppend += delta.text;
    } else if (delta.type === "tool_arguments_delta") {
      entry.toolArgsAppend += delta.text;
    } else if (delta.type === "tool_output_delta") {
      entry.toolOutputUpdates.push(delta.update);
    }

    this.schedule();
  }

  flushNow(): void {
    if (this.timerId !== null) {
      window.clearTimeout(this.timerId);
      this.timerId = null;
    }
    if (this.rafId !== null) {
      window.cancelAnimationFrame(this.rafId);
      this.rafId = null;
    }
    if (this.pending.size === 0) {
      return;
    }
    const batches = Array.from(this.pending.values());
    this.pending.clear();
    this.onFlush(batches);
  }

  clearSession(sessionId: string): void {
    for (const [key, value] of this.pending.entries()) {
      if (value.sessionId === sessionId) {
        this.pending.delete(key);
      }
    }
  }

  clearAll(): void {
    if (this.timerId !== null) {
      window.clearTimeout(this.timerId);
      this.timerId = null;
    }
    if (this.rafId !== null) {
      window.cancelAnimationFrame(this.rafId);
      this.rafId = null;
    }
    this.pending.clear();
  }

  private schedule(): void {
    if (this.timerId !== null || this.rafId !== null) {
      return;
    }
    this.timerId = window.setTimeout(() => {
      this.timerId = null;
      this.rafId = window.requestAnimationFrame(() => {
        this.rafId = null;
        this.flushNow();
      });
    }, this.flushIntervalMs);
  }
}
