import { useCallback } from "react";
import { useLocation, useSearchParams } from "react-router-dom";

/**
 * A string kept in the page's URL (?key=value), so the browser history keeps
 * it: going back to the page brings back the search and filters it had.
 * Updates replace the current history entry instead of adding one.
 */
export function useUrlState(key: string, fallback = ""): [string, (v: string) => void] {
  const [params, setParams] = useSearchParams();
  // Keep the page's state (where it was opened from) through filter changes.
  const state = useLocation().state;
  const value = params.get(key) ?? fallback;
  const set = useCallback(
    (v: string) => {
      if (v === value) return;
      setParams(
        (prev) => {
          const next = new URLSearchParams(prev);
          if (v === fallback) next.delete(key);
          else next.set(key, v);
          return next;
        },
        { replace: true, preventScrollReset: true, state },
      );
    },
    [key, fallback, value, setParams, state],
  );
  return [value, set];
}
