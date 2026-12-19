import { formatDate } from "../lib/media";
import { useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { save } from "@tauri-apps/plugin-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, type SiteId, type Settings } from "../lib/api";
import { PostOverlay, type OverlayPost } from "./PostOverlay";
import { notify } from "./Toasts";

type Set = <K extends keyof Settings>(k: K, v: Settings[K]) => void;

/** Download sources on/off: each site's own files and each external host. */
export function SourcesCard({ s, set }: { s: Settings; set: Set }) {
  const sources = useQuery({ queryKey: ["downloadSources"], queryFn: api.downloadSources, staleTime: Infinity });
  const toggle = (key: string, on: boolean) =>
    set("disabledSources", on ? s.disabledSources.filter((x) => x !== key) : [...s.disabledSources, key]);
  const list = sources.data ?? [];
  const group = (external: boolean) => (
    <div className="chips">
      {list
        .filter((x) => x.external === external)
        .map((x) => {
          const on = !s.disabledSources.includes(x.key);
          return (
            <button
              key={x.key}
              className={`chip ${on ? "on" : ""}`}
              title={on ? "Files are downloaded from here. Click to switch off." : "Switched off: files from here are skipped. Click to switch on."}
              onClick={() => toggle(x.key, !on)}
            >
              {on ? "✓ " : ""}
              {x.label}
            </button>
          );
        })}
    </div>
  );
  return (
    <section className="card">
      <h2>Download sources</h2>
      <p className="muted small">
        Where files are downloaded from. A switched-off source is skipped: a site still lists its creators and posts,
        but only the files the posts link to on other hosts are downloaded (e.g. switch off Pawchive's own files to get
        only the MEGA and Google Drive links). Files already queued wait until the source is on again. When a host says
        to slow down or its download quota is used up (MEGA), all its downloads wait and start again by themselves.
      </p>
      <div className="small muted">The sites' own files</div>
      {group(false)}
      <div className="small muted" style={{ marginTop: 8 }}>
        Linked file hosts {!s.downloadExternalLinks && "(off: downloading linked files is switched off above)"}
      </div>
      {group(true)}
    </section>
  );
}

/** Log of external link hosts that can't be downloaded from yet. */
export function UnsupportedHostsCard({ s, set }: { s: Settings; set: Set }) {
  const qc = useQueryClient();
  const hosts = useQuery({ queryKey: ["unsupportedHosts"], queryFn: api.unsupportedHosts });
  const scan = useQuery({ queryKey: ["linkScanStatus"], queryFn: api.linkScanStatus, refetchInterval: 10_000 });
  const [open, setOpen] = useState<string | null>(null);
  const [preview, setPreview] = useState<OverlayPost | null>(null);
  const [showIgnored, setShowIgnored] = useState(false);
  const [adding, setAdding] = useState("");
  // Hosts ignored since the last save are hidden right away.
  const visible = (hosts.data ?? []).filter(
    (h) => !s.ignoredLinkHosts.some((i) => h.host === i || h.host.endsWith(`.${i}`)),
  );
  const ignore = (host: string) => {
    const h = host.trim().toLowerCase().replace(/^https?:\/\//, "").replace(/^www\./, "").split("/")[0];
    if (h && !s.ignoredLinkHosts.includes(h)) set("ignoredLinkHosts", [...s.ignoredLinkHosts, h].sort());
  };
  const exportJson = async () => {
    const path = await save({
      defaultPath: "stashddl-unsupported-hosts.json",
      filters: [{ name: "JSON", extensions: ["json"] }],
    });
    if (!path) return;
    try {
      await api.exportUnsupportedHosts(path);
      notify("Saved the list");
    } catch (e) {
      notify(String(e), "err");
    }
  };
  const forget = async (host: string) => {
    await api.forgetLinkHost(host);
    qc.invalidateQueries({ queryKey: ["unsupportedHosts"] });
  };
  return (
    <section className="card">
      <div className="row between wrap gap">
        <h2>Unsupported link hosts</h2>
        <div className="row gap">
          <button className="btn" onClick={() => hosts.refetch()}>
            Refresh
          </button>
          <button className="btn" onClick={exportJson} disabled={!visible.length}>
            Export JSON
          </button>
        </div>
      </div>
      <p className="muted small">
        Hosts that posts link to which The Argonaut can't download from yet, with a few of the posts. Export the list to
        request support for a host. <b>Ignore</b> hides a host for good (social sites and creator platforms are ignored
        from the start); ignoring takes effect when you save.
      </p>
      <label className="check">
        <input type="checkbox" checked={s.scanCreatorLinks} onChange={(e) => set("scanCreatorLinks", e.target.checked)} />
        Read and keep all posts of my favorite and followed creators (and the same creators on the other sites), slowly in the
        background: their text and links, not their files
      </label>
      {s.scanCreatorLinks && scan.data && scan.data.creators > 0 && (
        <div className="muted small">
          {scan.data.waiting
            ? `Paused: ${scan.data.waiting}`
            : scan.data.postsLeft > 0
              ? `${scan.data.postsLeft.toLocaleString()} post${scan.data.postsLeft === 1 ? "" : "s"} left to read across ${scan.data.creators} creators${scan.data.current ? ` · now: ${scan.data.current}` : ""}`
              : scan.data.running
                ? `Reading post lists of ${scan.data.creators} creators${scan.data.current ? ` · now: ${scan.data.current}` : ""}`
                : `All ${scan.data.creators} creators' posts read; new posts are read as they come.`}
        </div>
      )}
      {hosts.isLoading ? (
        <div className="muted small">Loading…</div>
      ) : !visible.length ? (
        <div className="muted small">None seen yet. Hosts show up here as posts are read.</div>
      ) : (
        <div className="link-hosts">
          {visible.map((h) => (
            <div key={h.host} className="link-host">
              <div className="row between wrap gap">
                <div className="row gap">
                  <button className="link-btn" onClick={() => setOpen(open === h.host ? null : h.host)} title="Show example posts">
                    {open === h.host ? "▾" : "▸"} <b>{h.host}</b>
                  </button>
                  <span className="muted small">
                    {h.posts.toLocaleString()} post{h.posts === 1 ? "" : "s"} · last seen {formatDate(h.lastSeen)}
                  </span>
                </div>
                <div className="row gap">
                  <button className="btn small" onClick={() => openUrl(`https://${h.host}`)}>
                    Open site
                  </button>
                  <button className="btn small" onClick={() => ignore(h.host)} title="Never list this host">
                    Ignore
                  </button>
                  <button className="btn small" onClick={() => forget(h.host)} title="Clear it from the list (listed again when seen again)">
                    Clear
                  </button>
                </div>
              </div>
              {open === h.host && (
                <ul className="link-host-examples small">
                  {h.examples.map((e) => (
                    <li key={`${e.site}/${e.service}/${e.creatorId}/${e.postId}`}>
                      <button
                        className="link-btn"
                        title="Preview the post"
                        onClick={() => setPreview({ site: e.site as SiteId, service: e.service, creatorId: e.creatorId, postId: e.postId })}
                      >
                        {e.site} · {e.service} · post {e.postId}
                      </button>{" "}
                      <button className="link-btn muted" onClick={() => openUrl(e.link)} title={e.link}>
                        {e.link.length > 80 ? `${e.link.slice(0, 80)}…` : e.link}
                      </button>
                    </li>
                  ))}
                </ul>
              )}
            </div>
          ))}
        </div>
      )}
      <div style={{ marginTop: 10 }}>
        <button className="link-btn small" onClick={() => setShowIgnored(!showIgnored)}>
          {showIgnored ? "▾" : "▸"} Ignored hosts ({s.ignoredLinkHosts.length})
        </button>
        {showIgnored && (
          <>
            <div className="chips">
              {s.ignoredLinkHosts.map((h) => (
                <button
                  key={h}
                  className="chip on"
                  title="Click to list this host again"
                  onClick={() => set("ignoredLinkHosts", s.ignoredLinkHosts.filter((x) => x !== h))}
                >
                  {h} ✕
                </button>
              ))}
            </div>
            <form
              className="row gap"
              onSubmit={(e) => {
                e.preventDefault();
                ignore(adding);
                setAdding("");
              }}
            >
              <input placeholder="Host to ignore, e.g. example.com" value={adding} onChange={(e) => setAdding(e.target.value)} />
              <button className="btn small" type="submit" disabled={!adding.trim()}>
                Ignore
              </button>
            </form>
          </>
        )}
      </div>
      {preview && <PostOverlay post={preview} onClose={() => setPreview(null)} />}
    </section>
  );
}
