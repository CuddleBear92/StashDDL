import { useEffect, useRef } from "react";

/** Calls `onVisible` when scrolled near; used for infinite lists. */
export function InfiniteSentinel({ onVisible, disabled, version, rootSelector }: { onVisible: () => void; disabled?: boolean; version?: number; rootSelector?: string }) {
  const ref = useRef<HTMLDivElement>(null);
  const cb = useRef(onVisible);
  cb.current = onVisible;
  useEffect(() => {
    if (disabled || !ref.current) return;
    const io = new IntersectionObserver((entries) => entries.some((e) => e.isIntersecting) && cb.current(), {
      root: rootSelector ? ref.current.closest(rootSelector) : null,
      rootMargin: "800px",
    });
    io.observe(ref.current);
    return () => io.disconnect();
  }, [disabled, version, rootSelector]);
  return <div ref={ref} className="sentinel" />;
}
