import { useState } from "react";
import { useMirrorIcon, usePlatformIcon } from "../lib/favicons";
import { useNavigate } from "react-router-dom";
import { type Creator, type LinkedAccount, type PostCopy, type SiteId } from "../lib/api";
import { formatRelative } from "../lib/media";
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
function SiteCircle({ site, active, title, onClick, disabled }: { site: SiteId; active: boolean; title: string; onClick?: () => void; disabled?: boolean }) {
  const sites = useSites();
  const [failed, setFailed] = useState(false);
  const icon = useMirrorIcon(site);
  const label = sites.data?.find((s) => s.id === site)?.label ?? site;
  return (
    <button
      type="button"
      className={`site-circle${active ? " active" : ""}`}
      title={title}
      aria-label={label}
      aria-pressed={active}
      disabled={disabled}
      onClick={onClick}
    >
      {icon && !failed ? (
        <img src={icon} alt="" draggable={false} onError={() => setFailed(true)} />
      ) : (
        <span>{label.slice(0, 1).toUpperCase()}</span>
      )}
    </button>
  );
}

/** A platform's icon (Patreon, Fanbox…) in a round button. */
export function ServiceCircle({ service, active, title, onClick }: { service: string; active: boolean; title: string; onClick?: () => void }) {
  const [failed, setFailed] = useState(false);
  const icon = usePlatformIcon(service);
  return (
    <button
      type="button"
      className={`site-circle service-circle${active ? " active" : ""}`}
      title={title}
      aria-label={service}
      aria-pressed={active}
      onClick={onClick}
    >
      {icon && !failed ? (
        <img src={icon} alt="" draggable={false} onError={() => setFailed(true)} />
      ) : (
        <span>{service.slice(0, 1).toUpperCase()}</span>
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
  hasCopies,
  onMerged,
  accounts,
  away,
  onBack,
  extra,
}: {
  current: Creator | undefined;
  others: Creator[];
  /** All sites selected; the current service may have just one copy. */
  merged: boolean;
  hasCopies: boolean;
  onMerged?: (on: boolean) => void;
  /** The creator's linked accounts (other platforms): after a divider, the
   * open platform lit, the others opening their pages. */
  accounts?: LinkedAccount[];
  /** Something else (a booru) is open instead of the sites' posts. */
  away?: boolean;
  onBack?: () => void;
  /** More circles at the end (the boorus). */
  extra?: React.ReactNode;
}) {
  const nav = useNavigate();
  const sites = useSites();
  if (!current) return null;
  const all = [current, ...others.filter((o) => o.site !== current.site)];
  const targets = new Map<SiteId, (Pick<Creator, "site" | "service" | "id" | "name" | "updated"> & { empty: boolean; account?: LinkedAccount })[]>();
  for (const c of all) {
    targets.set(c.site, [{ ...c, name: c.displayName || c.name, empty: c.postCount === 0 }]);
  }
  for (const a of accounts ?? []) {
    for (const site of a.availableSites ?? []) {
      const rows = targets.get(site) ?? [];
      if (!rows.some((r) => r.service === a.service && r.id === a.id)) {
        targets.set(site, [...rows, { site, service: a.service, id: a.id, name: a.name, updated: 0, empty: false, account: a }]);
      }
    }
  }
  const hasMerged = hasCopies || targets.size > 1;
  const allSitesView = hasMerged && merged;
  const primary = Array.from(targets, ([, rows]) =>
    rows.find((r) => r.service === current.service && !r.empty) ?? rows.find((r) => !r.empty) ?? rows[0]);
  primary.sort((a, b) => b.updated - a.updated || SITE_IDS.indexOf(a.site) - SITE_IDS.indexOf(b.site));
  const services = new Map<string, typeof primary[number]>();
  for (const c of [...(targets.get(current.site) ?? []), ...(allSitesView ? Array.from(targets.values()).flat() : [])]) {
    if (c.empty || c.service === current.service && c.id === current.id) continue;
    const key = `${c.service}:${c.id}`;
    if (!services.has(key)) services.set(key, c);
  }
  const open = (c: typeof primary[number], only: boolean) =>
    nav(`/c/${c.site}/${c.service}/${encodeURIComponent(c.id)}${only ? "?only=1" : ""}`);
  const label = (s: SiteId) => sites.data?.find((x) => x.id === s)?.label ?? s;
  return (
    <div className="creator-sites" role="group" aria-label="Sites this creator is on">
      {hasMerged && (
        <button
          type="button"
          className={`site-circle all-sites${allSitesView && !away ? " active" : ""}`}
          title="All sites: posts for this service from all mirrors, each post once"
          aria-label="All sites"
          aria-pressed={allSitesView && !away}
          onClick={() => {
            if (away) onBack?.();
            onMerged?.(true);
          }}
        >
          <AllSitesIcon />
        </button>
      )}
      {primary.map((c) => {
        const here = c.site === current.site;
        const same = here && c.service === current.service && c.id === current.id;
        const lit = here && !allSitesView && !away;
        return (
          <SiteCircle
            key={c.site}
            site={c.site}
            active={lit}
            disabled={!here && c.empty}
            title={`${label(c.site)}${lit ? " (open)" : hasMerged ? " only" : ""}: ${c.name} (${c.service})${c.updated ? `, updated ${formatRelative(c.updated)}` : ""}`}
            onClick={
              lit && same
                ? undefined
                : same
                  ? () => {
                      if (away) onBack?.();
                      if (allSitesView) onMerged?.(false);
                    }
                  : () => open(c, hasMerged)
            }
          />
        );
      })}
      {!!(accounts?.length || services.size) && (
        <>
          <span className="sites-divider" aria-hidden="true" />
          <ServiceCircle
            service={current.service}
            active={!away}
            title={`${current.service}${away ? "" : " (open)"}: ${current.displayName || current.name}`}
            onClick={away ? onBack : undefined}
          />
          {Array.from(services, ([key, a]) => (
            <ServiceCircle
              key={key}
              service={a.service}
              active={false}
              title={`${a.service}: ${a.name} on ${label(a.site)}${a.account?.followed ? " (followed)" : ""}${a.account?.source ? `\nLinked on ${a.account.source}` : ""}`}
              onClick={() => open(a, hasMerged && !allSitesView)}
            />
          ))}
        </>
      )}
      {extra}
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
  textFrom,
  onAll,
  onSite,
}: {
  /** The sites that have the post. */
  copies: PostCopy[];
  current: SiteId;
  merged: boolean;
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
        return (
          <span key={c.site}>
            <SiteCircle
              site={c.site}
              active={lit}
              title={`${SITE_LABELS[c.site]}${lit ? " (open)" : " only"}${merged && textFrom === c.site ? " · the text shown is from here (updated last)" : ""}`}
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
  const icon = useMirrorIcon(site);
  return icon && !failed ? (
    <img className="site-dot" src={icon} alt="" draggable={false} onError={() => setFailed(true)} />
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
