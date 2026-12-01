import { useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import type { JobEvent } from "../lib/api";
import { useTauriEvent } from "../lib/events";

interface Toast extends JobEvent {
  at: number;
}

/** Shows background job progress (index refresh, follow, sync, queueing). */
export function Toasts() {
  const [toasts, setToasts] = useState<Toast[]>([]);
  const qc = useQueryClient();
  useTauriEvent<JobEvent>("job", (ev) => {
    setToasts((ts) => [...ts.filter((t) => t.key !== ev.key), { ...ev, at: Date.now() }].slice(-6));
    if (ev.done) {
      if (ev.kind === "index") qc.invalidateQueries({ queryKey: ["creators"] });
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

export function Notifier() {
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
          {i.msg}
        </div>
      ))}
    </div>
  );
}
