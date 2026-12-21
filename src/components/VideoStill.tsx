import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { extractedThumbSrc, localOnlyThumbSrc, thumbSrc } from "../lib/media";

interface Props {
  src: string;
  className?: string;
  onRatio?: (ratio: number) => void;
  onError?: () => void;
  libraryId?: number;
  localOnly?: boolean;
  extracted?: { archiveId: number; relPath: string };
}

type SavedStill = { key: string; ready: boolean };
const attempted = new Set<string>();

/** A generated thumbnail, without playing the video. */
export function VideoStill(props: Props) {
  if (props.libraryId == null && !props.extracted) return <VideoFrame {...props} />;
  return <SavedVideoStill key={`${props.libraryId ?? "archive"}:${props.src}`} {...props} />;
}

function SavedVideoStill({ libraryId, extracted, localOnly, ...props }: Props) {
  const qc = useQueryClient();
  const queryKey = extracted ? ["extractedVideoStill", extracted.archiveId, extracted.relPath] : ["libraryVideoStill", libraryId];
  const command = extracted ? "extracted_video_still" : "library_video_still";
  const args = extracted ? { id: extracted.archiveId, rel: extracted.relPath } : { id: libraryId };
  const thumbnail = extracted ? extractedThumbSrc(extracted.archiveId, extracted.relPath) : localOnly ? localOnlyThumbSrc(libraryId!) : thumbSrc(libraryId!);
  const still = useQuery({
    queryKey,
    queryFn: () => invoke<SavedStill | null>(command, args),
    retry: false,
    refetchOnWindowFocus: false,
    staleTime: 30_000,
  });
  const [badImage, setBadImage] = useState<string>();
  const [noCapture, setNoCapture] = useState<string>();
  const key = still.data?.key;
  if (still.isPending) return null;
  if (key && still.data?.ready && badImage !== key) {
    return (
      <img
        className={[props.className, "loaded"].filter(Boolean).join(" ")}
        src={`${thumbnail}?v=${encodeURIComponent(key)}`}
        alt=""
        draggable={false}
        loading="lazy"
        onLoad={(e) => {
          const i = e.currentTarget;
          if (i.naturalWidth && i.naturalHeight) props.onRatio?.(i.naturalWidth / i.naturalHeight);
        }}
        onError={() => {
          setBadImage(key);
          void qc.invalidateQueries({ queryKey, exact: true });
        }}
      />
    );
  }
  const save = key && key !== noCapture && !still.data?.ready && !attempted.has(key) ? (v: HTMLVideoElement) => {
    if (attempted.has(key) || !v.videoWidth || !v.videoHeight) return;
    // Keep failed decodes/encodes from firing again on every gallery render.
    if (attempted.size >= 2048) attempted.delete(attempted.values().next().value!);
    attempted.add(key);
    try {
      const canvas = document.createElement("canvas");
      const scale = Math.min(1, 640 / Math.max(v.videoWidth, v.videoHeight));
      canvas.width = Math.max(1, Math.round(v.videoWidth * scale));
      canvas.height = Math.max(1, Math.round(v.videoHeight * scale));
      const ctx = canvas.getContext("2d");
      if (!ctx) return;
      ctx.drawImage(v, 0, 0, canvas.width, canvas.height);
      const webp = canvas.toDataURL("image/webp", 0.8);
      const data = webp.startsWith("data:image/webp;base64,") ? webp : canvas.toDataURL("image/png");
      const frame = data.split(",", 2)[1];
      if (!frame) return;
    void invoke<SavedStill | null>(command, { ...args, key, frame })
        .then((saved) => {
          if (saved?.ready && saved.key === key) {
            qc.setQueryData(queryKey, saved);
            attempted.delete(key);
          }
        }).catch(() => {});
    } catch { /* Some WebViews cannot capture a frame; keep the live still. */ }
  } : undefined;
  return <VideoFrame key={`${key}:${noCapture}`} {...props} onFrame={save} onError={() => {
    // A WebView may reject a CORS-enabled video but can still display it.
    if (key && save) { attempted.add(key); setNoCapture(key); }
    else props.onError?.();
  }} />;
}

function VideoFrame({ src, className, onRatio, onError, onFrame }: Props & { onFrame?: (video: HTMLVideoElement) => void }) {
  const loadedFrame = (e: React.SyntheticEvent<HTMLVideoElement>) => {
    const v = e.currentTarget;
    if (onFrame && Number.isFinite(v.duration) && v.duration > 0 && !v.seeking && v.readyState >= 2
      && Math.abs(v.currentTime - v.duration * 0.30) <= Math.min(0.05, v.duration * 0.10)) onFrame(v);
  };
  return (
    <video
      className={className}
      crossOrigin={onFrame ? "anonymous" : undefined}
      src={src}
      preload="metadata"
      muted
      playsInline
      onLoadedMetadata={(e) => {
        const v = e.currentTarget;
        if (Number.isFinite(v.duration) && v.duration > 0) v.currentTime = v.duration * 0.30;
        if (v.videoWidth && v.videoHeight) onRatio?.(v.videoWidth / v.videoHeight);
      }}
      onLoadedData={onFrame ? loadedFrame : undefined}
      onSeeked={onFrame ? loadedFrame : undefined}
      onError={onError}
    />
  );
}
