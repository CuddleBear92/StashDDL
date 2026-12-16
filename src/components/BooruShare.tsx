import { useIsMutating, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { open } from "@tauri-apps/plugin-dialog";
import { api, type BooruPackInfo } from "../lib/api";
import { formatBytes, formatRelative } from "../lib/media";
import { notify } from "./Toasts";
import { useStatusSnapshot } from "../lib/status";
import { StatusJobs } from "./StatusPanel";

const exportKey = ["exportBooruCache"];

/**
 * Settings → Boorus: the shared booru cache. Someone who filled their cache
 * exports it (one set of files for both per-booru and all-booru downloads) to
 * the repository's booru-cache folder; everyone else downloads the packs
 * here instead of paging through the boorus themselves.
 */
export function BooruShare() {
  const qc = useQueryClient();
  const st = useQuery({ queryKey: ["booruShare"], queryFn: api.booruShareStatus, staleTime: 10 * 60_000 });
  const dl = useMutation({
    mutationFn: (booru: string | null) => api.downloadBooruPack(booru),
    onSuccess: (n) => {
      notify(`Shared booru cache: ${n.toLocaleString()} new posts added`);
      qc.invalidateQueries({ queryKey: ["booruShare"] });
      qc.invalidateQueries({ queryKey: ["booruFill"] });
    },
    onError: (e) => notify(String(e), "err"),
  });
  const exporting = useIsMutating({ mutationKey: exportKey }) > 0;
  const snapshot = useStatusSnapshot(exporting).data;
  const exportJobs = exporting ? snapshot?.jobs.filter((j) => j.kind === "booru-export") ?? [] : [];
  const exp = useMutation({
    mutationKey: exportKey,
    mutationFn: async () => {
      const dir = await open({ directory: true, title: "The booru-cache folder of your StashDDL checkout" });
      if (!dir || Array.isArray(dir)) return null;
      notify("Exporting the booru cache…");
      return api.exportBooruCache(dir);
    },
    onSuccess: (m) => {
      if (!m) return;
      const all = m.packs.find((p) => p.booru == null);
      const bytes = all?.files.reduce((a, f) => a + f.bytes, 0) ?? 0;
      const files = all?.files.length ?? 0;
      notify(`Exported ${all?.posts.toLocaleString() ?? 0} posts in ${files} file${files === 1 ? "" : "s"} (${formatBytes(bytes)} total)`);
    },
    onError: (e) => notify(String(e), "err"),
  });
  const s = st.data;
  const m = s?.manifest;
  const size = (p: BooruPackInfo) => p.files.reduce((a, f) => a + f.bytes, 0);
  const installed = new Set(s?.installed);
  const have = (p: BooruPackInfo) => p.files.every((f) => installed.has(f.file));
  const remaining = (p: BooruPackInfo) => p.files.filter((f) => !installed.has(f.file)).reduce((a, f) => a + f.bytes, 0);
  const local = (p: BooruPackInfo) =>
    p.booru ? (s?.local[p.booru] ?? 0) : Object.values(s?.local ?? {}).reduce((a, n) => a + n, 0);
  const all = m?.packs.find((p) => p.booru == null);
  const missing = all ? Math.max(0, all.posts - local(all)) : 0;
  return (
    <div className="booru-share">
      <h3>Shared booru cache</h3>
      <p className="small muted">
        Posts, MD5s and tags others have cached, to download instead of paging through the boorus yourself. Adding a pack
        only fills in what's missing here.
      </p>
      {st.isLoading && <div className="small muted">Checking what's published…</div>}
      {s?.error && <div className="small muted">{s.error}</div>}
      {m && all && (
        <>
          <div className={`small${missing > 10_000 && !have(all) ? " notice" : ""}`}>
            Published {formatRelative(m.exported)}: {all.posts.toLocaleString()} posts on {m.packs.length - 1} boorus (
            {formatBytes(size(all))}).{" "}
            {have(all)
              ? "Added here."
              : missing > 0
                ? `About ${missing.toLocaleString()} more than you have.`
                : "You have about as many already."}{" "}
            {!have(all) && (
              <button className="btn small" disabled={dl.isPending} onClick={() => dl.mutate(null)}>
                {dl.isPending && dl.variables == null ? "Adding…" : `Add every booru (${formatBytes(remaining(all))})`}
              </button>
            )}
          </div>
          <details>
            <summary className="small muted">One booru at a time</summary>
            <table className="table small">
              <tbody>
                {m.packs
                  .filter((p) => p.booru != null)
                  .map((p) => (
                    <tr key={p.booru}>
                      <td>{p.label}</td>
                      <td className="muted">
                        {p.posts.toLocaleString()} posts · {formatBytes(size(p))} · {local(p).toLocaleString()} here
                      </td>
                      <td>
                        {have(p) ? (
                          <span className="muted">added</span>
                        ) : (
                          <button className="btn small" disabled={dl.isPending} onClick={() => dl.mutate(p.booru)}>
                            {dl.isPending && dl.variables === p.booru ? "Adding…" : "Add"}
                          </button>
                        )}
                      </td>
                    </tr>
                  ))}
              </tbody>
            </table>
          </details>
        </>
      )}
      <div className="row gap">
        <button className="btn small" onClick={() => st.refetch()} disabled={st.isFetching}>
          Check again
        </button>
        <button
          className="btn small"
          disabled={exporting}
          title="Writes manifest-v2.json and cache files. Pick the same folder on later exports to reuse unchanged files. Older packs are left alone."
          onClick={() => exp.mutate()}
        >
          {exporting ? "Exporting…" : "Export for sharing…"}
        </button>
      </div>
      <StatusJobs jobs={exportJobs} />
    </div>
  );
}
