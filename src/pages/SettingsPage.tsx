import { hydrusStatusQuery, appVersionQuery, diskUsageQuery, storageInfoQuery } from "../lib/status";
import { DatabaseLayoutLabel, OptimizeDatabaseButton } from "../components/DatabaseOptimization";
import { LocalHydrusWhilePaused } from "../components/NetworkPause";
import { TagRulesPanel } from "../components/TagRulesPanel";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { ask } from "../lib/ask";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { open, save as saveDialog } from "@tauri-apps/plugin-dialog";
import { api, type BooruAccount, type BooruKey, type CleanupPlan, type DiskUsage, type HydrusClient, type HydrusStatus, type MoveProgress, type Settings } from "../lib/api";
import { HydrusDot, STATE_LABEL } from "../components/HydrusLights";
import { HydrusPicker } from "../components/HydrusPicker";
import { useSites } from "../lib/site";
import { DATE_FORMATS, formatBytes, type DateFormat } from "../lib/media";
import { notify } from "../components/Toasts";
import { SitesCard } from "../components/SitesCard";
import { SourcesCard, UnsupportedHostsCard } from "../components/SourcesCard";
import { UsageBar } from "../components/UsageBar";
import { HydrusConfigs, HydrusPageOption } from "../components/HydrusConfigs";
import { ReportsPanel } from "../components/ReportsPanel";
import { PreviewPostsPanel } from "../components/PreviewPostsPanel";
import { LogOverlay } from "../components/LogOverlay";
import { ShortcutsCard } from "../components/ShortcutsCard";
import { HydrusTagRules } from "../components/HydrusTagRules";
import { useTauriEvent } from "../lib/events";
import { LibraryCheckRow } from "../components/LibraryCheckRow";
import { LibraryVerifyCard } from "../components/LibraryVerifyCard";
import { useLocation } from "react-router-dom";
import hydrusLogo from "../assets/hydrus.svg";
import { BoorusCard } from "../components/Boorus";
import { AccountsSettings } from "./AccountsPage";
import { SharedCacheSettings } from "./SharedCacheSettings";
import { SavedCredentialField } from "../components/SavedCredential";

const TABS = [
  { id: "library", label: "Library & files" },
  { id: "downloading", label: "Downloading" },
  { id: "following", label: "Following" },
  { id: "sites", label: "Sites & network" },
  { id: "accounts", label: "Accounts" },
  { id: "tags", label: "Tag rules" },
  { id: "hydrus", label: "Hydrus Network", icon: hydrusLogo },
  { id: "boorus", label: "Boorus" },
  { id: "shared-cache", label: "Shared Cache" },
  { id: "display", label: "User Interface" },
  { id: "shortcuts", label: "Shortcuts" },
  { id: "storage", label: "Storage & cache" },
  { id: "maintenance", label: "Database & maintenance" },
  { id: "updates", label: "Updates & log" },
] as const;
type Tab = (typeof TABS)[number]["id"];

