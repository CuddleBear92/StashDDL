import { useEffect, useRef, type ReactNode } from "react";

/**
 * A page's header (title, buttons, search) that stays reachable on long
 * lists: it scrolls away with the page, and slides back in as soon as the
 * page is scrolled up, wherever the list is.
 *
 * It's sticky, so it keeps its place in the page (nothing below it moves).
 * `hideTop` keeps that much of its top above the window while it's stuck:
 * the creator page's banner, so only the name and buttons come back.
 *
 * Scrolling down moves it out with the page, pixel for pixel; scrolling up
 * a little brings it all back in one smooth slide.
 */
export function RevealHeader({ children, hideTop = 0, className }: { children: ReactNode; hideTop?: number; className?: string }) {
  const box = useRef<HTMLDivElement>(null);
  const mark = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const el = box.current;
    const sentinel = mark.current;
    const scroller = el?.closest(".content") as HTMLElement | null;
    if (!el || !sentinel || !scroller) return;
    let last = scroller.scrollTop;
    // How far it's moved up out of the window (0 = all in view).
    let offset = 0;
    let up = 0;
    let stuck = false;
    const apply = (animate: boolean) => {
      el.style.transition = animate && !window.matchMedia("(prefers-reduced-motion: reduce)").matches
        ? "transform .28s cubic-bezier(.2, .8, .2, 1)" : "none";
      el.style.transform = offset ? `translateY(${-offset}px)` : "";
    };
    const onScroll = () => {
      const y = scroller.scrollTop;
      const dy = y - last;
      last = y;
      const nowStuck = sentinel.getBoundingClientRect().top - scroller.getBoundingClientRect().top < -hideTop - 1;
      if (nowStuck !== stuck) {
        stuck = nowStuck;
        el.classList.toggle("is-stuck", stuck);
      }
      if (!stuck) {
        // In its own place at the top of the page: as it is.
        if (offset) {
          offset = 0;
          apply(false);
        }
        up = 0;
        return;
      }
      // Its whole height, and a little for the shadow.
      const max = el.offsetHeight - hideTop + 12;
      if (dy > 0) {
        up = 0;
        // A jump (restored scroll, End key): out of the way at once.
        offset = Math.min(max, dy > 400 ? max : offset + dy);
        apply(false);
      } else if (dy < 0) {
        up -= dy;
        if (offset > 0 && up > 6) {
          offset = 0;
          apply(true);
        }
      }
    };
    // Where the page starts (a restored scroll): stuck and out of sight.
    onScroll();
    if (stuck) {
      offset = el.offsetHeight - hideTop + 12;
      apply(false);
    }
    scroller.addEventListener("scroll", onScroll, { passive: true });
    return () => scroller.removeEventListener("scroll", onScroll);
  }, [hideTop]);

  return (
    <>
      <div ref={mark} className="reveal-mark" />
      <div ref={box} className={`reveal-header${className ? ` ${className}` : ""}`} style={{ top: -hideTop }}>
        {children}
      </div>
    </>
  );
}
