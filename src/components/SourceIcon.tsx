import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { api, externalHost, type SiteId } from "../lib/api";
import { cached } from "../lib/media";
import { useSites } from "../lib/site";
import { useBoorus } from "./Boorus";

/** Icons of the external file hosts (the app's image cache allows these). */
const HOST_ICONS: Record<string, string> = {
  MEGA: "https://mega.nz/favicon.ico",
  "Google Drive": "https://drive.google.com/favicon.ico",
  catbox: "https://catbox.moe/favicon.ico",
  pixeldrain: "https://pixeldrain.com/favicon.ico",
  Dropbox: "https://www.dropbox.com/favicon.ico",
  RedGifs: "https://www.redgifs.com/favicon.ico",
  Gofile: "https://gofile.io/favicon.ico",
  MediaFire: "https://www.mediafire.com/favicon.ico",
  Bunkr: "https://bunkr.cr/favicon.ico",
  KrakenFiles: "https://krakenfiles.com/favicon.ico",
  Workupload: "https://workupload.com/favicon.ico",
  "files.fm": "https://files.fm/favicon.ico",
  OneDrive: "https://onedrive.live.com/favicon.ico",
  "Catbox Cloud": "https://catbox.moe/favicon.ico",
  webmshare: "https://webmshare.com/favicon.ico",
  Pixhost: "https://pixhost.to/favicon.ico",
  Pornhub: "https://www.pornhub.com/favicon.ico",
  Patreon: "https://www.patreon.com/favicon.ico",
};

/** The icon of where a file comes from: its file host, the booru (a
 * booru post queued for the creator: post id `booru-<key>-<id>`), else the
 * site. */
export function SourceIcon({ site, url, postId }: { site: SiteId; url: string; postId?: string }) {
  const sites = useSites();
  const boorus = useBoorus();
  const [failed, setFailed] = useState(false);
  const booruKey = postId?.match(/^booru-([a-z0-9_]+)-/)?.[1];
  const booru = booruKey ? boorus.sites.find((b) => b.key === booruKey) : undefined;
  const host = booru ? booru.label : externalHost(url);
  const info = sites.data?.find((s) => s.id === site);
  const label = host ? `${host} (${booru ? "for" : "linked from"} ${info?.label ?? site})` : (info?.label ?? site);
  const siteIcon = useQuery({
    queryKey: ["siteIcon", site],
    queryFn: () => api.siteIcon(site),
    enabled: !host,
    staleTime: Infinity,
  });
  const icon = booru ? `https://${booru.host}/favicon.ico` : host ? HOST_ICONS[host] : (siteIcon.data ?? null);
  if (!icon || failed) {
    return (
      <span className="src-icon src-icon-text" title={label}>
        {(host ?? info?.label ?? site).slice(0, 1).toUpperCase()}
      </span>
    );
  }
  return <img className="src-icon" src={cached(icon)} alt="" title={label} onError={() => setFailed(true)} draggable={false} />;
}
