import { useEffect, useRef } from "react";

/** Calls `onVisible` when scrolled near; used for infinite lists. */
export function InfiniteSentinel({ onVisible, disabled, version }: { onVisible: () => void; disabled?: boolean; version?: number }) {
  const ref = useRef<HTMLDivElement>(null);
  const cb = useRef(onVisible);
  cb.current = onVisible;
  useEffect(() => {
    if (disabled || !ref.current) return;
    const io = new IntersectionObserver((entries) => entries.some((e) => e.isIntersecting) && cb.current(), {
      rootMargin: "800px",
    });
    io.observe(ref.current);
    return () => io.disconnect();
  }, [disabled, version]);
  return <div ref={ref} className="sentinel" />;
}
