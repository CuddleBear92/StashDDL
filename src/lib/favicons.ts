import { useQuery } from "@tanstack/react-query";
import { api, type SiteId } from "./api";
import { cached } from "./media";

// Imported into the frontend build, so known providers' icons work offline.
const icons = import.meta.glob<string>("../assets/favicons/*/*.png", { eager: true, query: "?url", import: "default" });
const booruIcons: Record<string, string> = Object.fromEntries(
  Object.entries(import.meta.glob<string>("../assets/boorus/*.{ico,png}", { eager: true, query: "?url", import: "default" })).map(
    ([path, url]) => [path.split("/").pop()!.replace(/\.(ico|png)$/, ""), url],
  ),
);
const favicon = (group: string, key: string) => icons[`../assets/favicons/${group}/${key}.png`];

export const booruIcon = (key: string, host?: string): string | undefined =>
  booruIcons[key] ?? (host ? cached(`https://${host}/favicon.ico`) : undefined);

export function useMirrorIcon(site: SiteId, enabled = true) {
  const local = favicon("mirrors", site);
  const remote = useQuery({
    queryKey: ["siteIcon", site],
    queryFn: () => api.siteIcon(site),
    enabled: enabled && !local,
    staleTime: Infinity,
  });
  return local ?? cached(remote.data);
}

/** Bundled icon only; listing profiles must not fetch remote icons per row. */
export const platformIcon = (service: string) => favicon("services", service);

export function usePlatformIcon(service: string) {
  const local = platformIcon(service);
  const remote = useQuery({
    queryKey: ["serviceIcon", service],
    queryFn: () => api.serviceIcon(service),
    enabled: !local,
    staleTime: Infinity,
  });
  return local ?? cached(remote.data);
}

const hostDomains: Record<string, string> = {
  mega: "mega.nz",
  "google-drive": "drive.google.com",
  catbox: "catbox.moe",
  pixeldrain: "pixeldrain.com",
  dropbox: "www.dropbox.com",
  redgifs: "www.redgifs.com",
  gofile: "gofile.io",
  filen: "filen.io",
  mediafire: "www.mediafire.com",
  bunkr: "bunkr.cr",
  krakenfiles: "krakenfiles.com",
  workupload: "workupload.com",
  "files.fm": "files.fm",
  onedrive: "onedrive.live.com",
  webmshare: "webmshare.com",
  pixhost: "pixhost.to",
  pornhub: "www.pornhub.com",
  patreon: "www.patreon.com",
};

export function fileHostIcon(host: string): string | undefined {
  const normalized = host.toLowerCase().replaceAll(" ", "-");
  const aliases: Record<string, string> = { googledrive: "google-drive", filesfm: "files.fm", catboxcloud: "catbox", "catbox-cloud": "catbox" };
  const key = aliases[normalized] ?? normalized;
  const domain = hostDomains[key];
  return (key === "patreon" ? favicon("services", key) : favicon("hosts", key))
    ?? (domain ? cached(`https://${domain}/favicon.ico`) : undefined);
}
