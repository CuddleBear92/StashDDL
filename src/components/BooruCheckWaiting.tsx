import { useLayoutEffect, useRef, useState } from "react";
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

/**
 * The browser check the user opened, inside the main window: the app draws
 * the frame and the booru's page (a view of its own) is placed in the body.
 * It closes by itself once the check is passed.
 */
export function BooruCheckOverlay() {
  const [shown, setShown] = useState<{ key: string; label: string; legacy?: boolean } | null>(null);
  const [verifying, setVerifying] = useState(false);
  const body = useRef<HTMLDivElement>(null);
  useTauriEvent<{ key: string; label: string; legacy?: boolean }>("booru-check-overlay", setShown);
  useTauriEvent("booru-check-overlay-closed", () => setShown(null));
  useTauriEvent<string>("booru-check-done", (k) => setShown((s) => (s?.key === k ? null : s)));
  useLayoutEffect(() => {
    const el = body.current;
    if (!shown || !el) return;
    const place = () => {
      const r = el.getBoundingClientRect();
      invoke("booru_check_bounds", { x: r.left, y: r.top, w: r.width, h: r.height }).catch(() => {});
    };
    place();
    const ro = new ResizeObserver(place);
    ro.observe(el);
    window.addEventListener("resize", place);
    return () => {
      ro.disconnect();
      window.removeEventListener("resize", place);
    };
  }, [shown?.key, shown?.legacy]);
  if (!shown) return null;
  const close = () => {
    setShown(null);
    invoke("booru_check_close").catch(() => {});
  };
  return (
    <div className="dialog-backdrop booru-check-overlay">
      <div className="booru-check-frame">
        <div className="booru-check-head row gap">
          <b>{shown.label}</b>
          <span className="small muted">{shown.legacy ? "Sign in or pass the site check, then verify the legacy listing." : "Pass the browser check: this closes by itself when it's done."}</span>
          <span style={{ flex: 1 }} />
          {shown.legacy && <button className="btn small" disabled={verifying} onClick={async () => {
            setVerifying(true);
            try {
              await invoke("booru_check_verify_legacy");
            } catch (e) {
              notify(String(e), "err");
            } finally {
              setVerifying(false);
            }
          }}>{verifying ? "Checking…" : "Check listing"}</button>}
          <button className="icon-btn" title="Close (the booru waits until its check is passed)" onClick={close}>
            ×
          </button>
        </div>
        <div className="booru-check-body" ref={body}>
          <span className="spinner" />
        </div>
      </div>
    </div>
  );
}
