import { useSites } from "../lib/site";
import type { HydrusClient, HydrusPreset, HydrusService } from "../lib/api";
import { HydrusTagRules } from "./HydrusTagRules";

/**
 * A client's other configs: each for files from some sites and services,
 * with its own file domains, tag service and tag kinds. A file whose site
 * and service fit several goes through all of them; one that fits none
 * uses the default config (the client's own settings above). A creator can
 * be set to any config on its page (Hydrus tags ▾).
 */
export function HydrusConfigs({
  client: c,
  services,
  onChange,
}: {
  client: HydrusClient;
  services: HydrusService[];
  onChange: (presets: HydrusPreset[]) => void;
}) {
  const sites = useSites();
  const siteList = (sites.data ?? []).filter((s) => s.id !== ("all" as never));
  const allServices = [...new Set(siteList.flatMap((s) => s.services))];
  const localTags = services.filter((s) => s.tagService && !s.tagRepository);
  const domains = services.filter((s) => s.fileDomain);
  const presets = c.presets ?? [];
  const put = (i: number, patch: Partial<HydrusPreset>) => onChange(presets.map((p, k) => (k === i ? { ...p, ...patch } : p)));
  const toggle = (list: string[], v: string) => (list.includes(v) ? list.filter((x) => x !== v) : [...list, v]);
  const label = (id: string) => siteList.find((s) => s.id === id)?.label ?? id;
  const usedFor = (p: HydrusPreset) => {
    if (!p.sites.length && !p.services.length) return "Only creators set to it";
    const s = p.sites.length ? p.sites.map(label).join(", ") : "Any site";
    const v = p.services.length ? p.services.join(", ") : "any service";
    return `${s} · ${v}`;
  };
  // Site and service pairs more than one config takes.
  const overlaps: string[] = [];
  for (const s of siteList) {
    for (const v of s.services) {
      const n = presets.filter(
        (p) => (p.sites.length || p.services.length) && (!p.sites.length || p.sites.includes(s.id)) && (!p.services.length || p.services.includes(v)),
      ).length;
      if (n > 1) overlaps.push(`${s.label} ${v}`);
    }
  }
  const add = () =>
    onChange([
      ...presets,
      { id: "", name: `Config ${presets.length + 1}`, sites: [], services: [], fileDomains: [], tagService: "", tagRules: { ...c.tagRules }, page: false, pageName: "The Argonaut" },
    ]);

  return (
    <div className="hydrus-configs">
      <div className="row between gap wrap">
        <span>
          Configs{" "}
          <span className="muted small">
            (for files from some sites or services: their own file domains and tag services; everything else uses the settings above)
          </span>
        </span>
        <button className="btn small" onClick={add}>
          + Add config
        </button>
      </div>
      {presets.map((p, i) => (
        <div key={p.id || `new-${i}`} className="hydrus-config card">
          <div className="row gap wrap">
            <input className="grow" value={p.name} onChange={(e) => put(i, { name: e.target.value })} placeholder="Name, e.g. OnlyFans, Art" />
            <button className="btn ghost small danger" onClick={() => onChange(presets.filter((_, k) => k !== i))}>
              Remove
            </button>
          </div>
          <details className="config-sources">
            <summary>
              Used for: <b>{usedFor(p)}</b>
            </summary>
            <div className="muted small">Sites (none: any site)</div>
            <div className="row gap wrap">
              {siteList.map((s) => (
                <button key={s.id} className={`chip${p.sites.includes(s.id) ? " on" : ""}`} onClick={() => put(i, { sites: toggle(p.sites, s.id) })}>
                  {p.sites.includes(s.id) ? "✓ " : ""}
                  {s.label}
                </button>
              ))}
            </div>
            <div className="muted small">Services (none: any service)</div>
            <div className="row gap wrap">
              {allServices.map((v) => (
                <button key={v} className={`chip${p.services.includes(v) ? " on" : ""}`} onClick={() => put(i, { services: toggle(p.services, v) })}>
                  {p.services.includes(v) ? "✓ " : ""}
                  {v}
                </button>
              ))}
            </div>
          </details>
          <div>
            Files go into <span className="muted small">(none ticked: the same as the default config)</span>
            <div className="row gap wrap">
              {domains.map((d) => (
                <label key={d.key} className="check">
                  <input
                    type="checkbox"
                    checked={p.fileDomains.includes(d.key)}
                    onChange={() => put(i, { fileDomains: toggle(p.fileDomains, d.key) })}
                  />
                  {d.name}
                </label>
              ))}
              {domains.length === 0 && <span className="muted small">Test the connection to list the file domains.</span>}
            </div>
          </div>
          <label>
            Tags go to
            <select value={p.tagService} onChange={(e) => put(i, { tagService: e.target.value })}>
              <option value="">the same as the default config</option>
              {localTags.map((t) => (
                <option key={t.key} value={t.key}>
                  {t.name}
                </option>
              ))}
              {p.tagService && !localTags.some((t) => t.key === p.tagService) && <option value={p.tagService}>(saved service)</option>}
            </select>
          </label>
          <HydrusPageOption on={p.page} name={p.pageName} onChange={(x) => put(i, x)} />
          <details className="hydrus-tag-details">
            <summary>Tag kinds: namespaces and tag services</summary>
            <HydrusTagRules
              client={{ ...c, tagService: p.tagService || c.tagService, tagRules: p.tagRules }}
              services={services}
              onChange={(tagRules) => put(i, { tagRules })}
            />
          </details>
        </div>
      ))}
      {overlaps.length > 0 && (
        <div className="notice small">
          Files from {overlaps.slice(0, 4).join(", ")}
          {overlaps.length > 4 ? ` and ${overlaps.length - 4} more` : ""} fit more than one config: they go through each of them (into all their
          file domains, with tags for all their tag services).
        </div>
      )}
    </div>
  );
}

/**
 * Show the files a config sends in a page (tab) of Hydrus: one with that
 * name is used, or made when missing.
 */
export function HydrusPageOption({
  on,
  name,
  onChange,
}: {
  on: boolean;
  name: string;
  onChange: (x: { page?: boolean; pageName?: string }) => void;
}) {
  return (
    <div className="row gap wrap">
      <label className="check" title="Each file sent is added to this page in Hydrus, for reviewing new files. A page with this name is used, or made when there's none (or it was closed).">
        <input type="checkbox" checked={on} onChange={(e) => onChange({ page: e.target.checked })} />
        Show new files in a Hydrus page
      </label>
      {on && (
        <>
          <input
            value={name}
            placeholder="The Argonaut"
            spellCheck={false}
            style={{ width: 180 }}
            onChange={(e) => onChange({ pageName: e.target.value })}
            onBlur={() => !name.trim() && onChange({ pageName: "The Argonaut" })}
          />
          <span className="muted small">Needs the access key's "manage pages" permission (Request access gives it).</span>
        </>
      )}
    </div>
  );
}
