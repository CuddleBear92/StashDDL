import { useState } from "react";
import { cached, remote, thumbhashUrl } from "../lib/media";

interface Props {
  /** The picture failed to load. */
  onError?: () => void;
  url?: string | null;
  thumbhash?: string | null;
  alt?: string;
  className?: string;
  /** Skip the disk cache (e.g. full-size images). */
  direct?: boolean;
  fallback?: React.ReactNode;
}

/** Lazy image with a ThumbHash/blank placeholder, served through the thumb cache. */
export function Thumb({ url, thumbhash, alt = "", className = "", direct, fallback, onError }: Props) {
  const [failed, setFailed] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const placeholder = thumbhashUrl(thumbhash);
  const src = direct ? remote(url) : cached(url);
  return (
    <div
      className={`thumb ${className}`}
      style={placeholder ? { backgroundImage: `url(${placeholder})` } : undefined}
    >
      {src && !failed ? (
        <img
          src={src}
          alt={alt}
          loading="lazy"
          decoding="async"
          draggable={false}
          className={loaded ? "loaded" : ""}
          onLoad={() => setLoaded(true)}
          onError={() => {
            setFailed(true);
            onError?.();
          }}
        />
      ) : (
        !placeholder && <div className="thumb-fallback">{fallback}</div>
      )}
    </div>
  );
}
