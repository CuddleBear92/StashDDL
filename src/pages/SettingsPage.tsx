import { useEffect, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { open } from "@tauri-apps/plugin-dialog";
import { api, type Settings } from "../lib/api";
import { useSites } from "../lib/site";
import { formatBytes } from "../lib/media";
import { notify } from "../components/Toasts";

export function SettingsPage() {
  const qc = useQueryClient();
  const sites = useSites();
  const saved = useQuery({ queryKey: ["settings"], queryFn: api.settings });
  const cache = useQuery({ queryKey: ["cacheInfo"], queryFn: api.cacheInfo });
  const [s, setS] = useState<Settings | null>(null);
  useEffect(() => {
    if (saved.data && !s) setS(saved.data);
  }, [saved.data, s]);

  const save = useMutation({
    mutationFn: (v: Settings) => api.saveSettings(v),
    onSuccess: (v) => {
      qc.setQueryData(["settings"], v);
      qc.invalidateQueries({ queryKey: ["sites"] });
      setS(v);
      notify("Settings saved");
    },
    onError: (e) => notify(String(e), "err"),
  });
  const clear = useMutation({ mutationFn: api.clearCache, onSuccess: () => cache.refetch() });

  if (!s) return <div className="page muted">Loading…</div>;
  const set = <K extends keyof Settings>(k: K, v: Settings[K]) => setS({ ...s, [k]: v });
  const sep = s.downloadRoot.includes("\\") ? "\\" : "/";
  const preview = [
    s.downloadRoot,
    s.creatorTemplate.replace("{site}", "kemono").replace("{service}", "patreon").replace("{creator}", "Some Artist").replace("{creator_id}", "12345"),
    s.postTemplate
      .replace("{date}", "2026-01-07")
      .replace("{year}", "2026")
      .replace("{month}", "01")
      .replace("{title}", "Post title")
      .replace("{post_id}", "98765"),
    s.fileTemplate
      .replace("{index}", "01")
      .replace("{filename}", "image.png")
      .replace("{stem}", "image")
      .replace("{ext}", "png")
      .replace("{post_id}", "98765")
      .replace("{date}", "2026-01-07")
      .replace("{title}", "Post title")
      .replace("{hash}", "5eed0642…"),
  ]
    .filter(Boolean)
    .join(sep);

  return (
    <div className="page settings">
      <header className="page-head row between">
        <h1>Settings</h1>
        <button className="btn primary" onClick={() => save.mutate(s)} disabled={save.isPending}>
          Save
        </button>
      </header>

      <section className="card">
        <h2>Download location</h2>
        <div className="row gap">
          <input className="grow" value={s.downloadRoot} onChange={(e) => set("downloadRoot", e.target.value)} />
          <button
            className="btn"
            onClick={async () => {
              const dir = await open({ directory: true, defaultPath: s.downloadRoot });
              if (typeof dir === "string") set("downloadRoot", dir);
            }}
          >
            Browse…
          </button>
        </div>
        <label>
          Creator folder <span className="muted small">{"{site} {service} {creator} {creator_id}"}</span>
          <input value={s.creatorTemplate} onChange={(e) => set("creatorTemplate", e.target.value)} />
        </label>
        <label>
          Post folder <span className="muted small">{"{date} {year} {month} {title} {post_id}"}. Leave empty to put files directly in the creator folder.</span>
          <input value={s.postTemplate} onChange={(e) => set("postTemplate", e.target.value)} />
        </label>
        <label>
          File name <span className="muted small">{"{index} {filename} {stem} {ext} {post_id} {date} {title} {hash}"}</span>
          <input value={s.fileTemplate} onChange={(e) => set("fileTemplate", e.target.value)} />
        </label>
        <div className="preview">
          <span className="muted small">Example:</span> <code>{preview}</code>
        </div>
        <label className="check">
          <input type="checkbox" checked={s.writeMetadata} onChange={(e) => set("writeMetadata", e.target.checked)} />
          Save post text and metadata as <code>post.json</code> next to the files
        </label>
      </section>

      <section className="card">
        <h2>Downloads &amp; sync</h2>
        <label>
          Parallel downloads
          <input type="number" min={1} max={16} value={s.maxConcurrentDownloads} onChange={(e) => set("maxConcurrentDownloads", +e.target.value)} />
        </label>
        <label>
          Check followed creators every (minutes)
          <input type="number" min={5} value={s.syncIntervalMinutes} onChange={(e) => set("syncIntervalMinutes", +e.target.value)} />
        </label>
        <label className="check">
          <input type="checkbox" checked={s.syncOnStartup} onChange={(e) => set("syncOnStartup", e.target.checked)} />
          Check all followed creators when the app starts
        </label>
        <label>
          Minimum delay between API requests per site (ms)
          <input type="number" min={50} value={s.apiMinIntervalMs} onChange={(e) => set("apiMinIntervalMs", +e.target.value)} />
        </label>
      </section>

      <section className="card">
        <h2>Site addresses</h2>
        <p className="muted small">These sites change domains now and then. Override the address here if one moves.</p>
        {sites.data?.map((site) => (
          <label key={site.id}>
            {site.label}
            <input
              placeholder={site.baseUrl}
              value={s.baseUrls[site.id] ?? ""}
              onChange={(e) => set("baseUrls", { ...s.baseUrls, [site.id]: e.target.value })}
            />
          </label>
        ))}
      </section>

      <section className="card">
        <h2>Cache</h2>
        <p className="muted small">
          Thumbnails: {formatBytes(cache.data?.thumbBytes)} in <code>{cache.data?.thumbsDir}</code>
        </p>
        <label>
          Thumbnail cache limit (MB)
          <input type="number" min={100} value={s.thumbCacheMb} onChange={(e) => set("thumbCacheMb", +e.target.value)} />
        </label>
        <button className="btn ghost" onClick={() => confirm("Clear the thumbnail and API caches?") && clear.mutate()}>
          Clear cache
        </button>
      </section>
    </div>
  );
}
