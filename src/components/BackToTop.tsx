import { useEffect, useRef } from "react";

/** The main pane scrolls independently of the sidebar and window. */
export function BackToTop() {
  const ref = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    const button = ref.current;
    const pane = button?.closest("main");
    if (!button || !pane) return;
    const onScroll = () => {
      button.hidden = pane.scrollTop < 400;
    };
    onScroll();
    pane.addEventListener("scroll", onScroll, { passive: true });
    return () => pane.removeEventListener("scroll", onScroll);
  }, []);

  return (
    <button ref={ref} type="button" hidden className="btn back-to-top"
      aria-label="Back to top" title="Back to top"
      onClick={(event) => {
        const pane = event.currentTarget.closest("main");
        pane?.focus({ preventScroll: true });
        pane?.scrollTo({ top: 0, behavior: window.matchMedia("(prefers-reduced-motion: reduce)").matches ? "instant" : "smooth" });
      }}>
      <svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true" fill="none"
        stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round">
        <path d="M3 3h10M8 13V6m-3 3 3-3 3 3" />
      </svg>
    </button>
  );
}
