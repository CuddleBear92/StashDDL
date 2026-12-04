import { useState } from "react";
import { cached, remote, thumbhashUrl } from "../lib/media";
import { LoopVideo } from "./LoopVideo";

interface Props {
  /** Full-size image (images only); videos show their thumbnail. */
  full?: string | null;
  thumb?: string | null;
  thumbhash?: string | null;
  width?: number | null;
  height?: number | null;
  video?: boolean;
  /** For a video without a thumbnail: the video itself, showing an early frame. */
  videoSrc?: string | null;
  /** Play `videoSrc` muted on a loop (a downloaded video). */
  play?: boolean;
  /** Badges drawn over the corner. */
  children?: React.ReactNode;
  /** Width in px set by a row layout (else sized by itself). */
  frameWidth?: number;
  /** The picture's width / height, once known. */
  onRatio?: (r: number) => void;
}

/**
 * A post's picture shown large: the thumbnail straight away, the full-size
 * image over it once loaded, in a frame shaped like the picture and no taller
 * than the window.
 */
export function FeatureMedia({ full, thumb, thumbhash, width, height, video, videoSrc, play, children, frameWidth, onRatio }: Props) {
  const [ratio, setRatioState] = useState<number | null>(width && height ? width / height : null);
  const setRatio = (r: number) => {
    setRatioState(r);
    onRatio?.(r);
  };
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
        // Wide files stop at 720px, tall ones (comics, art) at 75% of the
        // window height, so two or three fit side by side when there's room.
        width: frameWidth != null ? `${frameWidth}px` : `min(720px, calc(75vh * ${r}))`,
        backgroundImage: placeholder ? `url(${placeholder})` : undefined,
      }}
    >
      {thumb && !thumbFailed && !fullLoaded && !(play && videoSrc) && (
        <img src={thumb.startsWith("data:") ? thumb : cached(thumb)} alt="" draggable={false} onLoad={learn} onError={() => setThumbFailed(true)} />
      )}
      {!video && full && (
        <img
          src={remote(full)}
          alt=""
          draggable={false}
          className={fullLoaded ? "loaded" : "loading"}
          onLoad={(e) => {
            learn(e);
            setFullLoaded(true);
          }}
        />
      )}
      {video && videoSrc && play && (
        <LoopVideo src={remote(videoSrc)} poster={thumb && !thumb.startsWith("data:") ? cached(thumb) : thumb ?? undefined} onRatio={(x) => !ratio && setRatio(x)} />
      )}
      {video && videoSrc && !play && (
        <video
          src={`${remote(videoSrc)}#t=1`}
          preload="metadata"
          muted
          playsInline
          onLoadedMetadata={(e) => {
            const v = e.currentTarget;
            if (!ratio && v.videoWidth && v.videoHeight) setRatio(v.videoWidth / v.videoHeight);
          }}
        />
      )}
      {video && !play && <span className="feature-play">▶</span>}
      {children}
    </div>
  );
}
