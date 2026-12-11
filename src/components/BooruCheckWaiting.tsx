import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useTauriEvent } from "../lib/events";
import { useBoorus } from "./Boorus";
import { notify } from "./Toasts";

/**
 * Boorus whose browser check didn't pass by itself (a captcha): a quiet
 * notice in the corner, never a window popping up over a game. The booru
 * waits until the user opens its check.
 */
export function BooruCheckWaiting() {
  const { label } = useBoorus();
  const [waiting, setWaiting] = useState<string[]>([]);
  useTauriEvent<string>("booru-check-waiting", (k) => setWaiting((w) => (w.includes(k) ? w : [...w, k])));
  useTauriEvent<string>("booru-check-done", (k) => setWaiting((w) => w.filter((x) => x !== k)));
  if (!waiting.length) return null;
  return (
    <div className="booru-check-waiting">
      {waiting.map((k) => (
        <div key={k} className="row gap">
          <span className="small">{label(k)} needs you to pass its browser check</span>
          <button
            className="btn small"
            onClick={() => invoke("open_booru_check", { host: k }).catch((e) => notify(String(e), "err"))}
          >
            Open
          </button>
          <button className="icon-btn" title="Later (it waits)" onClick={() => setWaiting((w) => w.filter((x) => x !== k))}>
            ×
          </button>
        </div>
      ))}
    </div>
  );
}
