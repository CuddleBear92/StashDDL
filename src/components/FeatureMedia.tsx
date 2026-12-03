import { useState } from "react";
import { cached, thumbhashUrl } from "../lib/media";

interface Props {
  /** Full-size image (images only); videos show their thumbnail. */
  full?: string | null;
  thumb?: string | null;
  thumbhash?: string | null;
  width?: number | null;
  height?: number | null;
  video?: boolean;
  /** Badges drawn over the corner. */
  children?: React.ReactNode;
}

/**
 * A post's picture shown large: the thumbnail straight away, the full-size
 * image over it once loaded, in a frame shaped like the picture and no taller
 * than the window.
 */
export function FeatureMedia({ full, thumb, thumbhash, width, height, video, children }: Props) {
  const [ratio, setRatio] = useState<number | null>(width && height ? width / height : null);
  const [fullLoaded, setFullLoaded] = useState(false);
  const [thumbFailed, setThumbFailed] = useState(false);
  const placeholder = thumbhashUrl(thumbhash);
  const learn = (e: React.SyntheticEvent<HTMLImageElement>) => {
    const i = e.currentTarget;
    if (!ratio && i.naturalWidth && i.naturalHeight) setRatio(i.naturalWidth / i.naturalHeight);
  };
  const r = ratio ?? 4 / 3;
  return (
    <div
      className="feature-frame"
      style={{
        aspectRatio: `${r}`,
        width: `min(100%, 1100px, calc(85vh * ${r}))`,
        backgroundImage: placeholder ? `url(${placeholder})` : undefined,
      }}
    >
      {thumb && !thumbFailed && !fullLoaded && (
        <img src={cached(thumb)} alt="" draggable={false} onLoad={learn} onError={() => setThumbFailed(true)} />
      )}
      {!video && full && (
        <img
          src={full}
          alt=""
          draggable={false}
          className={fullLoaded ? "loaded" : "loading"}
          onLoad={(e) => {
            learn(e);
            setFullLoaded(true);
          }}
        />
      )}
      {video && <span className="feature-play">▶</span>}
      {children}
    </div>
  );
}
