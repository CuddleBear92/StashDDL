interface Props {
  src: string;
  className?: string;
  onRatio?: (ratio: number) => void;
  onError?: () => void;
}

/** A generated thumbnail, without playing the video. */
export function VideoStill({ src, className, onRatio, onError }: Props) {
  return (
    <video
      className={className}
      src={src}
      preload="metadata"
      muted
      playsInline
      onLoadedMetadata={(e) => {
        const v = e.currentTarget;
        if (Number.isFinite(v.duration) && v.duration > 0) v.currentTime = v.duration * 0.30;
        if (v.videoWidth && v.videoHeight) onRatio?.(v.videoWidth / v.videoHeight);
      }}
      onError={onError}
    />
  );
}
