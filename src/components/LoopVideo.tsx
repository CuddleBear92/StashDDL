import { useEffect, useRef } from "react";

/**
 * A downloaded video playing muted on a loop in place of its thumbnail.
 * It only plays while on screen, so a post full of videos doesn't decode
 * them all at once.
 */
export function LoopVideo({
  src,
  poster,
  onRatio,
  className,
}: {
  src: string;
  poster?: string;
  onRatio?: (r: number) => void;
  className?: string;
}) {
  const ref = useRef<HTMLVideoElement>(null);
  useEffect(() => {
    const v = ref.current;
    if (!v) return;
    const io = new IntersectionObserver(
      ([e]) => {
        if (e.isIntersecting) void v.play().catch(() => {});
        else v.pause();
      },
      { threshold: 0.25 },
    );
    io.observe(v);
    return () => io.disconnect();
  }, [src]);
  return (
    <video
      ref={ref}
      className={className}
      src={src}
      poster={poster}
      muted
      loop
      playsInline
      preload="metadata"
      onLoadedMetadata={(e) => {
        const v = e.currentTarget;
        if (v.videoWidth && v.videoHeight) onRatio?.(v.videoWidth / v.videoHeight);
      }}
    />
  );
}
