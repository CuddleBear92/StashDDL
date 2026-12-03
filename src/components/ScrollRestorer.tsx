import { useEffect, useLayoutEffect, useRef } from "react";
import { useLocation, useNavigationType } from "react-router-dom";
import { rememberPlace, type NavState } from "../lib/nav";

/** Scroll position of the main pane per history entry. */
const positions = new Map<string, number>();
/** ...and per page address (path with search), for pages opened again from memory. */
const byAddress = new Map<string, number>();

/**
 * Keeps the main pane's scroll position per history entry: going back (or
 * forward) returns to where the page was left, new pages start at the top,
 * and filter changes that only rewrite the URL leave it alone.
 */
export function ScrollRestorer() {
  const loc = useLocation();
  const type = useNavigationType();
  const key = useRef(loc.key);
  const path = useRef(loc.pathname);
  const address = useRef(loc.pathname + loc.search);

  useEffect(() => {
    const el = document.querySelector<HTMLElement>(".content");
    if (!el) return;
    const onScroll = () => {
      positions.set(key.current, el.scrollTop);
      byAddress.set(address.current, el.scrollTop);
    };
    el.addEventListener("scroll", onScroll, { passive: true });
    return () => el.removeEventListener("scroll", onScroll);
  }, []);

  useLayoutEffect(() => {
    const el = document.querySelector<HTMLElement>(".content");
    const samePage = path.current === loc.pathname;
    key.current = loc.key;
    path.current = loc.pathname;
    address.current = loc.pathname + loc.search;
    rememberPlace(loc);
    if (!el) return;
    if (type === "REPLACE" && samePage) {
      positions.set(loc.key, el.scrollTop);
      byAddress.set(address.current, el.scrollTop);
      return;
    }
    const restore = (loc.state as NavState | null)?.restore;
    const target =
      type === "POP" ? (positions.get(loc.key) ?? 0) : restore ? (byAddress.get(address.current) ?? 0) : 0;
    el.scrollTop = target;
    if (target === 0) return;
    // The page may still be filling in (lists from the cache, images):
    // keep trying until it's tall enough, or the user scrolls themselves.
    let frame = 0;
    let stopped = false;
    const stop = () => (stopped = true);
    const started = performance.now();
    const tick = () => {
      if (stopped) return;
      if (Math.abs(el.scrollTop - target) > 2) el.scrollTop = target;
      const done = el.scrollHeight - el.clientHeight >= target && Math.abs(el.scrollTop - target) <= 2;
      if (!done && performance.now() - started < 4000) frame = requestAnimationFrame(tick);
    };
    frame = requestAnimationFrame(tick);
    el.addEventListener("wheel", stop, { passive: true });
    el.addEventListener("touchstart", stop, { passive: true });
    window.addEventListener("keydown", stop);
    el.addEventListener("mousedown", stop);
    return () => {
      cancelAnimationFrame(frame);
      el.removeEventListener("wheel", stop);
      el.removeEventListener("touchstart", stop);
      window.removeEventListener("keydown", stop);
      el.removeEventListener("mousedown", stop);
    };
  }, [loc.key, loc.pathname, loc.search, type]);

  return null;
}
