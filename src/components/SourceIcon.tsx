import { useState } from "react";
import { externalHost, type SiteId } from "../lib/api";
import { booruIcon, fileHostIcon, useMirrorIcon } from "../lib/favicons";
import { booruPostOf, useSites } from "../lib/site";
import { useBoorus } from "./Boorus";

/** The icon of where a file comes from: its file host, the booru (a
 * booru post queued for the creator: post id `booru-<key>-<id>`), else the
 * site. */
export function SourceIcon({ site, url, postId }: { site: SiteId; url: string; postId?: string }) {
  const sites = useSites();
  const boorus = useBoorus();
  const [failed, setFailed] = useState(false);
  const booruKey = booruPostOf(postId)?.key;
  const booru = booruKey ? boorus.sites.find((b) => b.key === booruKey) : undefined;
  const host = booru ? booru.label : externalHost(url);
  const info = sites.data?.find((s) => s.id === site);
  const label = host ? `${host} (${booru ? "for" : "linked from"} ${info?.label ?? site})` : (info?.label ?? site);
  const siteIcon = useMirrorIcon(site, !host);
  const icon = booru ? booruIcon(booru.key, booru.host) : host ? fileHostIcon(host) : siteIcon;
  if (!icon || failed) {
    return (
      <span className="src-icon src-icon-text" title={label}>
        {(host ?? info?.label ?? site).slice(0, 1).toUpperCase()}
      </span>
    );
  }
  return <img className="src-icon" src={icon} alt="" title={label} onError={() => setFailed(true)} draggable={false} />;
}
