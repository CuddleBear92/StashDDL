import { useId, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, type BooruKey } from "../lib/api";

const MAX_IDS = 10_000;
const integer = (text: string) => /^\d+$/.test(text) ? Number(text) : NaN;

export function BooruGapCheck({ label }: { label: (site: BooruKey) => string }) {
  const qc = useQueryClient();
  const id = useId();
  const [open, setOpen] = useState(false);
  const [site, setSite] = useState("");
  const [first, setFirst] = useState("");
  const [last, setLast] = useState("");
  const [validation, setValidation] = useState("");
  const fill = useQuery({
    queryKey: ["booruFill"],
    queryFn: api.booruFillStatus,
    enabled: open,
    refetchInterval: open ? 10_000 : false,
  });
  const sites = fill.data?.auditSites ?? [];
  const audits = fill.data?.audits ?? [];
  const selected = sites.includes(site) ? site : sites[0];
  const queue = useMutation({
    mutationFn: api.queueBooruGapCheck,
    onSuccess: () => qc.invalidateQueries({ queryKey: ["booruFill"] }),
  });

  const clearMessage = () => {
    setValidation("");
    if (!queue.isPending) queue.reset();
  };
  const submit = (e: React.FormEvent) => {
    e.preventDefault();
    clearMessage();
    if (!selected || queue.isPending) return;
    const lowId = integer(first.trim());
    const highId = integer(last.trim());
    if (!Number.isSafeInteger(lowId) || lowId < 1 || !Number.isSafeInteger(highId) || highId < 1) {
      setValidation("Enter positive whole numbers for both post IDs.");
    } else if (highId < lowId) {
      setValidation("Last post ID must be at least the first post ID.");
    } else if (highId - lowId >= MAX_IDS) {
      setValidation(`Pick a range of at most ${MAX_IDS.toLocaleString()} IDs, including both endpoints.`);
    } else {
      queue.mutate({ booru: selected, lowId, highId });
    }
  };
  return (
    <details className="booru-gap-check" onToggle={(e) => setOpen(e.currentTarget.open)}>
      <summary>Check older ID range{audits.length > 0 && <span className="small muted"> · {audits.length} pending</span>}</summary>
      <p className="small muted" id={`${id}-help`}>
        Check up to {MAX_IDS.toLocaleString()} IDs on one site at the regular background pace. This checks posts the site
        lists, not every ID. It caches post details, not media files, and doesn't rewind the regular crawl.
      </p>
      {fill.isError ? (
        <p className="small">Couldn't check which sites support these requests. <button type="button" className="link" onClick={() => fill.refetch()}>Try again</button></p>
      ) : fill.isPending ? (
        <p className="small muted">Checking eligible sites…</p>
      ) : !selected ? (
        <p className="small muted">No eligible sites. Turn on background cache fill for a supported site and save your settings.</p>
      ) : (
        <form onSubmit={submit} aria-describedby={`${id}-help`}>
          <div className="booru-gap-fields">
            <label>
              Booru
              <select aria-label="Booru" value={selected} disabled={queue.isPending} onChange={(e) => { setSite(e.target.value); clearMessage(); }}>
                {sites.map((key) => <option key={key} value={key}>{label(key)}</option>)}
              </select>
            </label>
            <label>
              First post ID
              <input value={first} inputMode="numeric" spellCheck={false} autoComplete="off" disabled={queue.isPending}
                aria-invalid={!!validation} onChange={(e) => { setFirst(e.target.value); clearMessage(); }} />
            </label>
            <label>
              Last post ID
              <input value={last} inputMode="numeric" spellCheck={false} autoComplete="off" disabled={queue.isPending}
                aria-invalid={!!validation} onChange={(e) => { setLast(e.target.value); clearMessage(); }} />
            </label>
            <button type="submit" className="btn small" disabled={queue.isPending}>
              {queue.isPending ? "Queueing…" : "Queue range check"}
            </button>
          </div>
          {(validation || queue.error) && <p className="small err" role="alert">{validation || String(queue.error)}</p>}
          {queue.isSuccess && <p className="small" role="status">
            Range added to the queue. Queued range checks use idle crawl pacing.
          </p>}
        </form>
      )}
      {audits.length > 0 && (
        <ul className="booru-gap-queue small muted" aria-label="Pending range checks">
          {audits.map((a) => <li key={`${a.booru}:${a.lowId}:${a.highId}`}>
            {label(a.booru)} · {a.lowId.toLocaleString()}–{a.highId.toLocaleString()}
            {a.nextBelow <= a.highId && a.nextBelow > a.lowId ? ` · Next page below ID ${a.nextBelow.toLocaleString()}` : ""}
          </li>)}
        </ul>
      )}
    </details>
  );
}
