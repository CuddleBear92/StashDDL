import { invoke } from "@tauri-apps/api/core";
import { notify } from "./Toasts";
import { useTauriEvent } from "../lib/events";

/**
 * A booru's error. When it answered with a browser check (bot protection),
 * a button opens its page in a window to pass the check by hand; once the
 * window is closed the booru is asked again with that window's cookies.
 */
export function BooruError({ error, onRetry }: { error: unknown; onRetry?: () => void }) {
  const text = String(error).replace(/^Error:\s*/, "");
  const check = /browser check/i.test(text);
  const legacyListing = /legacy(?: JSON)? listing/i.test(text);
  // The message starts with the booru's host.
  const host = /^([a-z0-9.-]+\.[a-z]{2,})\b/i.exec(text)?.[1];
  // The check window was closed: ask the booru again.
  useTauriEvent("booru-check-done", () => onRetry?.());
  return (
    <div className="error row gap wrap">
      <span>{text}</span>
      {check && host && (
        <button
          className="btn small"
          title="Opens the site in a window: pass its check (and log in if you like), then close the window. The Argonaut then uses that window's cookies for this booru."
          onClick={() =>
            invoke("open_booru_check", { host, legacyListing })
              .then(() => notify(legacyListing ? "Sign in if needed, then choose Check listing." : `Pass the check on ${host}: it closes by itself when done`))
              .catch((e) => notify(String(e), "err"))
          }
        >
          Open browser check
        </button>
      )}
      {onRetry && (
        <button className="btn small ghost" onClick={onRetry}>
          Try again
        </button>
      )}
    </div>
  );
}
