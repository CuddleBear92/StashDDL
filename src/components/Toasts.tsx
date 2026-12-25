import { useState, type ReactNode } from "react";
import { useQueryClient } from "@tanstack/react-query";
import type { JobEvent } from "../lib/api";
import { useTauriEvent } from "../lib/events";

interface Toast extends JobEvent {
  at: number;
}

const networkPausedMessage = /\bnetwork is paused\b/i;

type ToastActions = { resumeNetwork?: ReactNode };

/** Shows background job progress (index refresh, follow, sync, queueing). */
export function Toasts({ resumeNetwork }: ToastActions) {
  const [toasts, setToasts] = useState<Toast[]>([]);
  const qc = useQueryClient();
  useTauriEvent<JobEvent>("job", (ev) => {
    setToasts((ts) => [...ts.filter((t) => t.key !== ev.key), { ...ev, at: Date.now() }].slice(-6));
    if (ev.done) {
      if (ev.kind === "index") qc.invalidateQueries({ queryKey: ["creators"] });
      if (ev.kind === "force-refresh") {
        // The user may have navigated elsewhere before the background walk ended.
        for (const k of ["creatorPosts", "mergedCreatorPosts", "post", "mergedPost", "postStates", "creatorStats", "creatorPostFiles", "creatorLibraryPosts", "versionSuggestion"]) {
          void qc.invalidateQueries({ queryKey: [k] });
        }
      }
      qc.invalidateQueries({ queryKey: ["indexStatus"] });
      setTimeout(() => setToasts((ts) => ts.filter((t) => !(t.key === ev.key && t.done))), 6000);
    }
  });
  if (!toasts.length) return null;
  return (
    <div className="toasts">
      {toasts.map((t) => (
        <div key={t.key} className={`toast ${t.done ? "done" : ""}`}>
          {!t.done && <span className="spinner" />}
          <span>{t.message}</span>
          {t.done && networkPausedMessage.test(t.message) && resumeNetwork}
          <button className="icon-btn" onClick={() => setToasts((ts) => ts.filter((x) => x.key !== t.key))}>
            ×
          </button>
        </div>
      ))}
    </div>
  );
}

/** Imperative toast for command errors/successes. */
let push: ((msg: string, kind?: "ok" | "err") => void) | null = null;
export function notify(msg: string, kind: "ok" | "err" = "ok") {
  push?.(msg, kind);
}

export function Notifier({ resumeNetwork }: ToastActions) {
  const [items, setItems] = useState<{ id: number; msg: string; kind: string }[]>([]);
  push = (msg, kind = "ok") => {
    const id = Date.now() + Math.random();
    setItems((xs) => [...xs, { id, msg, kind }].slice(-4));
    setTimeout(() => setItems((xs) => xs.filter((x) => x.id !== id)), kind === "err" ? 8000 : 3500);
  };
  return (
    <div className="notifier">
      {items.map((i) => (
        <div key={i.id} className={`toast ${i.kind}`}>
          <span>{i.msg}</span>
          {i.kind === "err" && networkPausedMessage.test(i.msg) && resumeNetwork}
        </div>
      ))}
    </div>
  );
}