function tabFromHash(hash: string): Tab | null {
  const h = hash.replace(/^#/, "");
  return TABS.some((t) => t.id === h) ? (h as Tab) : null;
}

function storedTab(): Tab {
  try {
    return tabFromHash(localStorage.getItem("settings-tab") ?? "") ?? "library";
  } catch {
    return "library";
  }
}

/** The groups of settings; one shows at a time, or every group's matches
 *  while searching. */
function SettingsNav({
  tab,
  onTab,
  query,
  onQuery,
  hits,
}: {
  tab: Tab;
  onTab: (t: Tab) => void;
  query: string;
  onQuery: (q: string) => void;
  hits: Partial<Record<Tab, number>> | null;
}) {
  const searching = !!query.trim();
  return (
    <nav className="settings-nav">
      <input
        className="settings-search"
        type="search"
        placeholder="Search settings…"
        value={query}
        onChange={(e) => onQuery(e.target.value)}
        onKeyDown={(e) => e.key === "Escape" && query && (e.stopPropagation(), onQuery(""))}
      />
      {TABS.map((t) => {
        const n = searching ? (hits?.[t.id] ?? 0) : null;
        return (
          <button
            key={t.id}
            className={`settings-nav-item${!searching && tab === t.id ? " active" : ""}${n === 0 ? " no-hits" : ""}`}
            onClick={() => {
              onQuery("");
              onTab(t.id);
            }}
            title={searching ? "Show this whole group (clears the search)" : undefined}
          >
            {"icon" in t && <img src={t.icon} alt="" className="settings-nav-icon" />}
            <span className="grow">{t.label}</span>
            {n != null && n > 0 && <span className="settings-nav-hits">{n}</span>}
          </button>
        );
      })}
    </nav>
  );
}

/** One group of settings; while searching, under its name. */
function SettingsGroup({ id, searching, children }: { id: Tab; searching: boolean; children: React.ReactNode }) {
  return (
    <div className="settings-group" data-group={id}>
      {searching && <div className="settings-group-title">{TABS.find((t) => t.id === id)?.label}</div>}
      {children}
    </div>
  );
}

/** Hide the cards in `pane` that don't mention every word of `query`, and
 *  mark the rows that do. Returns the matching cards per group. */
function filterSettings(pane: HTMLElement, query: string): Partial<Record<Tab, number>> {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  const has = (text: string) => words.every((w) => text.includes(w));
  const textOf = (el: Element) => {
    let t = el.textContent ?? "";
    el.querySelectorAll("input, textarea").forEach((i) => {
      t += " " + ((i as HTMLInputElement).placeholder ?? "") + " " + (i.getAttribute("title") ?? "");
    });
    el.querySelectorAll("[title]").forEach((i) => (t += " " + i.getAttribute("title")));
    return t.toLowerCase();
  };
  const hits: Partial<Record<Tab, number>> = {};
  pane.querySelectorAll<HTMLElement>(".settings-group").forEach((g) => {
    let n = 0;
    g.querySelectorAll<HTMLElement>(":scope > .card, :scope > section").forEach((card) => {
      card.querySelectorAll(".search-hit").forEach((el) => el.classList.remove("search-hit"));
      const show = !words.length || has(textOf(card));
      card.classList.toggle("search-miss", !show);
      if (!show || !words.length) return;
      n++;
      // The rows that match, unless the card's own title does.
      const title = card.querySelector("h2");
      if (title && has(textOf(title))) return;
      card.querySelectorAll("label, p, .row, tr, li").forEach((el) => {
        if (el.querySelector(".search-hit")) return;
        if (has(textOf(el)) && !Array.from(el.querySelectorAll("label, p, .row, tr, li")).some((c) => has(textOf(c))))
          el.classList.add("search-hit");
      });
    });
    g.classList.toggle("search-miss", !!words.length && n === 0);
    hits[g.dataset.group as Tab] = n;
  });
  return hits;
}

/** Deep equality of JSON values; object key order doesn't matter. */
function sameValue(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (typeof a !== "object" || typeof b !== "object" || a === null || b === null) return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  const ao = a as Record<string, unknown>;
  const bo = b as Record<string, unknown>;
  const keys = new Set([...Object.keys(ao), ...Object.keys(bo)]);
  for (const k of keys) {
    if (!sameValue(ao[k], bo[k])) return false;
  }
  return true;
}

export function SettingsPage() {
  const qc = useQueryClient();
  const sites = useSites();
  const saved = useQuery({ queryKey: ["settings"], queryFn: api.settings });
  const version = useQuery(appVersionQuery);
  const storage = useQuery(storageInfoQuery);
  const switchMode = useMutation({
    mutationFn: (portable: boolean) => api.setPortable(portable),
    onError: (e) => notify(String(e), "err"),
  });
  const [s, setS] = useState<Settings | null>(null);
  const [showLog, setShowLog] = useState(false);
  const location = useLocation();
  const [tab, setTab] = useState<Tab>(() => tabFromHash(location.hash) ?? storedTab());
  const [query, setQuery] = useState("");
  const [focusBooru, setFocusBooru] = useState<BooruKey | null>(null);
  // A link to a group (e.g. /settings#hydrus from the status lights).
  useEffect(() => {
    const t = tabFromHash(location.hash);
    if (!t) return;
    setQuery("");
    setFocusBooru(null);
    setTab(t);
    document.querySelector("main.content")?.scrollTo({ top: 0 });
  }, [location.hash, location.key]);
  const searching = !!query.trim();
  const show = (t: Tab) => searching || tab === t;
  // Checking cache sizes can scan a large database and thumbnail directory.
  const cache = useQuery({ queryKey: ["cacheInfo"], queryFn: api.cacheInfo, enabled: show("storage") });
  const paneRef = useRef<HTMLDivElement>(null);
  const [hits, setHits] = useState<Partial<Record<Tab, number>> | null>(null);
  // After every render: cards load their data, so match again.
  useLayoutEffect(() => {
    const pane = paneRef.current;
    if (!pane) return;
    const h = searching ? filterSettings(pane, query) : (filterSettings(pane, ""), null);
    setHits((old) => (JSON.stringify(old) === JSON.stringify(h) ? old : h));
  });
  const pickTab = (t: Tab) => {
    setFocusBooru(null);
    setTab(t);
    try {
      localStorage.setItem("settings-tab", t);
    } catch {
      /* not kept */
    }
    document.querySelector("main.content")?.scrollTo({ top: 0 });
  };
  // The settings the form was last in step with. Settings changed elsewhere
  // (the pause button, the update toggle, another card) are taken into the
  // form unless that part was edited here, so they neither show as unsaved
  // changes nor get overwritten by a save.
  const base = useRef<Settings | null>(null);
  useEffect(() => {
    const fresh = saved.data;
    if (!fresh) return;
    if (!s) {
      base.current = fresh;
      setS(fresh);
      return;
    }
    const was = base.current;
    if (!was || was === fresh) return;
    base.current = fresh;
    setS((cur) => {
      if (!cur) return fresh;
      const next = { ...cur } as Record<string, unknown>;
      const f = fresh as unknown as Record<string, unknown>;
      const w = was as unknown as Record<string, unknown>;
      for (const k of Object.keys(f)) {
        if (sameValue(next[k], w[k])) next[k] = f[k];
      }
      return next as unknown as Settings;
    });
  }, [saved.data, s]);

  const save = useMutation({
    mutationFn: (v: Settings) => api.saveSettings(v),
    onSuccess: (v) => {
      qc.setQueryData(["settings"], v);
      qc.invalidateQueries(hydrusStatusQuery);
      qc.invalidateQueries({ queryKey: storageInfoQuery.queryKey });
      qc.invalidateQueries({ queryKey: ["sites"] });
      qc.invalidateQueries({ queryKey: ["booruSites"] });
      qc.invalidateQueries({ queryKey: ["booruAccount"] });
      // Another update channel: another feed and other builds.
      qc.invalidateQueries({ queryKey: ["update"] });
      qc.invalidateQueries({ queryKey: ["buildStatus"] });
      qc.invalidateQueries({ queryKey: ["changelog"] });
      base.current = v;
      setS(v);
      notify("Settings saved");
    },
    onError: (e) => notify(String(e), "err"),
  });
  const clear = useMutation({ mutationFn: api.clearCache, onSuccess: () => cache.refetch() });
  const disk = useQuery(diskUsageQuery);
  // `posts`: rearranging into a new folder pattern (counts are posts).
  const [moving, setMoving] = useState<(MoveProgress & { posts?: boolean }) | null>(null);
  useTauriEvent<MoveProgress>("move-progress", (p) => setMoving((m) => (p.finished ? null : { ...p, posts: m?.posts })));
  // A new download folder: offer to move what's downloaded there.
  const changeRoot = async (dir: string) => {
    const cur = disk.data;
    if (!cur || dir === cur.root) return;
    let target: DiskUsage | null = null;
    try {
      target = await api.diskUsage(dir);
    } catch {
      /* shown as unknown */
    }
    const space = target?.free != null ? `\n\nFree space there: ${formatBytes(target.free)}.` : "";
    let move = false;
    if (cur.libraryFiles > 0) {
      move = await ask(
        `Move your downloads to the new folder?\n\n${cur.libraryFiles.toLocaleString()} files (${formatBytes(cur.libraryBytes)}) from\n${cur.root}\nto\n${dir}${space}\n\nOK moves them (running downloads pause meanwhile and carry on after). Cancel lets you keep them where they are.`,
      );
      if (
        !move &&
        !(await ask(
          `Keep the downloaded files in\n${cur.root}\nand save new downloads to\n${dir}?\n\nFiles already downloaded keep working from where they are.`,
        ))
      )
        return;
    }
    try {
      if (move) setMoving({ doneBytes: 0, totalBytes: cur.libraryBytes, postsDone: 0, postsTotal: 0, postsSkipped: 0, postsSwept: 0, files: 0, conflicts: [], finished: false, error: null });
      const res = await api.changeDownloadRoot(dir, move);
      const fresh = await api.settings();
      qc.setQueryData(["settings"], fresh);
      setS((prev) => (prev ? { ...prev, downloadRoot: fresh.downloadRoot } : fresh));
      notify(
        move
          ? `Moved ${res.files.toLocaleString()} item${res.files === 1 ? "" : "s"} to the new folder${
              res.conflicts.length ? `; ${res.conflicts.length} stayed behind (a file of the same name was already there)` : ""
            }`
          : "New downloads go to the new folder",
      );
    } catch (e) {
      notify(String(e), "err");
    } finally {
      setMoving(null);
      qc.invalidateQueries({ queryKey: diskUsageQuery.queryKey });
      qc.invalidateQueries({ queryKey: storageInfoQuery.queryKey });
    }
  };

  // A new folder pattern: offer to rearrange what's downloaded into it.
  const saveAll = async () => {
    if (!s) return;
    const was = saved.data;
    const changed =
      !!was &&
      (was.creatorTemplate !== s.creatorTemplate || was.postTemplate !== s.postTemplate || was.fileTemplate !== s.fileTemplate);
    const files = disk.data?.libraryFiles ?? 0;
    if (changed && files > 0) {
      const rearrange = await ask(
        `Rearrange your downloads into the new folder pattern?\n\n${files.toLocaleString()} files (${formatBytes(disk.data?.libraryBytes ?? 0)}) are moved and renamed to where the new pattern puts them, with their post.json, link files and extracted archives, and the library follows. Running downloads pause meanwhile and carry on after.\n\nOK rearranges them. Cancel keeps them where they are (new downloads use the new pattern).`,
      );
      if (rearrange && !(await runRearrange(false))) return;
    }
    save.mutate(s);
  };

  // Move everything to where the (saved) pattern puts it: changed, or
  // again to tidy up what an earlier rearranging left behind.
  const runRearrange = async (again: boolean) => {
    if (!s) return false;
    setMoving({ doneBytes: 0, totalBytes: 0, postsDone: 0, postsTotal: 0, postsSkipped: 0, postsSwept: 0, files: 0, conflicts: [], finished: false, error: null, posts: true });
    try {
      const res = await api.relayoutLibrary(s.creatorTemplate, s.postTemplate, s.fileTemplate, again);
      const parts = [
        `Rearranged ${res.postsTotal.toLocaleString()} post${res.postsTotal === 1 ? "" : "s"}`,
        res.postsSwept ? `moved ${res.postsSwept.toLocaleString()} post folder${res.postsSwept === 1 ? "" : "s"} with only post.json or link files` : "",
        res.postsSkipped ? `${res.postsSkipped.toLocaleString()} post${res.postsSkipped === 1 ? "" : "s"} left in place (no stored title or date to place them by)` : "",
        res.conflicts.length ? `${res.conflicts.length} file${res.conflicts.length === 1 ? "" : "s"} stayed where they were (a different file of the same name was already there)` : "",
      ].filter(Boolean);
      notify(parts.join("; "));
      return true;
    } catch (e) {
      notify(String(e), "err");
      return false;
    } finally {
      setMoving(null);
      qc.invalidateQueries({ queryKey: diskUsageQuery.queryKey });
    }
  };

  if (!s) return <div className="page muted">Loading…</div>;
  const dirty = !!saved.data && !sameValue(s, saved.data);
  const set = <K extends keyof Settings>(k: K, v: Settings[K]) => setS({ ...s, [k]: v });
  const setBooru = (key: BooruKey, change: Partial<BooruAccount>) => setS((current) => {
    if (!current) return current;
    const { boorus } = current;
    const account = boorus.sites[key];
    return account ? { ...current, boorus: { ...boorus, sites: { ...boorus.sites, [key]: { ...account, ...change } } } } : current;
  });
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
        <div className="row gap save-bar">
          {dirty && <span className="unsaved-note">Unsaved changes</span>}
          <button className="btn" onClick={() => setShowLog(true)} title="Today's log: what The Argonaut has been doing, with errors and warnings marked">
            Log
          </button>
          <button
            className={`btn primary${dirty ? " pulse" : ""}`}
            onClick={() => void saveAll()}
            disabled={save.isPending || !!moving}
            title={dirty ? "You have changes that aren't saved yet" : "Nothing changed since the last save"}
          >
            Save
          </button>
        </div>
      </header>
      {showLog && <LogOverlay onClose={() => setShowLog(false)} />}

      <div className="settings-layout">
        <SettingsNav tab={tab} onTab={pickTab} query={query} onQuery={setQuery} hits={hits} />
        <div className="settings-pane" ref={paneRef}>
          {searching && hits && !Object.values(hits).some(Boolean) && (
            <div className="card muted">No setting matches “{query.trim()}”.</div>
          )}
          {show("library") && (
            <SettingsGroup id="library" searching={searching}>
            <section className="card">
              <h2>Download location</h2>
              <div className="row gap">
                <input className="grow" value={s.downloadRoot} readOnly title="Use Change… to pick another folder" />
                <button
                  className="btn"
                  disabled={!!moving}
                  onClick={async () => {
                    const dir = await open({ directory: true, defaultPath: disk.data?.root ?? s.downloadRoot });
                    if (typeof dir === "string") await changeRoot(dir);
                  }}
                >
                  Change…
                </button>
              </div>
              {moving ? (
                <div className="move-progress">
                  <UsageBar
                    total={moving.postsTotal || moving.totalBytes}
                    parts={[{ label: "moved", bytes: moving.postsTotal ? moving.postsDone : moving.doneBytes, tone: "accent" }]}
                  />
                  <span className="muted small">
                    {moving.posts || moving.postsTotal
                      ? `Rearranging downloads… ${(moving.postsDone ?? 0).toLocaleString()} of ${(moving.postsTotal ?? 0).toLocaleString()} posts (${formatBytes(moving.doneBytes)} moved).`
                      : `Moving downloads… ${formatBytes(moving.doneBytes)} of ${formatBytes(moving.totalBytes)}.`}{" "}
                    Downloads carry on when it's done, and updates wait for it. If The Argonaut closes, it carries on at the next start.
                  </span>
                </div>
              ) : (
                disk.data && <DriveUsage d={disk.data} />
              )}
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
              <div className="row gap">
                <button
                  className="btn small"
                  disabled={!!moving || (saved.data != null && (saved.data.creatorTemplate !== s.creatorTemplate || saved.data.postTemplate !== s.postTemplate || saved.data.fileTemplate !== s.fileTemplate))}
                  title={
                    saved.data && (saved.data.creatorTemplate !== s.creatorTemplate || saved.data.postTemplate !== s.postTemplate || saved.data.fileTemplate !== s.fileTemplate)
                      ? "Save the new pattern first: saving offers to rearrange"
                      : "Move whatever isn't where the folder pattern puts it"
                  }
                  onClick={async () => {
                    if (
                      await ask(
                        "Rearrange everything already downloaded into the current folder pattern?\n\nAnything not where the pattern puts it is moved there: files, post.json, link files, extracted archives, and post folders left behind by an earlier rearranging. Nothing is overwritten. Running downloads pause meanwhile.",
                      )
                    )
                      await runRearrange(true);
                  }}
                >
                  Rearrange now
                </button>
                <span className="muted small">Tidies up downloads that aren't where the folder pattern puts them.</span>
              </div>
              <LibraryCheckRow />
              <label className="check">
                <input type="checkbox" checked={s.writeMetadata} onChange={(e) => set("writeMetadata", e.target.checked)} />
                Save post text and metadata as <code>post.json</code> next to the files
              </label>
              <label className="check">
                <input type="checkbox" checked={s.writeLinkFiles} onChange={(e) => set("writeLinkFiles", e.target.checked)} />
                Put a link file in each post folder (named by the post ID) and creator folder (named after the creator) that opens it in The Argonaut
              </label>
              <label className="check" title="The folder the archive went into keeps the post counted as downloaded, so it isn't downloaded again">
                <input
                  type="checkbox"
                  checked={s.deleteArchivesAfterExtract}
                  onChange={(e) => set("deleteArchivesAfterExtract", e.target.checked)}
                />
                Delete archives (zip, 7z, rar) after extracting them, to save space
              </label>
              <label className="check" title="Use the same size cutoff as saved images. Video stills are still made when you browse.">
                <input
                  type="checkbox"
                  checked={s.warmExtractedThumbnails}
                  onChange={(e) => set("warmExtractedThumbnails", e.target.checked)}
                />
                Generate image and GIF thumbnails after extracting archives
              </label>
            </section>
            </SettingsGroup>
          )}
          {show("downloading") && (
            <SettingsGroup id="downloading" searching={searching}>
            <section className="card">
              <h2>Downloads</h2>
              <label title="Files downloading at once from each server (a site's file servers, or a file host like MEGA): a slow one never holds up the others. A site's own limit under Sites can be lower.">
                Parallel downloads per server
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
              <label
                className="check"
                title="Only for the same creator and the same post ID, file by file (a post can list fewer files on one site). Files match by hash, or by name when a site gives no hash; a hash is still checked after the download. Linked files (MEGA, ...) are matched by their link instead. Sites whose file servers fail their check aren't used until a check passes again."
              >
                <input type="checkbox" checked={s.shareDownloadLoad} onChange={(e) => set("shareDownloadLoad", e.target.checked)} />
                Share the load: get each file from whichever site has the same post and room (e.g. Pawchive and cum.st at
                once), each within its own request limits
              </label>
              <label className="check">
                <input type="checkbox" checked={s.downloadExternalLinks} onChange={(e) => set("downloadExternalLinks", e.target.checked)} />
                Also download files a post links to on MEGA, Google Drive, catbox, pixeldrain, Dropbox, RedGifs, Gofile, Filen, MediaFire, Bunkr, KrakenFiles, Workupload, files.fm, OneDrive, Catbox Cloud, webmshare, Pixhost, Pornhub (videos) and Patreon file links
              </label>
              <label>
                Gofile request spacing (seconds)
                <input type="number" min={1} max={600}
                  value={s.gofileSpacingSecs}
                  onChange={(e) => set("gofileSpacingSecs", Math.min(600, Math.max(1, Math.floor(+e.target.value || 5))))} />
              </label>
              <p className="muted small">
                Gofile is asked one thing at a time, at least this many seconds apart plus up to 3 random seconds
                (5 means 5 to 8 seconds). Whenever Gofile asks to slow down, it's left alone for 15 minutes or more.
              </p>
              <label className="check" title="Only when the file names are the same apart from the resolution (1080p, 4K, 720p, 2160p, UHD...) and the videos are the same length">
                <input type="checkbox" checked={s.skipLowerResolutions} onChange={(e) => set("skipLowerResolutions", e.target.checked)} />
                Skip lower resolutions when a post has the same video in a higher one (e.g. 1080p next to 4K)
              </label>
              <label
                className="check"
                title="Earlier versions are always kept with the post and shown on its page. Off: their files are only downloaded when the current file can't be had (an old link may still work), or when you click Download on the post page."
              >
                <input
                  type="checkbox"
                  checked={s.downloadEarlierVersions}
                  onChange={(e) => set("downloadEarlierVersions", e.target.checked)}
                />
                Also download files only earlier versions of a post had (into the post folder's “Earlier versions”)
              </label>
            </section>

            <SourcesCard s={s} set={set} />

            <UnsupportedHostsCard s={s} set={set} />
            </SettingsGroup>
          )}
          {show("following") && (
            <SettingsGroup id="following" searching={searching}>
            <section className="card">
              <h2>Checking for new posts</h2>
              <label title="Each creator has its own last-checked time, so restarting or updating the app doesn't check them all again">
                Check each followed creator for new posts every
                <IntervalInput hours={s.checkIntervalHours} onChange={(h) => set("checkIntervalHours", h)} />
              </label>
              <label className="check">
                <input type="checkbox" checked={s.checkAllOnStartup} onChange={(e) => set("checkAllOnStartup", e.target.checked)} />
                Also check all followed creators every time the app starts
              </label>
            </section>

            <section className="card">
              <h2>Site favorites</h2>
              <p className="muted small">
                Favorites and bookmarks are read from every site you’re logged in to (Settings → Accounts) and listed under My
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

            <LinkedAccountsCard
              follow={s.followLinkedAccounts}
              map={s.mapLinkedAccounts}
              onFollow={(v) => set("followLinkedAccounts", v)}
              onMap={(v) => set("mapLinkedAccounts", v)}
              shared={s.syncSharedCreatorLinks ?? true}
              onShared={(v) => set("syncSharedCreatorLinks", v)}
            />
            </SettingsGroup>
          )}
          {show("sites") && (
            <SettingsGroup id="sites" searching={searching}>
            <SitesCard s={s} set={set} />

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
              <h2>Network pause</h2>
              <LocalHydrusWhilePaused />
              <p className="muted small">Only a Hydrus Client API on this computer can stay connected. LAN and remote clients stay paused.</p>
            </section>
            <ProxyCard s={s} set={set} />

            <section className="card">
              <h2>Broken posts</h2>
              <label className="check" title="Kemono, Coomer and Pawchive get the post flagged for re-import; cum.st gets a report with what's wrong. Each post once per site, and only while you're signed in there.">
                <input type="checkbox" checked={s.reportBroken} onChange={(e) => set("reportBroken", e.target.checked)} />
                Report broken posts to their site: files its server won't give, files another site's copy of the post has, and
                dead download links (removed, taken down)
              </label>
              {s.reportBroken && <ReportsPanel />}
            </section>
              <PreviewPostsPanel />
            </SettingsGroup>
          )}
          {show("accounts") && (
            <SettingsGroup id="accounts" searching={searching}>
              {searching ? (
                <section className="card">
                  <h2>Accounts</h2>
                  <p className="muted small">Logins, passwords and API keys for enabled mirror sites, Boorus and file hosts.</p>
                  <div><button className="btn small" onClick={() => { setQuery(""); pickTab("accounts"); }}>Open Accounts</button></div>
                </section>
              ) : <AccountsSettings draft={s} saved={saved.data} focusBooru={focusBooru} setBooru={setBooru} />}
            </SettingsGroup>
          )}
          {show("tags") && (
            <SettingsGroup id="tags" searching={searching}>
            <TagRulesPanel />
            </SettingsGroup>
          )}
          {show("hydrus") && (
            <SettingsGroup id="hydrus" searching={searching}>
            <HydrusCard s={s} set={set} />
            </SettingsGroup>
          )}
          {show("boorus") && (
            <SettingsGroup id="boorus" searching={searching}>
            <BoorusCard s={s} set={set} openBooruAccount={(site) => {
              setQuery("");
              pickTab("accounts");
              setFocusBooru(site);
            }} />
            </SettingsGroup>
          )}
          {show("shared-cache") && (
            <SettingsGroup id="shared-cache" searching={searching}>
              <SharedCacheSettings s={s} set={set} />
            </SettingsGroup>
          )}
          {show("display") && (
            <SettingsGroup id="display" searching={searching}>
            <section className="card">
              <h2>User Interface</h2>
              <label>
                Default page link to copy
                <select value={s.copySiteLinks ? "site" : "app"} onChange={(e) => set("copySiteLinks", e.target.value === "site")}>
                  <option value="app">Argonaut app link</option>
                  <option value="site">Original site's URL</option>
                </select>
              </label>
              <p className="muted small">Copy the default link with Ctrl+C, or the other link with Ctrl+Shift+C (when no text is selected). Both shortcuts can be changed. If a chat app doesn't open app links, paste one into Argonaut.</p>
              <label className="check">
                <input type="checkbox" checked={s.rememberLastPage ?? false} onChange={(e) => set("rememberLastPage", e.target.checked)} />
                Remember last page
              </label>
              <p className="muted small">Reopen the last page at launch, including a creator or post. When off, The Argonaut starts on Home.</p>
              <label className="check">
                <input type="checkbox" checked={s.keepBackgroundAnimations ?? false} onChange={(e) => set("keepBackgroundAnimations", e.target.checked)} />
                Keep UI animations running in the background
              </label>
              <p className="muted small">Keep the speed graphs and decorative animations moving when the window is visible but not focused. Downloads and speed history always continue.</p>
              <label>
                Date format <span className="muted small">for every date shown in the app (folder names always use YYYY-MM-DD)</span>
                <select value={s.dateFormat ?? "system"} onChange={(e) => set("dateFormat", e.target.value as DateFormat)}>
                  {DATE_FORMATS.map(([k, label]) => (
                    <option key={k} value={k}>
                      {label}
                    </option>
                  ))}
                </select>
              </label>
              <label className="check">
                <input type="checkbox" checked={s.cardVideos} onChange={(e) => set("cardVideos", e.target.checked)} />
                Play downloaded videos on post cards
              </label>
              <p className="muted small">
                On creator pages and feeds, a post whose video is on disk shows the video playing muted instead of its
                thumbnail. Only the cards on screen play, but each one is a full-size video, so this needs a capable computer.
              </p>
              <label>
                Most videos playing at once
                <input
                  type="number"
                  min={0}
                  value={s.cardVideosMax}
                  onChange={(e) => set("cardVideosMax", Math.max(0, Math.floor(+e.target.value || 0)))}
                />
              </label>
              <p className="muted small">
                This limit applies to post cards and previews inside posts. 0 means no limit for videos on screen.
                The first visible videos play, and the rest wait until one scrolls away.
              </p>
              <label className="check">
                <input type="checkbox" checked={s.postVideos} onChange={(e) => set("postVideos", e.target.checked)} />
                Show video previews inside posts
              </label>
              <p className="muted small">
                Visible video previews use the limit above. Turn this off to show placeholders instead.
                You can still click a video file to open it in the viewer.
              </p>
              <label>
                Drag attachment limit (MiB per file)
                <input type="number" min={0} max={100000}
                  value={s.dragFileLimitMb}
                  onChange={(e) => set("dragFileLimitMb", Math.min(100000, Math.max(0, Math.floor(+e.target.value || 0))))} />
              </label>
              <p className="muted small">
                0 means no limit. Files over the limit can be dragged as links when a public URL is available.
              </p>
              <h3>Status panel</h3>
              <label className="check">
                <input type="checkbox" checked={s.statusPanel} onChange={(e) => set("statusPanel", e.target.checked)} />
                Show the status panel in the sidebar
              </label>
              <p className="muted small">
                One short line per thing going on: the network speed (with a small live graph), downloads, background
                jobs such as filling the booru cache or MD5 lookups, and the database when something holds it. Hover
                or focus the panel to read every job and see this session's traffic.
              </p>
              <label>
                Speeds in
                <select value={s.statusBits ? "bits" : "bytes"} onChange={(e) => set("statusBits", e.target.value === "bits")}>
                  <option value="bytes">Megabytes (MB/s)</option>
                  <option value="bits">Megabits (Mb/s)</option>
                </select>
              </label>
              <label className="check">
                <input type="checkbox" checked={s.statusSystem} onChange={(e) => set("statusSystem", e.target.checked)} />
                Show the app's CPU and memory use on Home and in the expanded status panel
              </label>
            </section>
            </SettingsGroup>
          )}
          {show("shortcuts") && (
            <SettingsGroup id="shortcuts" searching={searching}>
              <ShortcutsCard s={s} set={set} />
            </SettingsGroup>
          )}
          {show("storage") && (
            <SettingsGroup id="storage" searching={searching}>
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
                            : "Copy your library and settings next to the app and restart in portable mode? This creates a 'portable' file and a portable data folder beside the app.",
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
              <h2>Library thumbnails</h2>
              <p className="muted small">Saved previews are separate from the browsing thumbnail cache and its limit.</p>
              {cache.isLoading && <p className="muted small">Calculating thumbnail usage…</p>}
              {cache.isError && <p className="muted small">Could not calculate thumbnail usage.</p>}
              {cache.data && (
                <>
                  <DriveUsage d={cache.data.libraryThumbs} label="Library thumbnails" />
                  <span className="muted small">
                    Stored thumbnail size: {formatBytes(cache.data.libraryThumbs.libraryBytes)} in{" "}
                    <code>{cache.data.libraryThumbs.root}</code>
                  </span>
                </>
              )}
            </section>

            <section className="card">
              <h2>Cache</h2>
              {cache.isLoading && <p className="muted small">Calculating cache usage…</p>}
              {cache.isError && <p className="muted small">Could not calculate cache usage: {String(cache.error)}</p>}
              {cache.data && (
                <div className="usage">
                  <UsageBar
                    total={Math.max(s.thumbCacheMb * 1024 * 1024, cache.data.thumbBytes)}
                    parts={[
                      {
                        label: "thumbnails",
                        bytes: cache.data.thumbBytes,
                        tone: cache.data.thumbBytes > s.thumbCacheMb * 1024 * 1024 * 0.9 ? "warn" : "accent",
                      },
                    ]}
                  />
                  <span className="muted small">
                    Browsing thumbnails: {formatBytes(cache.data.thumbBytes)} of {formatBytes(s.thumbCacheMb * 1024 * 1024)} (
                    {Math.round((cache.data.thumbBytes / (s.thumbCacheMb * 1024 * 1024)) * 100)}% of the limit) in{" "}
                    <code>{cache.data.thumbsDir}</code>
                  </span>
                  <UsageBar
                    total={Math.max(s.postCacheMb * 1024 * 1024, cache.data.postBytes)}
                    parts={[
                      { label: "downloaded posts (always kept)", bytes: cache.data.postKeptBytes, tone: "other" },
                      {
                        label: "other posts",
                        bytes: cache.data.postBytes - cache.data.postKeptBytes,
                        tone: cache.data.postBytes > s.postCacheMb * 1024 * 1024 * 0.9 ? "warn" : "accent",
                      },
                    ]}
                  />
                  <span className="muted small">
                    Post data (titles, text, file lists): {formatBytes(cache.data.postBytes)} of{" "}
                    {formatBytes(s.postCacheMb * 1024 * 1024)}, {formatBytes(cache.data.postKeptBytes)} of it downloaded posts
                  </span>
                </div>
              )}
              <label>
                Thumbnail cache limit (MB)
                <input type="number" min={100} value={s.thumbCacheMb} onChange={(e) => set("thumbCacheMb", +e.target.value)} />
              </label>
              <label>
                Small thumbnails for downloaded pictures over (MB)
                <input
                  type="number"
                  min={0}
                  step={0.5}
                  value={s.smallThumbOverMb}
                  onChange={(e) => set("smallThumbOverMb", +e.target.value)}
                />
              </label>
              <p className="muted small">
                Downloaded pictures show as their own thumbnails. Larger ones than this get a small WebP copy (640 pixels,
                made once and kept for good with the app's data, outside the thumbnail cache), so grids load fast on slow
                drives and use less memory. 0: always the file itself. GIFs stay as they are.
              </p>
              <label>
                Post data limit (MB)
                <input type="number" min={100} value={s.postCacheMb} onChange={(e) => set("postCacheMb", +e.target.value)} />
              </label>
              <p className="muted small">
                Posts open from what's stored of them, without asking the site. A post is about 5 KB, so 10 GB holds around
                two million. When the limit is reached, the posts read longest ago go first (checked at startup); downloaded
                posts are always kept.
              </p>
              <label>
                Check stored posts with their site every (days)
                <input type="number" min={0} value={s.postRecheckDays} onChange={(e) => set("postRecheckDays", +e.target.value)} />
              </label>
              <p className="muted small">
                A post opened after this many days is read again from the site in the background, so an edit shows the next
                time it opens. 0: only when you press ↻ Refresh on the post page.
              </p>
              <button className="btn ghost" onClick={async () => await ask("Clear the thumbnail and API caches?") && clear.mutate()}>
                Clear cache
              </button>
            </section>
            </SettingsGroup>
          )}
          {show("maintenance") && (
            <SettingsGroup id="maintenance" searching={searching}>
              <LibraryVerifyCard />
            </SettingsGroup>
          )}
          {show("updates") && (
            <SettingsGroup id="updates" searching={searching}>
            <section className="card">
              <h2>Updates</h2>
              <p className="muted small">The Argonaut {version.data ? `v${version.data}` : ""}</p>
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
              <label>
                Update channel
                <select value={s.updateChannel} onChange={(e) => set("updateChannel", e.target.value)}>
                  <option value="stable">Stable: releases</option>
                  <option value="testing">Testing: test builds, and releases</option>
                </select>
              </label>
              <p className="muted small">
                Testing gets new things to try before they're released, and may have problems. Going back to Stable offers
                the newest release, also when it's older than the test build you have. Your database is backed up before
                each update, so you can go back to how it was.
              </p>
            </section>
            <BackupsCard s={s} set={set} />
            </SettingsGroup>
          )}
        </div>
      </div>
    </div>
  );
}

/** Database backups: made before each update, rotated; restore one at a restart. */
function BackupsCard({ s, set }: { s: Settings; set: <K extends keyof Settings>(k: K, v: Settings[K]) => void }) {
  const list = useQuery({ queryKey: ["backups"], queryFn: api.backupsList });
  const [progress, setProgress] = useState<number | null>(null);
  useTauriEvent<number>("backup-progress", setProgress);
  const now = useMutation({
    mutationFn: api.backupNow,
    onMutate: () => setProgress(0),
    onSettled: () => {
      setProgress(null);
      list.refetch();
    },
    onSuccess: (b) => notify(`Database backed up (${formatBytes(b.size)})`),
    onError: (e) => notify(String(e), "err"),
  });
  const copy = useMutation({
    mutationFn: async (legacy: boolean) => {
      const path = await saveDialog({
        title: legacy ? "Save a legacy database copy" : "Save a compact database copy",
        defaultPath: legacy ? "argonaut-legacy.db" : "argonaut-compact.db",
        filters: [{ name: "SQLite database", extensions: ["db"] }],
      });
      return path ? api.exportDatabaseCopy(path, legacy) : null;
    },
    onSuccess: (out) => {
      if (out) notify(`Database copy saved: ${formatBytes(out.bytes)} · ${out.urls.toLocaleString()} Booru URLs and ${out.mirrorValues.toLocaleString()} mirror values processed`);
    },
    onError: (e) => notify(String(e), "err"),
  });
  const restore = async (name: string, version: string) => {
    if (
      !(await ask(
        `Restore the database from v${version}'s backup?\n\nThe Argonaut restarts and puts the backup in place of the database: everything since then (follows, downloads list, settings) goes back to how it was. The database it replaces is kept as a before-restore copy in the data folder. Starting takes a little longer this once.`,
      ))
    )
      return;
    try {
      await api.backupRestore(name);
    } catch (e) {
      notify(String(e), "err");
    }
  };
  const backups = list.data ?? [];
  return (
    <section className="card">
      <h2>Database backups</h2>
      <p className="muted small">New update backups, manual backups, and exported database copies omit remembered sign-in passwords. You may need to sign in again after restoring. Copies can still contain active sessions, API keys, and other private settings.</p>
      <OptimizeDatabaseButton />
      <label className="check">
        <input type="checkbox" checked={s.updateBackups} onChange={(e) => set("updateBackups", e.target.checked)} />
        Back up the database before each update
      </label>
      <label>
        Backups to keep
        <input
          type="number"
          min={1}
          max={50}
          style={{ width: 80 }}
          value={s.updateBackupsKeep}
          onChange={(e) => set("updateBackupsKeep", Math.min(50, Math.max(1, +e.target.value || 1)))}
        />
      </label>
      <p className="muted small">
        The backup is made after running downloads finish, just before the update installs, and shows in the sidebar's
        update box. It's a 7z file (7-Zip opens it) named after the version that used the database. Large databases can
        take a while to copy and compress.
      </p>
      <div className="row gap wrap">
        <button className="btn small" disabled={now.isPending} onClick={() => now.mutate()}>
          {now.isPending ? `Backing up… ${progress ?? 0}%` : "Back up now"}
        </button>
        <button className="btn small" onClick={() => api.backupsOpenFolder().catch((e) => notify(String(e), "err"))}>
          Open folder
        </button>
      </div>
      {backups.length > 0 && (
        <table className="table small" style={{ marginTop: 8 }}>
          <thead><tr><th>Version</th><th>Created</th><th>Layout</th><th>Size</th><th aria-label="Actions" /></tr></thead>
          <tbody>
            {backups.map((b) => (
              <tr key={b.name}>
                <td>v{b.version}</td>
                <td className="muted">{new Date(b.created * 1000).toLocaleString()}</td>
                <td><DatabaseLayoutLabel optimized={b.optimized} /></td>
                <td className="muted">{formatBytes(b.size)}</td>
                <td>
                  <button className="link small" onClick={() => void restore(b.name, b.version)}>
                    Restore
                  </button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      <h3>Export a separate copy</h3>
      <div className="row gap wrap">
        <button className="btn small" disabled={copy.isPending} onClick={() => copy.mutate(false)}>
          {copy.isPending && !copy.variables ? "Making copy…" : "Save compact database copy…"}
        </button>
        <button className="btn small" disabled={copy.isPending} onClick={() => copy.mutate(true)}>
          {copy.isPending && copy.variables ? "Making copy…" : "Save legacy database copy…"}
        </button>
      </div>
      <p className="muted small">
        These exports do not replace your current database. Use a legacy copy with older app builds.
        Copies include local settings and sign-ins, so keep them private.
      </p>
    </section>
  );
}

/** The folder's drive: The Argonaut's files, everything else, free. */
function DriveUsage({
  d,
  label = "The Argonaut downloads",
}: {
  d: Omit<DiskUsage, "libraryFiles"> & { libraryFiles?: number };
  label?: string;
}) {
  if (d.total == null || d.free == null) {
    return (
      <span className="muted small">
        {d.libraryFiles != null && `${d.libraryFiles.toLocaleString()} downloaded files (${formatBytes(d.libraryBytes)}). `}
        The drive's free space couldn't be read.
      </span>
    );
  }
  const used = d.total - d.free;
  const other = Math.max(0, used - d.libraryBytes);
  const low = d.free < d.total * 0.05;
  const parts = [
    { label, bytes: Math.min(d.libraryBytes, used), tone: "accent" as const },
    { label: "Other files", bytes: other, tone: "other" as const },
    { label: "Free", bytes: d.free, tone: low ? ("warn" as const) : ("free" as const) },
  ];
  return (
    <div className="usage">
      <UsageBar total={d.total} parts={parts} title={`Drive of ${d.root}`} />
      <div className="usage-legend small">
        {parts.map((p) => (
          <span key={p.label}>
            <span className={`usage-dot tone-${p.tone}`} />
            {p.label}: {formatBytes(p.bytes)}
            {p.label === label && d.libraryFiles != null ? ` (${d.libraryFiles.toLocaleString()} files)` : ""}
          </span>
        ))}
        <span className="muted">of {formatBytes(d.total)}</span>
      </div>
      {low && <span className="warn-text small">The drive is almost full.</span>}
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

/** Network proxy: used by every connection the app makes. */
/** Hydrus Network clients: name, address, access key, and their status. */
function HydrusCard({ s, set }: { s: Settings; set: <K extends keyof Settings>(k: K, v: Settings[K]) => void }) {
  const h = s.hydrus;
  const status = useQuery(hydrusStatusQuery);
  // Opened from the status lights: bring this card into view.
  useEffect(() => {
    if (window.location.hash === "#hydrus") document.getElementById("hydrus")?.scrollIntoView({ block: "start" });
  }, []);
  const put = (i: number, patch: Partial<HydrusClient>) =>
    set("hydrus", { ...h, clients: h.clients.map((c, j) => (j === i ? { ...c, ...patch } : c)) });
  const add = () => {
    const n = h.clients.length;
    const port = 45869;
    set("hydrus", {
      ...h,
      clients: [
        ...h.clients,
        { id: "", name: n ? `Hydrus ${n + 1}` : "Hydrus", url: `http://127.0.0.1:${port}`, accessKey: "", enabled: true, tagService: "", storageRoots: [], fileDomains: [], tagRules: {}, presets: [], page: false, pageName: "The Argonaut" },
      ],
    });
  };
  const remove = async (i: number) => {
    const c = h.clients[i];
    if (!(await ask(`Remove the Hydrus client “${c.name}”? (Nothing in Hydrus is changed.)`))) return;
    const clients = h.clients.filter((_, j) => j !== i);
    set("hydrus", { ...h, clients, defaultClient: h.defaultClient === c.id ? (clients[0]?.id ?? "") : h.defaultClient });
  };
  const savedIds = new Set((status.data ?? []).map((x) => x.id));
  const sites = useSites();
  const saved = useQuery({ queryKey: ["settings"], queryFn: api.settings });
  const savedCleanUp = !!saved.data?.hydrus.cleanUp;
  const exportSiblings = async () => {
    const path = await saveDialog({ defaultPath: "stashddl_creator_siblings.txt", filters: [{ name: "Text", extensions: ["txt"] }] });
    if (!path) return;
    try {
      const n = await api.hydrusExportSiblings(path);
      notify(`Saved ${n.toLocaleString()} sibling pairs`);
    } catch (e) {
      notify(String(e), "err");
    }
  };
  const planText = (p: CleanupPlan) => {
    const lines = [
      p.files
        ? `${p.files} files in ${p.posts} folders (${formatBytes(p.bytes)}) can be deleted now:\n${p.sample.join("\n")}${p.files > p.sample.length ? "\n…" : ""}`
        : "Nothing can be deleted yet: files go once they are sent and Hydrus confirms it has them.",
    ];
    if (p.offline.length) lines.push(`Offline now (checked again before anything is deleted): ${p.offline.join(", ")}.`);
    return lines.join("\n\n");
  };
  const pickCleanUp = async (on: boolean) => {
    if (on && !h.cleanUp) {
      // The dry run first.
      let plan: CleanupPlan;
      try {
        plan = await api.hydrusCleanupPreview();
      } catch (e) {
        notify(String(e), "err");
        return;
      }
      const ok = await ask(
        `Delete The Argonaut's copy of files Hydrus has?\n\n${planText(plan)}\n\nFrom now on this runs after files are sent. Save the settings to turn it on.`,
      );
      if (!ok) return;
    }
    set("hydrus", { ...h, cleanUp: on });
  };
  const cleanNow = async () => {
    try {
      const plan = await api.hydrusCleanupPreview();
      if (!plan.files) return notify(planText(plan));
      if (!(await ask(`${planText(plan)}\n\nDelete them now?`))) return;
      const r = await api.hydrusCleanupRun();
      notify(
        `Deleted ${r.files} files (${formatBytes(r.bytes)})` +
          (r.folders ? `, ${r.folders} empty folders` : "") +
          (r.kept ? `; kept ${r.kept} Hydrus didn't confirm or that changed` : "") +
          (r.failed ? `; ${r.failed} couldn't be deleted` : ""),
      );
    } catch (e) {
      notify(String(e), "err");
    }
  };
  return (
    <section className="card" id="hydrus">
      <h2>Hydrus Network</h2>
      <p className="muted small">
        Connect The Argonaut to one or more Hydrus clients through their Client API. In Hydrus, switch the API on under
        services → manage services → client api. Each client has a name and its own access key, and its status shows in
        the lower left of the window. With sending on, every downloaded file goes to the default client with its tags,
        URLs and post text; files Hydrus already has only get the metadata, and files deleted in Hydrus are left alone.
        While Hydrus is closed, files wait and go out once it is back.
      </p>
      <LocalHydrusWhilePaused />
      {h.clients.map((c, i) => (
        <HydrusClientRow
          key={c.id || `new-${i}`}
          client={c}
          saved={!!c.id && savedIds.has(c.id)}
          live={status.data?.find((x) => x.id === c.id)}
          isDefault={!!c.id && h.defaultClient === c.id}
          put={(patch) => put(i, patch)}
          remove={() => void remove(i)}
          makeDefault={() => set("hydrus", { ...h, defaultClient: c.id })}
        />
      ))}
      <div className="row gap wrap">
        <button className="btn" onClick={add}>
          + Add Hydrus client
        </button>
        {h.clients.length > 0 && (
          <button className="btn" onClick={() => void api.hydrusRecheck()}>
            Check all now
          </button>
        )}
      </div>
      {h.clients.length > 0 && (
        <>
          <label>
            Default client <span className="muted small">(where files go unless a creator, post or site says otherwise)</span>
            <select value={h.defaultClient} onChange={(e) => set("hydrus", { ...h, defaultClient: e.target.value })}>
              {h.clients.map((c, i) =>
                c.id ? (
                  <option key={c.id} value={c.id}>
                    {c.name}
                  </option>
                ) : (
                  <option key={`new-${i}`} disabled>
                    {c.name} (save first)
                  </option>
                ),
              )}
            </select>
          </label>
          <label className="check">
            <input type="checkbox" checked={h.alwaysPush} onChange={(e) => set("hydrus", { ...h, alwaysPush: e.target.checked })} />
            <span>
              Send downloaded files to the default client
              <span className="muted small block">
                Includes everything already downloaded; archives wait for archive handling. Off: only what a site, creator or
                post says goes to Hydrus.
              </span>
            </span>
          </label>
          <div className="hydrus-sites">
            <span className="muted small">
              Per site (a creator's own pick on My Creator → Hydrus, and a post's on its page, come first):
            </span>
            {(sites.data ?? []).map((site) => (
              <div key={site.id} className="row gap">
                <span className="hydrus-site-name">{site.label}</span>
                <HydrusPicker
                  clients={h.clients.filter((c) => c.id)}
                  value={h.siteClients[site.id] ?? null}
                  inherited={h.alwaysPush && h.defaultClient ? [h.defaultClient] : []}
                  inheritLabel="the default client"
                  align="left"
                  className="btn small"
                  onChange={(v) => {
                    const next = { ...h.siteClients };
                    if (v === null) delete next[site.id];
                    else next[site.id] = v;
                    set("hydrus", { ...h, siteClients: next });
                  }}
                />
              </div>
            ))}
          </div>
          <label>
            Once Hydrus has a file
            <select value={h.cleanUp ? "delete" : "keep"} onChange={(e) => void pickCleanUp(e.target.value === "delete")}>
              <option value="keep">Keep The Argonaut's copy too</option>
              <option value="delete">Delete The Argonaut's copy</option>
            </select>
          </label>
          {h.cleanUp && (
            <p className="muted small">
              A file is deleted from the download folder only once every client it goes to says it has it (by SHA-256)
              and the file on disk still matches. The library keeps the post and file, so it still counts as downloaded
              and plays from Hydrus. Folders left with only link files and the post's .json are removed too.{" "}
              {savedCleanUp && (
                <button className="btn small" onClick={() => void cleanNow()}>
                  Clean up now…
                </button>
              )}
            </p>
          )}
          <p className="muted small">
            Before a file is downloaded, Hydrus is asked whether it has it (by SHA-256, or MD5 for Gofile). Files it has
            aren't downloaded again: they count as downloaded, play from Hydrus, and still get their tags, URLs and notes.
          </p>
          <p className="muted small">
            Archives (zip, 7z, rar) are extracted, with the password from the post or the site, and the images and videos
            inside go to Hydrus with the post's tags, notes and URLs, plus <code>archive:</code> with the archive's name,
            its path inside, and the password as a <code>password</code> note. Ones that need a password nobody gave, are
            broken or hold more archives are kept and noted on the post.
          </p>
          <label>
            Archives with other files too (PSD, PDF, project files…)
            <select value={h.archiveOther} onChange={(e) => set("hydrus", { ...h, archiveOther: e.target.value as "keep" | "import" })}>
              <option value="keep">Keep the archive in The Argonaut</option>
              <option value="import">Also import the archive into Hydrus as it is</option>
            </select>
          </label>
          <label className="check">
            <input type="checkbox" checked={h.dropMediaArchives} onChange={(e) => set("hydrus", { ...h, dropMediaArchives: e.target.checked })} />
            Delete archives of only images and videos once Hydrus has everything in them{" "}
            <span className="muted small">— the extracted files stay</span>
          </label>
          <p className="muted small">
            Creator siblings: every creator in My Creator, by their <code>service id:</code> tags and every name they go by,
            leading to one <code>creator:</code> name (set per creator under <i>Hydrus tags</i> on their page). Import the
            file in Hydrus under tags → manage tag siblings → import.{" "}
            <button className="btn small" onClick={() => void exportSiblings()}>
              Save siblings file…
            </button>
          </p>
          <label className="check">
            <input type="checkbox" checked={h.skipDeleted} onChange={(e) => set("hydrus", { ...h, skipDeleted: e.target.checked })} />
            Don't download files I deleted in Hydrus{" "}
            <span className="muted small">— they're listed as deleted on the post page, where you can allow them again</span>
          </label>
          <label className="check">
            <input
              type="checkbox"
              checked={h.deleteInHydrus}
              onChange={(e) => set("hydrus", { ...h, deleteInHydrus: e.target.checked })}
            />
            Move files I delete in The Argonaut to Hydrus's trash{" "}
            <span className="muted small">— sent once the client is online</span>
          </label>
          <label className="check">
            <input
              type="checkbox"
              checked={h.deleteWithHydrus}
              onChange={(e) => set("hydrus", { ...h, deleteWithHydrus: e.target.checked })}
            />
            Delete files in The Argonaut that I trash or delete in Hydrus{" "}
            <span className="muted small">
              — The Argonaut's copy is deleted and the file is marked as deleted by you. Hydrus's trash is checked every few
              minutes; files deleted for good are found within a day
            </span>
          </label>
          <label className="check">
            <input
              type="checkbox"
              checked={h.blockHydrusDeleted}
              onChange={(e) => set("hydrus", { ...h, blockHydrusDeleted: e.target.checked })}
            />
            Blacklist files I trash or delete in Hydrus{" "}
            <span className="muted small">— by hash, so they're never downloaded again from any post or site (listed under Blacklist)</span>
          </label>
          <label className="check">
            <input
              type="checkbox"
              checked={h.checkAllClients}
              onChange={(e) => set("hydrus", { ...h, checkAllClients: e.target.checked })}
            />
            Skip downloads any Hydrus client already has{" "}
            <span className="muted small">
              — also for files no client is set to receive. Saves the sites a request; the file is then only in Hydrus, not
              on disk
            </span>
          </label>
        </>
      )}
    </section>
  );
}

function HydrusClientRow({
  client: c,
  saved,
  live,
  isDefault,
  put,
  remove,
  makeDefault,
}: {
  client: HydrusClient;
  saved: boolean;
  live?: HydrusStatus;
  isDefault: boolean;
  put: (patch: Partial<HydrusClient>) => void;
  remove: () => void;
  makeDefault: () => void;
}) {
  const [busy, setBusy] = useState<"test" | "request" | "find" | null>(null);
  const [tested, setTested] = useState<HydrusStatus | null>(null);
  const [requestErr, setRequestErr] = useState<string | null>(null);
  // A test of the fields as typed wins until they're saved and checked again.
  const shown = tested ?? (saved ? live : undefined);
  const test = async () => {
    setBusy("test");
    try {
      setTested(await api.hydrusTest(c));
    } catch (e) {
      notify(String(e), "err");
    } finally {
      setBusy(null);
    }
  };
  const request = async () => {
    setBusy("request");
    setRequestErr(null);
    try {
      const key = await api.hydrusRequestAccess(c.url, c.name);
      put({ accessKey: key, clearAccessKey: false });
      setTested(await api.hydrusTest({ ...c, accessKey: key, clearAccessKey: false }));
      notify(`Got an access key from ${c.name}. Save to keep it.`);
    } catch (e) {
      setRequestErr(String(e));
    } finally {
      setBusy(null);
    }
  };
  const edit = (patch: Partial<HydrusClient>) => {
    setTested(null);
    put(patch);
  };
  const tags = shown?.services.filter((x) => x.tagService) ?? [];
  const localTags = tags.filter((t) => !t.tagRepository);
  const domains = shown?.services.filter((x) => x.fileDomain) ?? [];
  const toggleDomain = (key: string, on: boolean) => {
    const next = on ? [...c.fileDomains.filter((k) => k !== key), key] : c.fileDomains.filter((k) => k !== key);
    edit({ fileDomains: domains.map((d) => d.key).filter((k) => next.includes(k)).concat(next.filter((k) => !domains.some((d) => d.key === k))) });
  };
  const [roots, setRoots] = useState(c.storageRoots.join("\n"));
  const rebuild = async () => {
    try {
      const [n, off] = await api.hydrusRebuildFolders(c.id);
      notify(n ? `${c.name}: ${n} storage folders known${off ? `, ${off} can't be reached right now` : ""}` : `${c.name}: no storage folders found yet`);
    } catch (e) {
      notify(String(e), "err");
    }
  };
  const resend = async () => {
    if (!(await ask(`Send everything to “${c.name}” again? Files it has only get their tags, URLs and notes again.`))) return;
    await api.hydrusResend(c.id);
    notify(`${c.name}: sending again`);
  };
  return (
    <div className="hydrus-client">
      <div className="row gap wrap">
        <label className="grow">
          Name
          <input value={c.name} onChange={(e) => edit({ name: e.target.value })} placeholder="e.g. Home, NAS, Art" />
        </label>
        <label className="grow">
          Client API address
          <input value={c.url} onChange={(e) => edit({ url: e.target.value })} placeholder="http://127.0.0.1:45869" />
        </label>
      </div>
      <div className="row gap wrap">
        <div className="grow">
          {c.clearAccessKey ? <span className="muted small">The access key will be cleared on Save.</span>
            : <SavedCredentialField saved={!!c.hasAccessKey && !c.accessKey} label="Access key">
                <input type="password" aria-label="Access key" value={c.accessKey} autoComplete="off"
                  placeholder="Paste one from Hydrus, or use Request access"
                  onChange={(e) => edit({ accessKey: e.target.value, clearAccessKey: false })} />
              </SavedCredentialField>}
        </div>
      </div>
      <div className="row gap wrap">
        <button className="btn" onClick={() => void request()} disabled={!!busy} title="Ask Hydrus for a key with the permissions The Argonaut needs">
          {busy === "request" ? (
            <>
              <span className="spinner" /> Waiting for Hydrus…
            </>
          ) : (
            "Request access"
          )}
        </button>
        {!!c.hasAccessKey && <button className="btn" type="button" disabled={!!busy}
          onClick={() => edit({ accessKey: "", clearAccessKey: !c.clearAccessKey })}>
          {c.clearAccessKey ? "Keep access key" : "Clear access key"}
        </button>}
        <button className="btn" onClick={() => void test()} disabled={!!busy}>
          {busy === "test" ? (
            <>
              <span className="spinner" /> Testing…
            </>
          ) : (
            "Test connection"
          )}
        </button>
        <label className="check">
          <input type="checkbox" checked={c.enabled} onChange={(e) => edit({ enabled: e.target.checked })} />
          On
        </label>
        {isDefault ? (
          <span className="badge ok">default</span>
        ) : (
          saved && (
            <button className="btn" onClick={makeDefault}>
              Make default
            </button>
          )
        )}
        <span className="grow" />
        <button className="btn danger" onClick={remove}>
          Remove
        </button>
      </div>
      <div className="row gap wrap">
        <label className="grow">
          Tags go to{" "}
          <span className="muted small">(for every kind of tag unless set otherwise under Tag kinds; public repositories only per kind)</span>
          <select value={c.tagService} onChange={(e) => edit({ tagService: e.target.value })}>
            <option value="">my tags (default)</option>
            {localTags.map((t) => (
              <option key={t.key} value={t.key}>
                {t.name}
              </option>
            ))}
            {c.tagService && !localTags.some((t) => t.key === c.tagService) && <option value={c.tagService}>(saved service)</option>}
          </select>
        </label>
      </div>
      <details className="hydrus-tag-details">
        <summary>
          Tag kinds: namespaces and tag services{" "}
          {Object.keys(c.tagRules).length > 0 && <span className="muted small">({Object.keys(c.tagRules).length} changed)</span>}
        </summary>
        <p className="muted small">
          Changing these sends the tags of files already in Hydrus again; tags sent before stay (nothing is removed).
        </p>
        <HydrusTagRules client={c} services={shown?.services ?? []} onChange={(tagRules) => edit({ tagRules })} />
      </details>
      {(domains.length > 0 || c.fileDomains.length > 0) && (
        <div>
          Files go into{" "}
          <span className="muted small">(none ticked: Hydrus's default, usually "my files"; files it has already are added too)</span>
          <div className="row gap wrap">
            {domains.map((d) => (
              <label key={d.key} className="check">
                <input type="checkbox" checked={c.fileDomains.includes(d.key)} onChange={(e) => toggleDomain(d.key, e.target.checked)} />
                {d.name}
              </label>
            ))}
            {c.fileDomains
              .filter((k) => !domains.some((d) => d.key === k))
              .map((k) => (
                <label key={k} className="check">
                  <input type="checkbox" checked onChange={() => toggleDomain(k, false)} />
                  <span className="muted">(saved domain, not seen in Hydrus now)</span>
                </label>
              ))}
          </div>
        </div>
      )}
      <HydrusPageOption on={c.page} name={c.pageName} onChange={edit} />
      <HydrusConfigs client={c} services={shown?.services ?? []} onChange={(presets) => edit({ presets })} />
      <label>
        Hydrus storage folders <span className="muted small">(optional, one per line: client_files, or where its f00…ff folders are; for playing files from Hydrus while it is closed)</span>
        <textarea
          rows={2}
          value={roots}
          placeholder={"C:\\Hydrus Network\\db\\client_files\nE:\\hydrus files"}
          onChange={(e) => {
            setRoots(e.target.value);
            edit({ storageRoots: e.target.value.split("\n").map((x) => x.trim()).filter(Boolean) });
          }}
        />
      </label>
      {saved && (
        <div className="row gap wrap">
          <button className="btn" onClick={() => void rebuild()} title="Find Hydrus's storage folders again (after moving them)">
            Rebuild folder map
          </button>
          <button className="btn" onClick={() => void resend()} title="Send all files and their tags, URLs and notes again">
            Send everything again
          </button>
          <button
            className="btn"
            title="Look up every file in this client again (deleted or imported in Hydrus since). Also happens daily on its own."
            onClick={() =>
              void api
                .hydrusRecheckFiles(c.id)
                .then(() => notify(`Re-checking files in ${c.name}…`))
                .catch((e) => notify(String(e), "err"))
            }
          >
            Re-check files
          </button>
          <button
            className="btn"
            disabled={busy === "find"}
            title="Look up the files of posts The Argonaut knows but hasn't downloaded (by hash, else by URL). Ones Hydrus has already, e.g. from its own downloaders, count as downloaded and won't be fetched."
            onClick={async () => {
              setBusy("find");
              try {
                const r = await api.hydrusFindFiles(c.id);
                notify(
                  r.checked
                    ? `${c.name}: ${r.found.toLocaleString()} of ${r.checked.toLocaleString()} files not downloaded yet are in Hydrus already`
                    : `${c.name}: no files left to look up`,
                );
              } catch (e) {
                notify(String(e), "err");
              } finally {
                setBusy(null);
              }
            }}
          >
            {busy === "find" ? "Looking…" : "Find files it has"}
          </button>
        </div>
      )}
      {requestErr && (
        <p className="err small">
          {requestErr}
        </p>
      )}
      {shown ? (
        <div className="hydrus-state small">
          <HydrusDot state={shown.state} /> <b>{STATE_LABEL[shown.state]}</b>
          {shown.message && <span className="muted"> · {shown.message}</span>}
          {shown.latencyMs != null && <span className="muted"> · {shown.latencyMs} ms</span>}
          {shown.apiVersion != null && <span className="muted"> · API v{shown.apiVersion}</span>}
          {shown.keyName && <span className="muted"> · key “{shown.keyName}”</span>}
          {tags.length > 0 && (
            <div className="muted">
              Tag services: {tags.map((t) => `${t.name}${t.tagRepository ? " (repository)" : ""}`).join(", ")}
            </div>
          )}
          {live && (live.synced > 0 || live.pending > 0) && (
            <div className="muted">
              {live.synced.toLocaleString()} files in Hydrus · {live.pending.toLocaleString()} waiting
              {live.activity && ` · ${live.activity}`}
            </div>
          )}
          {live && live.folders > 0 && (
            <div className={live.foldersUnreachable ? "err" : "muted"}>
              {live.folders} storage folders known
              {live.foldersUnreachable > 0 && ` · ${live.foldersUnreachable} can't be reached (drive unplugged or moved?)`}
            </div>
          )}
        </div>
      ) : (
        !saved && <p className="muted small">Not saved yet: test it, then save.</p>
      )}
    </div>
  );
}

function ProxyCard({ s, set }: { s: Settings; set: <K extends keyof Settings>(k: K, v: Settings[K]) => void }) {
  const p = s.proxy;
  const put = (patch: Partial<Settings["proxy"]>) => {
    const sameAccount = !(["scheme", "host", "port", "username"] as const)
      .some((key) => patch[key] !== undefined && patch[key] !== p[key]);
    set("proxy", { ...p, ...(sameAccount ? {} : { password: "", passwordSaved: false, clearPassword: false }), ...patch });
  };
  const [testing, setTesting] = useState(false);
  const [result, setResult] = useState<{ ok: boolean; text: string } | null>(null);
  const test = async () => {
    setTesting(true);
    setResult(null);
    try {
      setResult({ ok: true, text: await api.testProxy(p) });
    } catch (e) {
      setResult({ ok: false, text: String(e) });
    } finally {
      setTesting(false);
    }
  };
  return (
    <section className="card">
      <h2>Network proxy</h2>
      <p className="muted small">
        Used for everything the app does online: the sites, downloads, file hosts, thumbnails, playing files that aren't
        downloaded yet, and updates. Takes effect when you save.
      </p>
      <label>
        Connection
        <select value={p.mode} onChange={(e) => put({ mode: e.target.value as Settings["proxy"]["mode"] })}>
          <option value="system">System (the computer's proxy settings, or the HTTP_PROXY / HTTPS_PROXY variables)</option>
          <option value="none">Direct (no proxy)</option>
          <option value="manual">Manual proxy</option>
        </select>
      </label>
      {p.mode === "manual" && (
        <>
          <div className="row gap wrap">
            <label>
              Type
              <select value={p.scheme} onChange={(e) => put({ scheme: e.target.value as Settings["proxy"]["scheme"] })}>
                <option value="http">HTTP</option>
                <option value="https">HTTPS</option>
                <option value="socks5">SOCKS5</option>
                <option value="socks5h">SOCKS5 (names looked up by the proxy)</option>
              </select>
            </label>
            <label className="grow">
              Host
              <input placeholder="proxy.example.com or 192.168.1.10" value={p.host} onChange={(e) => put({ host: e.target.value })} />
            </label>
            <label>
              Port
              <input
                type="number"
                min={1}
                max={65535}
                value={p.port}
                onChange={(e) => put({ port: Math.max(1, Math.min(65535, Number(e.target.value) || 0)) })}
              />
            </label>
          </div>
          <div className="row gap wrap">
            <label className="grow">
              User name <span className="muted small">(optional)</span>
              <input value={p.username} autoComplete="off" onChange={(e) => put({ username: e.target.value })} />
            </label>
            {!p.clearPassword && <div className="grow">
              <SavedCredentialField saved={!!p.passwordSaved && !p.password} label="Password">
                <input type="password" aria-label="Proxy password" placeholder="Password (optional)"
                  value={p.password} autoComplete="new-password"
                  onChange={(e) => put({ password: e.target.value, clearPassword: false })} />
              </SavedCredentialField>
            </div>}
          </div>
          {p.passwordSaved && !p.password && !p.clearPassword && (
            <button type="button" className="btn small" onClick={() => put({ clearPassword: true })}>Forget proxy password</button>
          )}
          {p.clearPassword && <div className="row gap wrap">
            <span className="muted small">The saved password will be removed when you save.</span>
            <button type="button" className="btn small" onClick={() => put({ clearPassword: false })}>Keep password</button>
          </div>}
          <label>
            Don't use the proxy for <span className="muted small">comma separated: hosts, .domains, IP ranges</span>
            <input placeholder="localhost, 127.0.0.1, .example.com, 192.168.0.0/16" value={p.bypass} onChange={(e) => put({ bypass: e.target.value })} />
          </label>
        </>
      )}
      <div className="row gap">
        <button className="btn" onClick={() => void test()} disabled={testing}>
          {testing ? (
            <>
              <span className="spinner" /> Testing…
            </>
          ) : (
            "Test connection"
          )}
        </button>
        {result && <span className={`small ${result.ok ? "ok-text" : "err"}`}>{result.ok ? `✓ ${result.text}` : result.text}</span>}
      </div>
    </section>
  );
}

/** Linked accounts (the same creator on other platforms): following them
 * together, the background mapping, and sharing what it found. */
function LinkedAccountsCard({
  follow,
  map,
  onFollow,
  onMap,
  shared,
  onShared,
}: {
  follow: boolean;
  map: boolean;
  onFollow: (v: boolean) => void;
  onMap: (v: boolean) => void;
  shared: boolean;
  onShared: (v: boolean) => void;
}) {
  const qc = useQueryClient();
  const [syncing, setSyncing] = useState(false);
  const refresh = () => {
    for (const key of ["linkMapStatus", "linkedAccounts", "removedLinks", "accountSuggestions", "allCreators", "mergedCreatorPosts", "creatorCopies"]) {
      void qc.invalidateQueries({ queryKey: [key] });
    }
  };
  const sync = async () => {
    setSyncing(true);
    try {
      const r = await api.syncSharedCreatorLinks();
      notify(r.unchanged ? "Creator link cache is up to date" : `Imported ${r.added.toLocaleString()} links · ${r.blacklisted.toLocaleString()} blacklisted pairs`);
      refresh();
    } catch (e) { notify(String(e), "err"); }
    finally { setSyncing(false); }
  };
  const exportShared = async () => {
    const path = await saveDialog({ defaultPath: "linked_accounts.json", filters: [{ name: "JSON", extensions: ["json"] }] });
    if (!path) return;
    try {
      const [links, blacklist] = await api.exportSharedCreatorLinks(path);
      notify(`Saved ${links.toLocaleString()} link pairs · ${blacklist.toLocaleString()} blacklist pairs`);
    } catch (e) { notify(String(e), "err"); }
  };
  const status = useQuery({ queryKey: ["linkMapStatus"], queryFn: api.linkMapStatus, refetchInterval: 30_000 });
  const exportIt = async () => {
    const path = await saveDialog({ defaultPath: "stashddl_linked_accounts.zip", filters: [{ name: "Zip", extensions: ["zip"] }] });
    if (!path) return;
    try {
      const [links, read] = await api.exportLinkedAccounts(path);
      notify(`Saved ${links.toLocaleString()} links (${read.toLocaleString()} creators read)`);
    } catch (e) {
      notify(String(e), "err");
    }
  };
  const importIt = async () => {
    const path = await open({ multiple: false, filters: [{ name: "Linked accounts", extensions: ["zip", "json"] }] });
    if (!path || Array.isArray(path)) return;
    try {
      const [added, read] = await api.importLinkedAccounts(path);
      notify(`Imported ${added.toLocaleString()} new links${read ? ` (${read.toLocaleString()} creators read)` : ""}; blacklist applied`);
      refresh();
    } catch (e) {
      notify(String(e), "err");
    }
  };
  const st = status.data;
  return (
    <section className="card">
      <h2>Linked accounts</h2>
      <p className="muted small">
        The same creator on other platforms (Patreon, SubscribeStar, Fanbox, Gumroad…), as Kemono, Coomer and Pawchive list
        them. A creator page shows them after its sites, and the All sites list shows such a creator once.
      </p>
      <label className="check">
        <input type="checkbox" checked={follow} onChange={(e) => onFollow(e.target.checked)} />
        Following a creator also follows their linked accounts (and unfollowing unfollows them)
      </label>
      <label className="check">
        <input type="checkbox" checked={map} onChange={(e) => onMap(e.target.checked)} />
        Map every creator's linked accounts in the background (one creator every few seconds, most favorited first;
        followed creators' are always read)
      </label>
      <label className="check">
        <input type="checkbox" checked={shared} onChange={(e) => onShared(e.target.checked)} />
        Download the shared creator links and blacklist from Argonaut-Cache automatically
      </label>
      {st && (
        <div className="usage">
          <UsageBar total={Math.max(st.total, 1)} parts={[{ label: "read", bytes: st.done, tone: "accent" }]} />
          <span className="muted small">
            {st.done.toLocaleString()} of {st.total.toLocaleString()} Kemono and Coomer creators mapped (
            {st.total ? Math.floor((st.done / st.total) * 100) : 0}%) · {st.grouped.toLocaleString()} accounts in groups
          </span>
        </div>
      )}
      {!st && status.isLoading && <div className="muted small">Counting the creators mapped so far…</div>}
      {status.isError && <div className="small warn-text">Couldn't read the mapping progress: {String(status.error)}</div>}
      <div className="row gap">
        <button className="btn" onClick={sync} disabled={syncing}>{syncing ? "Syncing…" : "Sync shared links now"}</button>
        <button className="btn ghost" onClick={exportShared}>Export shared JSON…</button>
        <button className="btn ghost" onClick={exportIt}>Export local backup…</button>
        <button className="btn ghost" onClick={importIt}>
          Import…
        </button>
      </div>
      <p className="muted small">
        Shared JSON contains only platform IDs, link pairs and blacklist pairs. Review the file before contributing it
        to Argonaut-Cache; nothing is uploaded automatically. Blacklisted links always win over positive links,
        including manually added links. Local backups also keep mapping progress. The bundled map works offline.
      </p>
    </section>
  );
}
