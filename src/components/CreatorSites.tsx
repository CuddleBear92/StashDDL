import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { useNavigate } from "react-router-dom";
import { api, type Creator, type PostCopy, type SiteId } from "../lib/api";
import { cached, formatRelative } from "../lib/media";
import { SITE_IDS, SITE_LABELS, useSites } from "../lib/site";

/** The "All sites" mark: two overlapping rings. */
export function AllSitesIcon() {
  return (
    <svg className="site-dot" viewBox="0 0 16 16" aria-hidden="true">
      <circle cx="6" cy="6" r="4" fill="none" stroke="currentColor" strokeWidth="1.5" />
      <circle cx="10" cy="10" r="4" fill="none" stroke="currentColor" strokeWidth="1.5" />
    </svg>
  );
}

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
export function CreatorSites({
  current,
  others,
  merged,
  onMerged,
}: {
  current: Creator | undefined;
  others: Creator[];
  /** All sites' posts listed together (undefined: not offered). */
  merged?: boolean;
  onMerged?: (on: boolean) => void;
}) {
  const nav = useNavigate();
  const sites = useSites();
  if (!current) return null;
  const all = [current, ...others.filter((o) => o.site !== current.site)];
  all.sort((a, b) => b.updated - a.updated || SITE_IDS.indexOf(a.site) - SITE_IDS.indexOf(b.site));
  const label = (s: SiteId) => sites.data?.find((x) => x.id === s)?.label ?? s;
  return (
    <div className="creator-sites" role="group" aria-label="Sites this creator is on">
      {merged !== undefined && (
        <button
          type="button"
          className={`site-circle all-sites${merged ? " active" : ""}`}
          title="All sites: the posts of every site this creator is on, each post once"
          aria-pressed={merged}
          onClick={() => onMerged?.(true)}
        >
          <AllSitesIcon />
        </button>
      )}
      {all.map((c) => {
        const here = c.site === current.site;
        const lit = here && !merged;
        const name = c.displayName || c.name;
        return (
          <SiteCircle
            key={c.site}
            site={c.site}
            active={lit}
            title={`${label(c.site)}${lit ? " (open)" : merged !== undefined ? " only" : ""}: ${name}${c.updated ? `, updated ${formatRelative(c.updated)}` : ""}`}
            onClick={
              lit
                ? undefined
                : here
                  ? () => onMerged?.(false)
                  : () => nav(`/c/${c.site}/${c.service}/${encodeURIComponent(c.id)}${merged !== undefined ? "?only=1" : ""}`)
            }
          />
        );
      })}
    </div>
  );
}

/**
 * The sites a post is on (the creator's copies), with All sites first: the
 * post page's version of the creator page's row.
 */
export function PostSites({
  copies,
  current,
  merged,
  has,
  textFrom,
  onAll,
  onSite,
}: {
  copies: PostCopy[];
  current: SiteId;
  merged: boolean;
  /** The sites known to have the post (merged view); others are dimmed. */
  has?: SiteId[];
  textFrom?: SiteId;
  onAll: () => void;
  onSite: (c: PostCopy) => void;
}) {
  if (copies.length < 2) return null;
  return (
    <div className="creator-sites post-sites" role="group" aria-label="Sites this post is on">
      <button
        type="button"
        className={`site-circle all-sites${merged ? " active" : ""}`}
        title="All sites: this post as all of the creator's sites have it (each file once; the text of the copy updated last)"
        aria-pressed={merged}
        onClick={merged ? undefined : onAll}
      >
        <AllSitesIcon />
      </button>
      {copies.map((c) => {
        const lit = !merged && c.site === current;
        const missing = !!has && !has.includes(c.site);
        return (
          <span key={c.site} className={missing ? "site-missing" : undefined}>
            <SiteCircle
              site={c.site}
              active={lit}
              title={`${SITE_LABELS[c.site]}${lit ? " (open)" : " only"}${missing ? ": doesn't have this post" : ""}${merged && textFrom === c.site ? " · the text shown is from here (updated last)" : ""}`}
              onClick={lit ? undefined : () => onSite(c)}
            />
          </span>
        );
      })}
    </div>
  );
}

/** A site's favicon, small, for cards. */
export function SiteDot({ site }: { site: SiteId }) {
  const [failed, setFailed] = useState(false);
  const icon = useQuery({ queryKey: ["siteIcon", site], queryFn: () => api.siteIcon(site), staleTime: Infinity });
  return icon.data && !failed ? (
    <img className="site-dot" src={cached(icon.data)} alt="" draggable={false} onError={() => setFailed(true)} />
  ) : (
    <span className="site-dot">{SITE_LABELS[site].slice(0, 1)}</span>
  );
}

/** Which sites an entry of a merged list is on: the shown one first. */
export function SiteDots({ sites }: { sites: SiteId[] }) {
  const list = sites.filter((s, i) => sites.indexOf(s) === i);
  return (
    <span className="site-dots" title={`On ${list.map((s) => SITE_LABELS[s]).join(", ")}`}>
      {list.map((s) => (
        <SiteDot key={s} site={s} />
      ))}
    </span>
  );
}
