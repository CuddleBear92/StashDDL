import { useEffect } from "react";
import type { MediaFile } from "../lib/api";
import { Thumb } from "./Thumb";

interface Props {
  files: MediaFile[];
  index: number;
  onIndex: (i: number) => void;
  onClose: () => void;
}

/** Full-screen viewer. Images and video stream straight from the site. */
export function MediaViewer({ files, index, onIndex, onClose }: Props) {
  const f = files[index];
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
      if (e.key === "ArrowRight" && index < files.length - 1) onIndex(index + 1);
      if (e.key === "ArrowLeft" && index > 0) onIndex(index - 1);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [index, files.length, onClose, onIndex]);
  if (!f) return null;
  return (
    <div className="viewer" onClick={onClose}>
      <div className="viewer-stage" onClick={(e) => e.stopPropagation()}>
        {f.kind === "video" ? (
          <video key={f.url} src={f.url} controls autoPlay poster={undefined} />
        ) : f.kind === "audio" ? (
          <audio key={f.url} src={f.url} controls autoPlay />
        ) : (
          <Thumb key={f.url} url={f.url} thumbhash={f.thumbhash} direct className="viewer-img" />
        )}
      </div>
      <div className="viewer-bar" onClick={(e) => e.stopPropagation()}>
        <button disabled={index === 0} onClick={() => onIndex(index - 1)}>
          ‹ Prev
        </button>
        <span>
          {index + 1} / {files.length} · {f.name}
        </span>
        <button disabled={index >= files.length - 1} onClick={() => onIndex(index + 1)}>
          Next ›
        </button>
        <button onClick={onClose}>Close</button>
      </div>
    </div>
  );
}
