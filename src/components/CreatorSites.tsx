import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { useNavigate } from "react-router-dom";
import { api, type Creator, type SiteId } from "../lib/api";
import { cached, formatRelative } from "../lib/media";
import { SITE_IDS, useSites } from "../lib/site";

/** A site's favicon in a round button. */
function SiteCircle({ site, active, title, onClick }: { site: SiteId; active: boolean; title: string; onClick?: () => void }) {
  const sites = useSites();
  const [failed, setFailed] = useState(false);
  const icon = useQuery({ queryKey: ["siteIcon", site], queryFn: () => api.siteIcon(site), staleTime: Infinity });
  const label = sites.data?.find((s) => s.id === site)?.label ?? site;
  return (
    <button
      type="button"
      className={`site-circle${active ? " active" : ""}`}
      title={title}
      aria-label={label}
      aria-pressed={active}
      onClick={onClick}
    >
      {icon.data && !failed ? (
        <img src={cached(icon.data)} alt="" draggable={false} onError={() => setFailed(true)} />
      ) : (
        <span>{label.slice(0, 1).toUpperCase()}</span>
      )}
    </button>
  );
}

/**
 * Every site the creator is on, as round favicons: the open one lit. Ordered
 * by when each site last updated them (then by site), so the row looks the
 * same on all of the creator's pages.
 */
export function CreatorSites({ current, others }: { current: Creator | undefined; others: Creator[] }) {
  const nav = useNavigate();
  const sites = useSites();
  if (!current) return null;
  const all = [current, ...others.filter((o) => o.site !== current.site)];
  all.sort((a, b) => b.updated - a.updated || SITE_IDS.indexOf(a.site) - SITE_IDS.indexOf(b.site));
  const label = (s: SiteId) => sites.data?.find((x) => x.id === s)?.label ?? s;
  return (
    <div className="creator-sites" role="group" aria-label="Sites this creator is on">
      {all.map((c) => {
        const here = c.site === current.site;
        const name = c.displayName || c.name;
        return (
          <SiteCircle
            key={c.site}
            site={c.site}
            active={here}
            title={`${label(c.site)}${here ? " (open)" : ""}: ${name}${c.updated ? `, updated ${formatRelative(c.updated)}` : ""}`}
            onClick={here ? undefined : () => nav(`/c/${c.site}/${c.service}/${encodeURIComponent(c.id)}`)}
          />
        );
      })}
    </div>
  );
}
