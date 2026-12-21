import { Link } from "react-router-dom";
import { useRef, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import type { Settings, SiteCheck, SiteId, SiteLimits } from "../lib/api";
import { useTauriEvent } from "../lib/events";
import { api } from "../lib/api";
import { useSites } from "../lib/site";

/**
 * Settings card: switch sites and services on/off, and check whether each
 * site actually works right now (API, thumbnails, a real file download).
 * Toggles change the draft settings; they apply on Save like the rest.
 */
export function SitesCard({ s, set }: { s: Settings; set: <K extends keyof Settings>(k: K, v: Settings[K]) => void }) {
  const sites = useSites();
  const [checks, setChecks] = useState<Partial<Record<SiteId, SiteCheck | "running">>>({});
  // File servers as last seen by a check (also the automatic re-checks of a
  // failing site) or a download; load sharing skips sites that fail.
  const health = useQuery({ queryKey: ["siteHealth"], queryFn: api.siteHealth, refetchInterval: 30_000 });
  useTauriEvent("site-health", () => health.refetch());

  // Order: the draft setting first, then any sites it doesn't mention.
  const all = sites.data ?? [];
  const rank = (id: string) => {
    const i = s.siteOrder.indexOf(id);
    return i < 0 ? 1000 + all.findIndex((x) => x.id === id) : i;
  };
  const ordered = [...all].sort((a, b) => rank(a.id) - rank(b.id));

  // Drag to reorder with pointer events (HTML5 drag-and-drop doesn't work
  // reliably inside the Windows webview).
  const listRef = useRef<HTMLDivElement>(null);
  const [dragging, setDragging] = useState<SiteId | null>(null);
  const startDrag = (id: SiteId, e: React.PointerEvent) => {
    e.preventDefault();
    setDragging(id);
    const ids = ordered.map((x) => x.id);
    let current = ids;
    const move = (ev: PointerEvent) => {
      const rows = Array.from(listRef.current?.querySelectorAll<HTMLElement>("[data-site-row]") ?? []);
      // Index of the row whose middle the pointer is above.
      let target = rows.length - 1;
      for (let i = 0; i < rows.length; i++) {
        const r = rows[i].getBoundingClientRect();
        if (ev.clientY < r.top + r.height / 2) {
          target = i;
          break;
        }
      }
      const from = current.indexOf(id);
      if (from === target) return;
      const next = current.filter((x) => x !== id);
      next.splice(target, 0, id);
      current = next;
      set("siteOrder", next);
    };
    const up = () => {
      setDragging(null);
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
  };
  const nudge = (id: SiteId, dir: -1 | 1) => {
    const ids = ordered.map((x) => x.id);
    const i = ids.indexOf(id);
    const j = i + dir;
    if (j < 0 || j >= ids.length) return;
    [ids[i], ids[j]] = [ids[j], ids[i]];
    set("siteOrder", ids);
  };

  const run = async (id: SiteId) => {
    setChecks((c) => ({ ...c, [id]: "running" }));
    try {
      const r = await api.checkSite(id);
      setChecks((c) => ({ ...c, [id]: r }));
    } catch (e) {
      setChecks((c) => ({ ...c, [id]: { site: id, ok: false, steps: [{ name: "Check", ok: false, ms: 0, detail: String(e) }] } }));
    }
  };

  const setLimit = (id: SiteId, defaults: SiteLimits, k: keyof SiteLimits, v: number) => {
    const cur = s.siteLimits[id] ?? defaults;
    set("siteLimits", { ...s.siteLimits, [id]: { ...cur, [k]: Math.max(0, v || 0) } });
  };
  const resetLimits = (id: SiteId) => {
    const next = { ...s.siteLimits };
    delete next[id];
    set("siteLimits", next);
  };

  const toggleSite = (id: SiteId, on: boolean) =>
    set("disabledSites", on ? s.disabledSites.filter((x) => x !== id) : [...s.disabledSites, id]);
  const toggleService = (id: SiteId, svc: string, on: boolean) => {
    const k = `${id}:${svc}`;
    set("hiddenServices", on ? s.hiddenServices.filter((x) => x !== k) : [...s.hiddenServices, k]);
  };

  return (
    <section className="card">
      <div className="row between wrap gap">
        <h2>Sites &amp; services</h2>
        <div className="row gap wrap">
          <Link className="btn small" to="/settings#accounts">Account settings</Link>
          <button className="btn" onClick={() => sites.data?.forEach((x) => run(x.id))}>
            Check all sites
          </button>
        </div>
      </div>
      <p className="muted small">
        Switched-off sites disappear from the app and their followed creators aren't checked. Hidden services are left
        out of search and feeds. Drag <b>⠿</b> to change the order in the sidebar. <b>Request limits</b> keep The Argonaut from hammering a
        site (sites can ban IPs that scrape too fast); Pawchive is slow by default because its admin has banned heavy
        scrapers. The overall download limit still applies on top. <b>Check</b> tests the site's API, a thumbnail, and a real file download from its file
        servers (the part that breaks when a site's storage is down).
      </p>
      <div ref={listRef}>
      {ordered.map((site, idx) => {
        const on = !s.disabledSites.includes(site.id);
        const c = checks[site.id];
        return (
          <div key={site.id} data-site-row className={`site-row ${on ? "" : "dim"} ${dragging === site.id ? "dragging" : ""}`}>
            <div className="row between wrap gap">
              <div className="row gap">
              <span
                className="drag-handle"
                title="Drag to reorder"
                onPointerDown={(e) => startDrag(site.id, e)}
              >
                ⠿
              </span>
              <span className="order-buttons">
                <button className="icon-btn" title="Move up" disabled={idx === 0} onClick={() => nudge(site.id, -1)}>
                  ▲
                </button>
                <button className="icon-btn" title="Move down" disabled={idx === ordered.length - 1} onClick={() => nudge(site.id, 1)}>
                  ▼
                </button>
              </span>
              <label className="check">
                <input type="checkbox" checked={on} onChange={(e) => toggleSite(site.id, e.target.checked)} />
                <b>{site.label}</b> <span className="muted small">{site.baseUrl}</span>
              </label>
              </div>
              <div className="row gap">
                {c && c !== "running" && (
                  <span className={`badge ${c.ok ? "ok" : "err"}`}>{c.ok ? "working" : "problem"}</span>
                )}
                {(() => {
                  const h = health.data?.find((x) => x.site === site.id);
                  if (!h) return null;
                  const mins = Math.max(0, Math.round((Date.now() / 1000 - h.checkedAt) / 60));
                  return (
                    <span
                      className={`muted small`}
                      title={`${h.detail}\n${h.checked ? "From a site check" : "From a download"}, ${mins} min ago${h.filesOk ? "" : ". Checked again every 10 minutes while downloads wait; other sites' copies are used meanwhile."}`}
                    >
                      files {h.filesOk ? "✓" : "✗ not working"} · {mins < 1 ? "just now" : `${mins} min ago`}
                    </span>
                  );
                })()}
                <button className="btn small" onClick={() => run(site.id)} disabled={c === "running"}>
                  {c === "running" ? (
                    <>
                      <span className="spinner" /> Checking…
                    </>
                  ) : (
                    "Check"
                  )}
                </button>
              </div>
            </div>
            {(() => {
              const d = site.defaultLimits;
              const l = s.siteLimits[site.id] ?? d;
              const custom = !!s.siteLimits[site.id];
              return (
                <div className="limits row gap wrap small">
                  <span className="muted">Request limits:</span>
                  <label title="How many files download from this site at the same time">
                    <input type="number" min={1} max={16} value={l.maxFiles} onChange={(e) => setLimit(site.id, d, "maxFiles", +e.target.value)} />
                    files at once
                  </label>
                  <label title="Pause after a file starts and after it finishes, before the next one starts from this site">
                    <input
                      type="number"
                      min={0}
                      step={0.5}
                      value={l.fileGapMs / 1000}
                      onChange={(e) => setLimit(site.id, d, "fileGapMs", Math.round(+e.target.value * 1000))}
                    />
                    s between files
                  </label>
                  <label title="Minimum pause between API and page requests to this site (browsing, checking followed creators, favorites)">
                    <input
                      type="number"
                      min={0.05}
                      step={0.05}
                      value={l.apiGapMs / 1000}
                      onChange={(e) => setLimit(site.id, d, "apiGapMs", Math.round(+e.target.value * 1000))}
                    />
                    s between requests
                  </label>
                  {custom && (
                    <button className="btn small" onClick={() => resetLimits(site.id)} title={`Default: ${d.maxFiles} at once, ${d.fileGapMs / 1000} s between files, ${d.apiGapMs / 1000} s between requests`}>
                      Reset to default
                    </button>
                  )}
                </div>
              );
            })()}
            <div className="chips">
              {site.services.map((svc) => {
                const shown = !s.hiddenServices.includes(`${site.id}:${svc}`);
                return (
                  <button
                    key={svc}
                    className={`chip ${shown ? "on" : ""}`}
                    disabled={!on}
                    title={shown ? "Shown. Click to hide." : "Hidden. Click to show."}
                    onClick={() => toggleService(site.id, svc, !shown)}
                  >
                    {shown ? "✓ " : ""}
                    {svc}
                  </button>
                );
              })}
            </div>
            {c && c !== "running" && (
              <ul className="check-steps">
                {c.steps.map((st) => (
                  <li key={st.name} className={st.ok ? "ok" : "err"}>
                    {st.ok ? "✓" : "✗"} <b>{st.name}</b> <span className="muted small">{(st.ms / 1000).toFixed(1)}s</span>
                    <div className="small">{st.detail}</div>
                  </li>
                ))}
              </ul>
            )}
          </div>
        );
      })}
      </div>
    </section>
  );
}
