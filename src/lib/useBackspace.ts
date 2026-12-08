import { useEffect, useRef } from "react";

// Handlers of the mounted pages, newest last: only the newest one runs, so a
// post shown over a page (PostOverlay) takes Backspace from the page.
const stack: { current: () => void }[] = [];

/** Calls `fn` when Backspace is pressed outside text fields. */
export function useBackspace(fn: () => void) {
  const ref = useRef(fn);
  ref.current = fn;
  useEffect(() => {
    stack.push(ref);
    const onKey = (e: KeyboardEvent) => {
      if (stack[stack.length - 1] !== ref) return;
      if (e.key !== "Backspace" || e.defaultPrevented || e.altKey || e.ctrlKey || e.metaKey) return;
      const t = e.target as HTMLElement | null;
      if (t && (t.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(t.tagName))) return;
      e.preventDefault();
      ref.current();
    };
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("keydown", onKey);
      const i = stack.indexOf(ref);
      if (i >= 0) stack.splice(i, 1);
    };
  }, []);
}

/** True when the app's own history has a page to go back to. */
export function canGoBack(): boolean {
  return ((window.history.state as { idx?: number } | null)?.idx ?? 0) > 0;
}
