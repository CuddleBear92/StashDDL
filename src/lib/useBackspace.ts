import { useEffect, useRef } from "react";
import { inTextField, isKey, useShortcuts } from "./shortcuts";

// Handlers of the mounted pages, newest last: only the newest one runs, so a
// post shown over a page (PostOverlay) takes Backspace from the page.
const stack: { current: () => void }[] = [];

/** Calls `fn` when Backspace is pressed outside text fields. */
export function useBackspace(fn: () => void) {
  const ref = useRef(fn);
  ref.current = fn;
  const binding = useRef("");
  binding.current = useShortcuts()["app.back"];
  useEffect(() => {
    stack.push(ref);
    const onKey = (e: KeyboardEvent) => {
      if (stack[stack.length - 1] !== ref) return;
      if (!isKey(e, binding.current) || e.defaultPrevented || inTextField(e)) return;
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
