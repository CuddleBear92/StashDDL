import type { ActivityJob } from "../lib/api";
import { formatBytes } from "../lib/media";
import { formatRate } from "../lib/status";

/** Keep the same units and phase handling in the archive row and Activity. */
export function ArchiveJobProgress({ job, showPhase = true }: { job: ActivityJob; showPhase?: boolean }) {
  const archive = job.archive;
  if (!archive || archive.phase === "Queued") return null;
  const unpacking = archive.phase === "Unpacking";
  const thumbnails = archive.phase === "Generating thumbnails";
  const total = unpacking ? archive.unpackedBytes : thumbnails ? job.total : 0;
  const done = unpacking ? archive.bytesWritten : job.done;
  const bytes = unpacking && (done > 0 || total > 0)
    ? `${formatBytes(done)}${total > 0 ? ` / ${formatBytes(total)}` : ""}`
    : "";
  const speed = unpacking && archive.bytesPerSecond > 0 ? formatRate(archive.bytesPerSecond, false) : "";
  const count = thumbnails && total > 0 ? `${done.toLocaleString()} / ${total.toLocaleString()} files` : "";
  const metrics = [bytes, speed, count].filter(Boolean).join(" · ");
  const caption = [showPhase ? archive.phase : "", metrics].filter(Boolean).join(" · ");
  return (
    <>
      <progress aria-label={archive.phase} aria-valuetext={metrics || undefined}
        value={total > 0 ? Math.min(done, total) : undefined} max={total || undefined} />
      {caption && <span className="muted small"> {caption}</span>}
    </>
  );
}
