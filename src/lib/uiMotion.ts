import { createContext, useEffect, useState } from "react";
import { isTauri } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";

/** Hidden/minimized windows never animate, even with the unfocused opt-in. */
export const MotionPaused = createContext(false);

export function useBackgroundMotionPaused(keepRunning: boolean) {
  const [paused, setPaused] = useState(() => document.hidden || (!keepRunning && !document.hasFocus()));
  useEffect(() => {
    let revision = 0;
    const sync = () => {
      const check = ++revision;
      if (document.hidden || (!keepRunning && !document.hasFocus())) {
        setPaused(true);
      } else if (!document.hasFocus() && isTauri()) {
        // Some WebViews stay visible according to the DOM when minimized.
        void getCurrentWindow().isMinimized().then((minimized) => {
          if (check === revision) setPaused(minimized);
        }, () => {
          if (check === revision) setPaused(false);
        });
      } else {
        setPaused(false);
      }
    };
    sync();
    document.addEventListener("visibilitychange", sync);
    window.addEventListener("focus", sync);
    window.addEventListener("blur", sync);
    window.addEventListener("resize", sync);
    return () => {
      revision++;
      document.removeEventListener("visibilitychange", sync);
      window.removeEventListener("focus", sync);
      window.removeEventListener("blur", sync);
      window.removeEventListener("resize", sync);
    };
  }, [keepRunning]);
  return paused;
}

export function useReducedMotion() {
  const [reduced, setReduced] = useState(() => matchMedia("(prefers-reduced-motion: reduce)").matches);
  useEffect(() => {
    const query = matchMedia("(prefers-reduced-motion: reduce)");
    const sync = () => setReduced(query.matches);
    sync();
    query.addEventListener("change", sync);
    return () => query.removeEventListener("change", sync);
  }, []);
  return reduced;
}
