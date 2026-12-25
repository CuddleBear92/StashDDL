import { useQuery } from "@tanstack/react-query";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, type CreatorProfileSocial, type SocialTarget } from "../lib/api";
import { notify } from "./Toasts";

// Bundled, local icons and fixed profile destinations. No icon requests,
// arbitrary URLs, name matching, or social-service lookups.
export const SOCIAL_SITES: Record<SocialTarget, { label: string; mark: string; href: (id: string) => string }> = {
  "social:x": { label: "X / Twitter", mark: "𝕏", href: id => `https://x.com/${id}` },
  "social:bluesky": { label: "Bluesky", mark: "B", href: id => `https://bsky.app/profile/${id}` },
  "social:instagram": { label: "Instagram", mark: "◎", href: id => `https://www.instagram.com/${id}/` },
  "social:deviantart": { label: "DeviantArt", mark: "dA", href: id => `https://www.deviantart.com/${id}` },
  "social:pixiv": { label: "Pixiv", mark: "p", href: id => `https://www.pixiv.net/en/users/${id}` },
};

export function SocialIcon({ target }: { target: SocialTarget }) {
  const info=SOCIAL_SITES[target];
  return <span className="site-dot social-identity-icon" data-social={target} title={info?.label ?? target} aria-hidden="true">{info?.mark ?? "?"}</span>;
}

function socialProfileUrl(target: SocialTarget, identifier: string): string | null {
  const info=SOCIAL_SITES[target];
  if (!info || !/^[a-z0-9_.-]+$/.test(identifier)) return null;
  // Defense in depth: even stale or malformed rows cannot choose a host,
  // path traversal or a different kind of social destination.
  const valid=target==="social:x" ? /^[a-z0-9_]{1,15}$/.test(identifier)
    : target==="social:instagram" ? /^(?!\.)(?!.*\.\.)[a-z0-9_.]{1,30}(?<!\.)$/.test(identifier)
    : target==="social:deviantart" ? /^[a-z0-9](?:[a-z0-9-]{0,18}[a-z0-9])?$/.test(identifier)
    : target==="social:pixiv" ? /^[1-9][0-9]{0,19}$/.test(identifier)
    : target==="social:bluesky" && identifier.length<=253 && identifier.split(".").length>=2
      && /^[a-z]/.test(identifier.split(".").at(-1)!) && identifier.split(".").every(label=>/^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(label));
  return valid ? info.href(encodeURIComponent(identifier)) : null;
}

export function SocialIdentityLink({ identity }: { identity: CreatorProfileSocial }) {
  const info=SOCIAL_SITES[identity.target];
  const url=socialProfileUrl(identity.target,identity.identifier);
  if (!url) return null;
  return <a className="btn ghost small row gap-xs" href={url} title={`Open ${info.label}: ${identity.identifier}`} aria-label={`${info.label}: ${identity.identifier}`} target="_blank" rel="noreferrer"
    onClick={e=>{e.preventDefault();void openUrl(url).catch(()=>notify("Could not open the social profile.","err"));}}>
    <SocialIcon target={identity.target}/>{identity.identifier}<span aria-hidden="true">↗</span>
  </a>;
}

export function CreatorSocialLinks({service,creatorId}:{service:string;creatorId:string}) {
  const {data}=useQuery({queryKey:["creatorProfileSocialLinks",service,creatorId],queryFn:()=>api.creatorProfileSocialLinks(service,creatorId),staleTime:60_000});
  if (!data?.length) return null;
  return <div className="row gap-xs wrap creator-social-links" aria-label="Known public social profiles">
    <span className="muted small">Social profiles</span>
    {data.map(identity=><SocialIdentityLink key={JSON.stringify([identity.target,identity.identifier])} identity={identity}/>)}
  </div>;
}
