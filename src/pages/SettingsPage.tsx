import { useEffect, useState } from "react";
import { ask } from "../lib/ask";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { open } from "@tauri-apps/plugin-dialog";
import { getVersion } from "@tauri-apps/api/app";
import { api, type Settings } from "../lib/api";
import { useSites } from "../lib/site";
import { formatBytes } from "../lib/media";
import { notify } from "../components/Toasts";
import { SitesCard } from "../components/SitesCard";

export function SettingsPage() {
  const qc = useQueryClient();
  const sites = useSites();
  const saved = useQuery({ queryKey: ["settings"], queryFn: api.settings });
  const cache = useQuery({ queryKey: ["cacheInfo"], queryFn: api.cacheInfo });
  const version = useQuery({ queryKey: ["appVersion"], queryFn: getVersion, staleTime: Infinity });
  const storage = useQuery({ queryKey: ["storageInfo"], queryFn: api.storageInfo });
  const switchMode = useMutation({
    mutationFn: (portable: boolean) => api.setPortable(portable),
    onError: (e) => notify(String(e), "err"),
  });
  const [s, setS] = useState<Settings | null>(null);
  useEffect(() => {
    if (saved.data && !s) setS(saved.data);
  }, [saved.data, s]);

  const save = useMutation({
    mutationFn: (v: Settings) => api.saveSettings(v),
    onSuccess: (v) => {
      qc.setQueryData(["settings"], v);
      qc.invalidateQueries({ queryKey: ["storageInfo"] });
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
        {storage.data && storage.data.downloadRoot !== s.downloadRoot && (
          <div className="muted small">
            Resolves to <code>{storage.data.downloadRoot}</code>
          </div>
        )}
        <div className="preview">
          <span className="muted small">Example:</span> <code>{preview}</code>
        </div>
        <label className="check">
          <input type="checkbox" checked={s.writeMetadata} onChange={(e) => set("writeMetadata", e.target.checked)} />
          Save post text and metadata as <code>post.json</code> next to the files
        </label>
        <label className="check">
          <input type="checkbox" checked={s.writeLinkFiles} onChange={(e) => set("writeLinkFiles", e.target.checked)} />
          Put a link file in each post and creator folder (named by its ID) that opens it in StashDDL
        </label>
        <label className="check">
          <input type="checkbox" checked={s.downloadExternalLinks} onChange={(e) => set("downloadExternalLinks", e.target.checked)} />
          Also download files a post links to on MEGA, Google Drive, catbox, pixeldrain, Dropbox and RedGifs
        </label>
        <label className="check" title="Only when the file names are the same apart from the resolution (1080p, 4K, 720p, 2160p, UHD...) and the videos are the same length">
          <input type="checkbox" checked={s.skipLowerResolutions} onChange={(e) => set("skipLowerResolutions", e.target.checked)} />
          Skip lower resolutions when a post has the same video in a higher one (e.g. 1080p next to 4K)
        </label>
      </section>

      <section className="card">
        <h2>Downloads &amp; sync</h2>
        <label>
          Parallel downloads
          <input type="number" min={1} max={16} value={s.maxConcurrentDownloads} onChange={(e) => set("maxConcurrentDownloads", +e.target.value)} />
        </label>
        <label title="For all downloads together. Running downloads slow down (or speed up) as soon as you save.">
          Download speed limit
          <span className="row gap">
            <input
              type="number"
              min={0}
              step="any"
              style={{ width: 90 }}
              value={s.speedLimit || ""}
              placeholder="No limit"
              onChange={(e) => set("speedLimit", Math.max(0, +e.target.value || 0))}
            />
            <select value={s.speedLimitUnit} onChange={(e) => set("speedLimitUnit", e.target.value as Settings["speedLimitUnit"])}>
              <option value="MB/s">MB/s (megabytes)</option>
              <option value="Mbit/s">Mbit/s (megabits)</option>
            </select>
            <span className="muted small">empty or 0 = no limit</span>
          </span>
        </label>
        <label title="Each creator has its own last-checked time, so restarting or updating the app doesn't check them all again">
          Check each followed creator for new posts every
          <IntervalInput hours={s.checkIntervalHours} onChange={(h) => set("checkIntervalHours", h)} />
        </label>
        <label className="check">
          <input type="checkbox" checked={s.checkAllOnStartup} onChange={(e) => set("checkAllOnStartup", e.target.checked)} />
          Also check all followed creators every time the app starts
        </label>
      </section>

      <SitesCard s={s} set={set} />

      <section className="card">
        <h2>Site favorites</h2>
        <p className="muted small">
          Favorites and bookmarks are read from every site you're logged in to (Accounts page) and listed under My
          creators → ★ Site favorites.
        </p>
        <label>
          Re-read favorites every (hours)
          <input type="number" min={1} max={168} value={s.favoritesRefreshHours} onChange={(e) => set("favoritesRefreshHours", +e.target.value)} />
        </label>
        <label className="check">
          <input type="checkbox" checked={s.autoFollowFavorites} onChange={(e) => set("autoFollowFavorites", e.target.checked)} />
          Automatically follow creators I favorite on a site
        </label>
        <label className="check" style={{ marginLeft: 24 }}>
          <input
            type="checkbox"
            disabled={!s.autoFollowFavorites}
            checked={s.autoFollowBackfill}
            onChange={(e) => set("autoFollowBackfill", e.target.checked)}
          />
          …and download their existing posts too (can be very large)
        </label>
        <label className="check">
          <input
            type="checkbox"
            checked={s.autoDownloadFavoritePosts}
            onChange={(e) => set("autoDownloadFavoritePosts", e.target.checked)}
          />
          Automatically download posts I favorite on a site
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
        <h2>Updates</h2>
        <p className="muted small">StashDDL {version.data ? `v${version.data}` : ""}</p>
        <label className="check">
          <input type="checkbox" checked={s.autoCheckUpdates} onChange={(e) => set("autoCheckUpdates", e.target.checked)} />
          Check for new versions automatically, and show release builds in progress on GitHub
        </label>
        <label className="check">
          <input
            type="checkbox"
            checked={s.autoInstallUpdates}
            disabled={!s.autoCheckUpdates}
            onChange={(e) => set("autoInstallUpdates", e.target.checked)}
          />
          Install new versions as soon as they're ready
        </label>
        <p className="muted small">
          The app then updates by itself, also while you're away: it downloads the new version, lets running downloads
          finish (no new ones start meanwhile), and restarts. Interrupted downloads resume after the restart. The same
          switch is in the sidebar while a new version is being built.
        </p>
        <p className="muted small">
          To check right away, click the version number at the bottom of the sidebar (middle-click it to open the
          GitHub page).
        </p>
      </section>

      <section className="card">
        <h2>Storage</h2>
        {storage.data && (
          <>
            <p>
              {storage.data.portable ? (
                <>
                  <b>Portable mode.</b> The database, settings and caches are stored beside the app, so you can
                  move or copy the whole folder. Relative download folders are resolved from there too.
                </>
              ) : (
                <>
                  <b>Installed mode.</b> The database, settings and caches are in your system's app-data folder.
                </>
              )}
            </p>
            <div className="muted small">
              Data folder: <code>{storage.data.data}</code>
            </div>
            <div className="muted small">
              App folder: <code>{storage.data.appDir}</code>
            </div>
            <div className="row gap">
              <button
                className="btn"
                disabled={switchMode.isPending}
                onClick={async () =>
                  await ask(
                    storage.data!.portable
                      ? "Copy your library and settings to the system app-data folder and restart? The portable data folder is left in place."
                      : "Copy your library and settings next to the app and restart in portable mode? This creates a 'portable' file and a 'StashDDL-data' folder beside the app.",
                  ) && switchMode.mutate(!storage.data!.portable)
                }
              >
                {storage.data.portable ? "Switch to installed mode…" : "Switch to portable mode…"}
              </button>
            </div>
            <p className="muted small">
              Tip: putting an empty file named <code>portable</code> next to the app before the first start also
              makes it portable.
            </p>
          </>
        )}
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
        <button className="btn ghost" onClick={async () => await ask("Clear the thumbnail and API caches?") && clear.mutate()}>
          Clear cache
        </button>
      </section>
    </div>
  );
}

/** A number of hours, entered as hours or days. */
function IntervalInput({ hours, onChange }: { hours: number; onChange: (hours: number) => void }) {
  const [unit, setUnit] = useState<"hours" | "days">(hours % 24 === 0 ? "days" : "hours");
  const per = unit === "days" ? 24 : 1;
  const value = Math.max(1, Math.round(hours / per));
  return (
    <span className="row gap">
      <input type="number" min={1} value={value} style={{ width: 80 }} onChange={(e) => onChange(Math.max(1, +e.target.value || 1) * per)} />
      <select
        value={unit}
        onChange={(e) => {
          const u = e.target.value as "hours" | "days";
          setUnit(u);
          onChange(value * (u === "days" ? 24 : 1));
        }}
      >
        <option value="hours">{value === 1 ? "hour" : "hours"}</option>
        <option value="days">{value === 1 ? "day" : "days"}</option>
      </select>
    </span>
  );
}
