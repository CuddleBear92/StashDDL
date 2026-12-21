import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { extractedThumbSrc, localOnlyThumbSrc, thumbSrc } from "../lib/media";
import { isFlatVideoFrame } from "../lib/videoStill";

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
type Frame = HTMLVideoElement | HTMLCanvasElement;

function capture(video: HTMLVideoElement) {
  const canvas = document.createElement("canvas");
  const scale = Math.min(1, 640 / Math.max(video.videoWidth, video.videoHeight));
  canvas.width = Math.max(1, Math.round(video.videoWidth * scale));
  canvas.height = Math.max(1, Math.round(video.videoHeight * scale));
  const ctx = canvas.getContext("2d");
  if (!ctx) return null;
  ctx.drawImage(video, 0, 0, canvas.width, canvas.height);
  return canvas;
}

function flat(video: HTMLVideoElement) {
  const sample = document.createElement("canvas");
  sample.width = sample.height = 16;
  const ctx = sample.getContext("2d");
  if (!ctx) return false;
  ctx.drawImage(video, 0, 0, 16, 16);
  return isFlatVideoFrame(ctx.getImageData(0, 0, 16, 16).data);
}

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
  const save = key && key !== noCapture && !still.data?.ready && !attempted.has(key) ? (candidate: Frame) => {
    if (attempted.has(key)) return;
    // Keep failed decodes/encodes from firing again on every gallery render.
    if (attempted.size >= 2048) attempted.delete(attempted.values().next().value!);
    attempted.add(key);
    try {
      const canvas = candidate instanceof HTMLVideoElement ? capture(candidate) : candidate;
      if (!canvas) return;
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

function VideoFrame({ src, className, onRatio, onError, onFrame }: Props & { onFrame?: (frame: Frame) => void }) {
  const seek = useRef<{ target: number; original?: HTMLCanvasElement; retries: number; timer?: number; done: boolean } | null>(null);
  useEffect(() => () => window.clearTimeout(seek.current?.timer), []);
  const finish = (frame: Frame) => {
    const state = seek.current;
    if (!state || state.done) return;
    state.done = true;
    state.original = undefined;
    window.clearTimeout(state.timer);
    onFrame?.(frame);
  };
  const loadedFrame = (e: React.SyntheticEvent<HTMLVideoElement>) => {
    const v = e.currentTarget;
    const state = seek.current;
    if (!state || state.done || v.seeking || v.readyState < 2 || !v.videoWidth || !v.videoHeight
      || Math.abs(v.currentTime - state.target) > Math.min(0.05, v.duration * 0.10)) return;
    try {
      if (v.duration < 0.5 || !flat(v)) return finish(v);
      // Preserve the 30% frame before seeking. Draw a full canvas lazily and
      // encode only the winner. Stop after two nearby seeks or the time limit.
      if (!state.original) {
        state.original = capture(v) ?? undefined;
        if (!state.original) return finish(v);
        const first = state.original;
        state.timer = window.setTimeout(() => finish(first), 1200);
      }
      if (state.retries >= 2) return finish(state.original);
      const offset = Math.min(v.duration * 0.08, 4);
      state.target = v.duration * 0.30 + (state.retries++ === 0 ? offset : -offset);
      v.currentTime = state.target;
    } catch {
      // Cross-origin WebViews may reject sampling. Keep the original behavior.
      finish(state.original ?? v);
    }
  };
  return (
    <video
      key={src}
      className={className}
      crossOrigin={onFrame ? "anonymous" : undefined}
      src={src}
      preload="metadata"
      muted
      playsInline
      onLoadedMetadata={(e) => {
        const v = e.currentTarget;
        window.clearTimeout(seek.current?.timer);
        seek.current = null;
        if (Number.isFinite(v.duration) && v.duration > 0) {
          const target = v.duration * 0.30;
          if (onFrame) seek.current = { target, retries: 0, done: false };
          v.currentTime = target;
        }
        if (v.videoWidth && v.videoHeight) onRatio?.(v.videoWidth / v.videoHeight);
      }}
      onLoadedData={onFrame ? loadedFrame : undefined}
      onSeeked={onFrame ? loadedFrame : undefined}
      onError={() => {
        const original = seek.current?.original;
        if (original && !seek.current?.done) finish(original);
        else onError?.();
      }}
    />
  );
}
