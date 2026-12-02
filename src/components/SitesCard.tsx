import { useState } from "react";
import type { Settings, SiteCheck, SiteId } from "../lib/api";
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

  const run = async (id: SiteId) => {
    setChecks((c) => ({ ...c, [id]: "running" }));
    try {
      const r = await api.checkSite(id);
      setChecks((c) => ({ ...c, [id]: r }));
    } catch (e) {
      setChecks((c) => ({ ...c, [id]: { site: id, ok: false, steps: [{ name: "Check", ok: false, ms: 0, detail: String(e) }] } }));
    }
  };

  const toggleSite = (id: SiteId, on: boolean) =>
    set("disabledSites", on ? s.disabledSites.filter((x) => x !== id) : [...s.disabledSites, id]);
  const toggleService = (id: SiteId, svc: string, on: boolean) => {
    const k = `${id}:${svc}`;
    set("hiddenServices", on ? s.hiddenServices.filter((x) => x !== k) : [...s.hiddenServices, k]);
  };

  return (
    <section className="card">
      <div className="row between">
        <h2>Sites &amp; services</h2>
        <button className="btn" onClick={() => sites.data?.forEach((x) => run(x.id))}>
          Check all sites
        </button>
      </div>
      <p className="muted small">
        Switched-off sites disappear from the app and their followed creators aren't checked. Hidden services are left
        out of search and feeds. <b>Check</b> tests the site's API, a thumbnail, and a real file download from its file
        servers (the part that breaks when a site's storage is down).
      </p>
      {sites.data?.map((site) => {
        const on = !s.disabledSites.includes(site.id);
        const c = checks[site.id];
        return (
          <div key={site.id} className={`site-row ${on ? "" : "dim"}`}>
            <div className="row between wrap gap">
              <label className="check">
                <input type="checkbox" checked={on} onChange={(e) => toggleSite(site.id, e.target.checked)} />
                <b>{site.label}</b> <span className="muted small">{site.baseUrl}</span>
              </label>
              <div className="row gap">
                {c && c !== "running" && (
                  <span className={`badge ${c.ok ? "ok" : "err"}`}>{c.ok ? "working" : "problem"}</span>
                )}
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
    </section>
  );
}
