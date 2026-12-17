import { useEffect, useState } from "react";
import { cached, remote, thumbhashUrl } from "../lib/media";

interface Props {
  /** The picture failed to load. */
  onError?: () => void;
  /** Skip retries when the caller already has a fallback. */
  retry?: boolean;
  url?: string | null;
  thumbhash?: string | null;
  alt?: string;
  className?: string;
  /** Skip the disk cache (e.g. full-size images). */
  direct?: boolean;
  fallback?: React.ReactNode;
}

/** Waits before loading a failed picture again (a busy or rate limiting
 * server); after the last it stays failed until shown again. */
const RETRY_MS = [2_000, 6_000, 20_000];

/** Lazy image with a ThumbHash/blank placeholder, served through the thumb cache. */
export function Thumb({ url, thumbhash, alt = "", className = "", direct, fallback, onError, retry = true }: Props) {
  const [retryState, setRetryState] = useState<"ready" | "waiting" | "failed">("ready");
  const [loaded, setLoaded] = useState(false);
  const [tries, setTries] = useState(0);
  const waiting = retryState === "waiting";
  useEffect(() => {
    setTries(0);
    setRetryState("ready");
  }, [url]);
  useEffect(() => {
    if (!waiting) return;
    const t = setTimeout(() => {
      setRetryState("ready");
      setTries((n) => n + 1);
    }, RETRY_MS[tries]);
    return () => clearTimeout(t);
  }, [waiting, tries]);
  const placeholder = thumbhashUrl(thumbhash);
  const base = direct ? remote(url) : cached(url);
  // A new address for each try, so the webview doesn't answer with the
  // failure it saw before (the app ignores the query).
  const src = base && tries > 0 && !direct ? `${base}${base.includes("?") ? "&" : "?"}try=${tries}` : base;
  return (
    <div
      className={`thumb ${className}`}
      style={placeholder ? { backgroundImage: `url(${placeholder})` } : undefined}
    >
      {src && retryState === "ready" ? (
        <img
          key={tries}
          src={src}
          alt={alt}
          loading="lazy"
          decoding="async"
          draggable={false}
          className={loaded ? "loaded" : ""}
          onLoad={() => setLoaded(true)}
          onError={() => {
            if (retry && tries < RETRY_MS.length) {
              setRetryState("waiting");
              return;
            }
            setRetryState("failed");
            onError?.();
          }}
        />
      ) : (
        !placeholder && <div className="thumb-fallback">{fallback}</div>
      )}
    </div>
  );
}
