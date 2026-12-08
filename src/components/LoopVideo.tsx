import { useEffect, useRef } from "react";
import { useQuery } from "@tanstack/react-query";
import { api } from "../lib/api";

// Videos on screen, in the order they came into view. The first `limit` of
// them play; the rest wait for a slot (Settings → Display, 0 = no limit).
const visible: HTMLVideoElement[] = [];
let limit = 0;
// Held while the media viewer is open: the cards behind it are covered,
// and the open file should get the decoder to itself.
let held = 0;

/** Pause all card videos until the returned function is called. */
export function holdLoopVideos(): () => void {
  held++;
  reconcile();
  let done = false;
  return () => {
    if (done) return;
    done = true;
    held--;
    reconcile();
  };
}

function reconcile() {
  visible.forEach((v, i) => {
    if (held === 0 && (limit === 0 || i < limit)) {
      if (v.paused) void v.play().catch(() => {});
    } else if (!v.paused) v.pause();
  });
}

function show(v: HTMLVideoElement) {
  if (!visible.includes(v)) visible.push(v);
  reconcile();
}

function hide(v: HTMLVideoElement) {
  const i = visible.indexOf(v);
  if (i >= 0) visible.splice(i, 1);
  v.pause();
  reconcile();
}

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
  const settings = useQuery({ queryKey: ["settings"], queryFn: api.settings, staleTime: Infinity });
  const max = settings.data?.cardVideosMax ?? 0;
  useEffect(() => {
    if (limit !== max) {
      limit = max;
      reconcile();
    }
  }, [max]);
  useEffect(() => {
    const v = ref.current;
    if (!v) return;
    const io = new IntersectionObserver(([e]) => (e.isIntersecting ? show(v) : hide(v)), { threshold: 0.25 });
    io.observe(v);
    return () => {
      io.disconnect();
      hide(v);
    };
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
