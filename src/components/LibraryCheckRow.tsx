import { useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { api, type LibraryCheck } from "../lib/api";
import { useTauriEvent } from "../lib/events";
import { notify } from "./Toasts";
import { UsageBar } from "./UsageBar";

/**
 * "Check files on disk": the library is the record of what's downloaded, so
 * the download folder isn't read to show it. This looks at every file once,
 * on request: notes files deleted or moved outside The Argonaut (and ones that are
 * back) and fills in sizes, dimensions and durations.
 */
export function LibraryCheckRow() {
  const qc = useQueryClient();
  const [hash, setHash] = useState(false);
  const status = useQuery({ queryKey: ["libraryCheck"], queryFn: api.libraryCheckStatus });
  useTauriEvent<LibraryCheck>("library-check", (p) => {
    qc.setQueryData(["libraryCheck"], p);
    if (!p.running) {
      if (p.error) notify(`File check: ${p.error}`, "err");
      else
        notify(
          `Checked ${p.checked.toLocaleString()} files: ${p.missing} gone, ${p.restored} back, ${p.filled} with details filled in, ${p.found} found in the folder and taken in${p.unreadable ? `, ${p.unreadable} couldn't be read (left as they were)` : ""}`,
        );
    }
  });
  const c = status.data;
  return (
    <div className="col gap-s">
      <div className="row gap wrap">
        {c?.running ? (
          <button className="btn small" onClick={() => api.cancelLibraryCheck()}>
            Stop checking
          </button>
        ) : (
          <button
            className="btn small"
            onClick={() =>
              api
                .checkLibraryFiles(hash)
                .then((p) => qc.setQueryData(["libraryCheck"], p))
                .catch((e) => notify(String(e), "err"))
            }
            title="Look at every downloaded file in the download folder once"
          >
            Check files on disk
          </button>
        )}
        <label className="check small" title="Reads each such file in full: slow over a network drive">
          <input type="checkbox" checked={hash} disabled={c?.running} onChange={(e) => setHash(e.target.checked)} />
          Also work out missing hashes
        </label>
      </div>
      {c?.running ? (
        <div className="move-progress">
          <UsageBar total={c.total} parts={[{ label: "checked", bytes: c.checked, tone: "accent" }]} />
          <span className="muted small">
            Checking files… {c.checked.toLocaleString()} of {c.total.toLocaleString()} ({c.missing} gone, {c.restored} back,{" "}
            {c.filled} filled in{c.found ? `, ${c.found} taken in` : ""})
          </span>
        </div>
      ) : (
        <span className="muted small">
          What's downloaded is kept in The Argonaut's database, so posts and creator pages don't read the download folder (slow on a
          NAS). Run this after deleting or moving files outside The Argonaut, or to fill in sizes, dimensions and durations of older
          downloads (also in their post.json). It also takes in files already in the folder that The Argonaut doesn't know about
          (from earlier versions, another folder pattern or another site's copy of the post), so they count as downloaded.
        </span>
      )}
    </div>
  );
}
