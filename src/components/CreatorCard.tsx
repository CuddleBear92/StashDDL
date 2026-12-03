import { Link } from "react-router-dom";
import { useLinkState } from "../lib/nav";
import type { Creator } from "../lib/api";
import { formatRelative } from "../lib/media";
import { Thumb } from "./Thumb";
import { useCreatorMenu } from "./CreatorMenu";

export function CreatorCard({ c, followed, extra }: { c: Creator; followed?: boolean; extra?: React.ReactNode }) {
  const menu = useCreatorMenu();
  const state = useLinkState();
  return (
    <Link
      to={`/c/${c.site}/${c.service}/${encodeURIComponent(c.id)}`}
      state={state}
      className="creator-card"
      onContextMenu={(e) => menu({ site: c.site, service: c.service, id: c.id, name: c.displayName || c.name }, e)}
    >
      <Thumb url={c.bannerUrl} className="creator-banner" />
      <div className="creator-card-body">
        <Thumb
          url={c.avatarUrl}
          thumbhash={c.avatarThumbhash}
          className="avatar"
          fallback={<span>{c.name.slice(0, 1).toUpperCase()}</span>}
        />
        <div className="creator-card-text">
          <div className="creator-name" title={c.name}>
            {c.displayName || c.name}
            {followed && <span className="badge accent">following</span>}
          </div>
          <div className="muted small">
            <span className={`service svc-${c.service}`}>{c.service}</span>
            {c.postCount != null && <> · {c.postCount} posts</>}
            {c.favorited > 0 && <> · ♥ {c.favorited}</>}
          </div>
          {extra ?? <div className="muted small">updated {formatRelative(c.updated)}</div>}
        </div>
      </div>
    </Link>
  );
}
