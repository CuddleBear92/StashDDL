import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api } from "../lib/api";
import { ask } from "../lib/ask";
import { notify } from "./Toasts";

const key = ["libraryVerification"] as const;

export function LibraryVerifyCard() {
  const qc = useQueryClient();
  const status = useQuery({
    queryKey: key,
    queryFn: api.libraryVerifyStatus,
    refetchInterval: (query) => query.state.data?.running || query.state.data?.repairing ? 750 : false,
  });
  const v = status.data;
  const start = useMutation({
    mutationFn: api.startLibraryVerify,
    onSuccess: (value) => qc.setQueryData(key, value),
    onError: (error) => notify(String(error), "err"),
  });
  const stop = useMutation({ mutationFn: api.cancelLibraryVerify, onError: (error) => notify(String(error), "err") });
  const repair = useMutation({
    mutationFn: api.repairLibraryMismatches,
    onSuccess: ({ queued, skipped, failed }) => notify(
      String(queued) + " replacement downloads queued, " + String(skipped) + " skipped, " + String(failed) + " could not be queued."
    ),
    onError: (error) => notify(String(error), "err"),
    onSettled: () => qc.invalidateQueries({ queryKey: key }),
  });
  const enqueue = async () => {
    if (v && await ask("Check " + v.repairable + " mismatched file records again and queue eligible replacements? The existing files are preserved.")) {
      repair.mutate(v.runId);
    }
  };
  return (
    <section className="card">
      <h2>Verify library</h2>
      <p className="muted small">Re-read saved files and indexed extracted files and compare their SHA-256 with the saved hash. The scan does not change any files. It can take a while on a NAS.</p>
      <div className="row gap wrap">
        {v?.running ? (
          <button className="btn" disabled={stop.isPending} onClick={() => stop.mutate()}>Stop verification</button>
        ) : (
          <button className="btn" disabled={start.isPending || repair.isPending || v?.repairing} onClick={() => start.mutate()}>
            Verify file hashes
          </button>
        )}
        {v && v.repairable > 0 && !v.running && (
          <button className="btn" disabled={repair.isPending || v.repairing || start.isPending} onClick={enqueue}>
            {repair.isPending || v.repairing ? "Checking before queueing…" : "Queue replacement downloads…"}
          </button>
        )}
      </div>
      {status.isError && <p className="error">Could not read verification status: {String(status.error)}</p>}
      {v && v.runId > 0 && (
        <div className="col gap-s">
          {v.running && (
            <progress
              className="library-verify-progress"
              aria-label="Verify library progress"
              aria-valuetext={v.total > 0 ? `${v.checked.toLocaleString()} of ${v.total.toLocaleString()} files checked` : undefined}
              max={v.total || 1}
              value={v.total > 0 ? Math.min(v.checked, v.total) : undefined}
            />
          )}
          <div className="muted small" aria-live="polite">
            {v.running ? "Verifying…" : v.cancelled ? "Stopped." : v.error ? "Stopped early." : "Scan finished."}{" "}
            {v.checked.toLocaleString()} checked / {v.total.toLocaleString()} counted. {v.matched.toLocaleString()} match, {v.mismatched.toLocaleString()} differ, {v.missing.toLocaleString()} not found locally, {v.unreadable.toLocaleString()} unreadable or outside the library, {v.unverified.toLocaleString()} with no saved hash, {v.changed.toLocaleString()} changed during the scan.
          </div>
          {v.error && <p className="error">{v.error}</p>}
          {v.archiveMismatched > 0 && <p className="muted small">{v.archiveMismatched} mismatched extracted files need the original archive; this action does not re-extract them.</p>}
          {v.examples.length > 0 && (
            <details>
              <summary>Mismatched paths{v.mismatched > v.examples.length ? " (first " + v.examples.length + ")" : ""}</summary>
              <ul>{v.examples.map((path, index) => <li key={index + ":" + path}><code style={{ overflowWrap: "anywhere" }}>{path}</code></li>)}</ul>
            </details>
          )}
        </div>
      )}
    </section>
  );
}
