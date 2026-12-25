import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState, Fragment } from "react";
import { useNavigate } from "react-router-dom";
import { appCreatorPath, useLinkState } from "../lib/nav";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { open, save } from "@tauri-apps/plugin-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, type CreatorProfile, type CreatorProfileAccount, type CreatorProfileQuery, type CreatorProfileCounts, type CreatorProfileUploadPreview, type CreatorProfileUploadReceipt, type LinkedAccount, type SocialTarget } from "../lib/api";
import { booruIcon, platformIcon } from "../lib/favicons";
import { formatBytes } from "../lib/media";
import { ask } from "../lib/ask";
import { useTauriEvent } from "../lib/events";
import { useBoorus } from "../components/Boorus";
import { useSites } from "../lib/site";
import { notify } from "../components/Toasts";
import { SOCIAL_SITES, SocialIcon, SocialIdentityLink } from "../components/CreatorSocialLinks";

const profilesKey = ["creatorProfiles"];
const PAGE_SIZE = 40;

// A settings visit may be interrupted by opening a creator. Preserve the
// current listing for this app session; ScrollRestorer restores the main pane.
const rememberedProfiles = {
  loaded: false,
  raw: "",
  page: { query: "", offset: 0 },
  opened: null as string | null,
};

function SiteMark({ site, board = false }: { site: string; board?: boolean }) {
  const icon = board ? booruIcon(site) : platformIcon(site);
  return icon ? <img className="site-dot" src={icon} alt="" aria-hidden="true" draggable={false} /> :
    <span className="site-dot" aria-hidden="true">{site.slice(0, 1).toUpperCase()}</span>;
}

function CountSummary({ value }: { value: CreatorProfileCounts }) {
  return <span>{value.links.toLocaleString()} link pairs · {value.booruQueries.toLocaleString()} Booru queries · {(value.socialQueries ?? 0).toLocaleString()} social identifiers · {(value.displayNames ?? 0).toLocaleString()} chosen display names · {(value.blacklist + value.booruBlacklist + (value.socialBlacklist ?? 0)).toLocaleString()} blacklist entries</span>;
}

function AccountLine({ a }: { a: CreatorProfileAccount }) {
  return <span className="row gap-xs wrap">
    <SiteMark site={a.service} />
    <span>{a.service}:{a.id}</span>
    {a.name && a.name !== a.id && <span className="muted">{a.name}</span>}
  </span>;
}

function QueryLine({ q, onBlock, busy }: { q: CreatorProfileQuery; onBlock?: () => void; busy?: boolean }) {
  return <div className="row gap-xs wrap">
    <SiteMark site={q.booru} board />
    <span>{q.booru}: <code>{q.query}</code></span>
    {onBlock && <button className="btn ghost small" type="button" disabled={busy} onClick={onBlock}>Blacklist query</button>}
  </div>;
}

function ProfileDetails({ profile: p, changed }: { profile: CreatorProfile; changed: () => void }) {
  const [mode, setMode] = useState<"text" | "account" | "default">(p.displayName?.mode ?? "default");
  const [name, setName] = useState(p.displayName?.mode === "text" ? p.displayName.value : "");
  const [account, setAccount] = useState(p.displayName?.mode === "account" ? p.displayName.value : `${p.accounts[0]?.service ?? p.service}:${p.accounts[0]?.id ?? p.creatorId}`);
  const [busy, setBusy] = useState(false);
  const [socialTarget, setSocialTarget] = useState<SocialTarget>("social:x");
  const [socialIdentifier, setSocialIdentifier] = useState("");
  const socials=p.socialQueries ?? [];
  const blockedSocials=p.blockedSocials ?? [];
  async function run(work: () => Promise<void>, message: string) {
    setBusy(true);
    try { await work(); changed(); notify(message); }
    catch (e) { notify(String(e), "err"); }
    finally { setBusy(false); }
  }

  return <div className="creator-profile-details">
    <h3>Display name</h3>
    <p className="muted small">Choose a public display name or prefer one locally known linked account's name. A chosen preference is included in shared profile exports and community contributions; ordinary local names are not uploaded.</p>
    <div className="row gap wrap">
      <select aria-label="Display name mode" value={mode} onChange={(e) => setMode(e.target.value as typeof mode)} disabled={busy}>
        <option value="default">Shared/default name</option>
        <option value="text">Custom name</option>
        <option value="account">Prefer linked account</option>
      </select>
      {mode === "text" && <input aria-label="Custom display name" placeholder="Public creator name" value={name} maxLength={256} onChange={e => setName(e.target.value)} disabled={busy} />}
      {mode === "account" && <select aria-label="Preferred linked account" value={account} onChange={e => setAccount(e.target.value)} disabled={busy}>
        {p.accounts.map(a => <option key={`${a.service}:${a.id}`} value={`${a.service}:${a.id}`}>{a.service}:{a.id}{a.name && a.name !== a.id ? ` · ${a.name}` : ""}</option>)}
      </select>}
      <button type="button" className="btn small" disabled={busy || (mode === "text" && !name.trim()) || (mode === "account" && !account)}
        onClick={() => void run(() => api.creatorProfileSetName(p.service, p.creatorId, mode === "default" ? null : mode, mode === "default" ? null : mode === "text" ? name.trim() : account), "Creator display name updated")}>Save name</button>
    </div>
    <h3>Linked accounts ({p.accounts.length})</h3>
    {p.accounts.map(a => <AccountLine key={`${a.service}:${a.id}`} a={a} />)}
    <h3>Booru queries ({p.booruQueries.length})</h3>
    {!p.booruQueries.length && <span className="muted small">No queries mapped.</span>}
    {p.booruQueries.map(q => <QueryLine q={q} busy={busy} key={JSON.stringify([q.service, q.creatorId, q.booru, q.query])} onBlock={async () => {
      if (await ask(`Blacklist this ${q.booru} query for ${p.name || p.creatorId}? Blacklisting overrides matching automatic and manual mappings. The entry is eligible for your next reviewed shared profile contribution.`)) {
        void run(() => api.creatorProfileBlockQuery(q.service, q.creatorId, q.booru, q.query), "Query blacklisted");
      }
    }} />)}
    <h3>Public social identifiers ({socials.length})</h3>
    <p className="muted small">Add only a creator’s known public handle or Pixiv user ID, never a URL, private information, or guessed account. These explicit mappings are included in your next reviewed shared contribution.</p>
    {socials.map(q => <div className="row gap-xs wrap" key={JSON.stringify([q.service,q.creatorId,q.target,q.identifier])}>
      <SocialIdentityLink identity={q} />
      <button type="button" className="btn ghost small" disabled={busy} onClick={async () => {
        if (await ask(`Remove and blacklist this ${SOCIAL_SITES[q.target]?.label ?? q.target} public identifier for ${p.name || p.creatorId}? The exact mapping cannot be re-added by shared imports.`))
          void run(() => api.creatorProfileSetSocial(q.service,q.creatorId,q.target,q.identifier,true), "Social identifier blacklisted");
      }}>Remove &amp; blacklist</button>
    </div>)}
    {!socials.length && <span className="muted small">No public social identifiers mapped.</span>}
    <div className="row gap wrap">
      <select aria-label="Social platform" value={socialTarget} onChange={e=>setSocialTarget(e.target.value as SocialTarget)} disabled={busy}>
        {Object.entries(SOCIAL_SITES).map(([target,info])=><option key={target} value={target}>{info.label}</option>)}
      </select>
      <input aria-label="Public social identifier" placeholder={socialTarget==="social:pixiv"?"Numeric user ID":socialTarget==="social:bluesky"?"handle.example.com":"Public handle"} value={socialIdentifier}
        onChange={e=>setSocialIdentifier(e.target.value)} maxLength={253} spellCheck={false} disabled={busy}/>
      <button type="button" className="btn small" disabled={busy || !socialIdentifier.trim()} onClick={() => void run(async () => {
        await api.creatorProfileSetSocial(p.service,p.creatorId,socialTarget,socialIdentifier,false);
        setSocialIdentifier("");
      },"Public social identifier saved")}>Add social identifier</button>
    </div>
    <h3>Blacklist ({p.blockedAccounts.length + p.blockedQueries.length + blockedSocials.length})</h3>
    {!p.blockedAccounts.length && !p.blockedQueries.length && !blockedSocials.length && <span className="muted small">No blacklisted accounts or queries for this profile.</span>}
    {p.blockedAccounts.map(a => <AccountLine key={`${a.service}:${a.id}`} a={a} />)}
    {p.blockedQueries.map(q => <QueryLine q={q} key={JSON.stringify([q.service, q.creatorId, q.booru, q.query])} />)}
    {blockedSocials.map(q=><span className="row gap-xs" key={JSON.stringify([q.service,q.creatorId,q.target,q.identifier])}><SocialIcon target={q.target}/>{SOCIAL_SITES[q.target]?.label ?? q.target}: <code>{q.identifier}</code></span>)}
    <p className="muted small">Blacklist entries always win over positive mappings.</p>
  </div>;
}

function ProfilesTable({ changed }: { changed: () => void }) {
  const [loaded, setLoaded] = useState(rememberedProfiles.loaded);
  const [raw, setRaw] = useState(rememberedProfiles.raw);
  const [page, setPage] = useState(rememberedProfiles.page);
  const [opened, setOpened] = useState(rememberedProfiles.opened);
  const [opening, setOpening] = useState<string | null>(null);
  const navigate = useNavigate();
  const linkState = useLinkState();
  const mounted = useRef(false);
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  useLayoutEffect(() => {
    Object.assign(rememberedProfiles, { loaded, raw, page, opened });
  }, [loaded, raw, page, opened]);

  async function openCreator(p: CreatorProfile, key: string) {
    setOpening(key);
    try {
      // An identity may have several linked platforms. Prefer a locally known
      // mirror, not the first site's guessed name or unrelated search result.
      // The exact service:id lookup is local-only and obeys enabled site order.
      let fallback: LinkedAccount | undefined;
      for (const account of p.accounts) {
        const found = (await api.findAccounts(`${account.service}:${account.id}`))
          .find(a => a.service === account.service && a.id === account.id && a.site);
        if (!mounted.current) return;
        if (!found) continue;
        fallback ??= found;
        if (found.known) { fallback = found; break; }
      }
      if (!fallback?.site) {
        notify("No enabled mirror supports this profile's linked accounts.", "err");
        return;
      }
      // No ?only=1: CreatorPage automatically merges known mirror copies.
      navigate(appCreatorPath(fallback.site, fallback.service, fallback.id), { state: linkState });
    } catch (e) {
      if (mounted.current) notify(String(e), "err");
    } finally {
      if (mounted.current) setOpening(null);
    }
  }
  const datalistId = useId();
  const sites = useSites();
  const { sites: boorus } = useBoorus();
  const services = useMemo(() => [...new Set(sites.data?.flatMap(site => site.services) ?? [])].sort(), [sites.data]);
  const boards = useMemo(() => boorus.map(b => b.key).sort(), [boorus]);
  const options = useMemo(() => [...new Set([
    ...services.flatMap(s => [`link:${s}`, `missing:${s}`, `blocked:${s}`, `-link:${s}`]),
    ...boards.flatMap(b => [`booru:${b}`, `missing:${b}`, `blocked:${b}`, `-booru:${b}`]),
    ...Object.keys(SOCIAL_SITES).flatMap(t=>[t,`missing:${t}`,`blocked:${t}`,`-${t}`]),
  ])], [services, boards]);
  // Native datalist autocompletes the last whitespace-delimited term while
  // preserving the rest of the freeform query. The backend applies filters.
  const term = raw.match(/\S*$/)?.[0] ?? "";
  const prefix = raw.slice(0, raw.length - term.length);
  const suggestions = options.filter(o => o.startsWith(term.toLowerCase())).slice(0, 60);
  useEffect(() => {
    const query = raw.trim();
    if (page.query === query) return;
    const timer = window.setTimeout(() => {
      setPage({ query, offset: 0 });
      setOpened(null);
    }, 250);
    return () => window.clearTimeout(timer);
  }, [raw, page.query]);
  const pageQuery = useQuery({
    queryKey: [...profilesKey, page.query, page.offset],
    queryFn: () => api.creatorProfilesList(page.query, page.offset, PAGE_SIZE),
    enabled: loaded,
    staleTime: Infinity,
    gcTime: Infinity,
  });
  const data = pageQuery.data;
  const filtering = page.query !== raw.trim();
  function move(offset: number) {
    setOpened(null);
    setPage(p => ({ ...p, offset: Math.max(0, offset) }));
  }
  return <>
    <div className="row gap wrap">
      <button className="btn" type="button" onClick={() => { setLoaded(v => !v); setOpened(null); }}>{loaded ? "Hide creator profiles" : "Load creator profiles"}</button>
      {loaded && <button className="btn ghost small" type="button" disabled={pageQuery.isFetching} onClick={() => void pageQuery.refetch()}>Refresh list</button>}
    </div>
    {loaded && <div className="creator-profile-table">
      <div className="row gap wrap">
        <input className="grow" type="search" aria-label="Filter creator profiles" list={datalistId} placeholder="Name or link:patreon missing:danbooru" value={raw} onChange={e => setRaw(e.target.value)} spellCheck={false} />
        <datalist id={datalistId}>{suggestions.map(o => <option key={o} value={prefix + o} />)}</datalist>
        <select aria-label="Add a site filter" value="" onChange={e => { if (e.target.value) setRaw(v => [v.trim(), e.target.value].filter(Boolean).join(" ") + " "); }}>
          <option value="">Add site filter…</option>
          <optgroup label="Linked platforms">{services.map(s => <option key={s} value={`link:${s}`}>{s}</option>)}</optgroup>
          <optgroup label="Boorus">{boards.map(b => <option key={b} value={`booru:${b}`}>{b}</option>)}</optgroup>
          <optgroup label="Missing links">{services.map(s => <option key={s} value={`missing:${s}`}>{s}</option>)}</optgroup>
          <optgroup label="Missing Booru queries">{boards.map(b => <option key={b} value={`missing:${b}`}>{b}</option>)}</optgroup>
          <optgroup label="Public social identifiers">{Object.entries(SOCIAL_SITES).map(([t,info])=><option key={t} value={t}>{info.label}</option>)}</optgroup>
          <optgroup label="Missing social mappings">{Object.entries(SOCIAL_SITES).map(([t,info])=><option key={t} value={`missing:${t}`}>{info.label}</option>)}</optgroup>
        </select>
        {raw && <button className="btn ghost small" type="button" onClick={() => setRaw("")}>Clear filter</button>}
      </div>
      <p className="muted small">Search names or IDs, or combine terms: <code>link:patreon</code>, <code>booru:danbooru</code>, <code>missing:danbooru</code>, <code>blocked:patreon</code>, or <code>social:x</code>. Use <code>-link:patreon</code> to exclude that platform.</p>
      <div className="row between gap wrap">
        <span className="muted small" role="status">{filtering || pageQuery.isFetching ? "Reading local profiles…" : data ? `${data.total ? (page.offset + 1).toLocaleString() : 0}–${(page.offset + data.items.length).toLocaleString()} of ${data.total.toLocaleString()} profiles` : "No profiles loaded"}</span>
        <div className="row gap-xs">
          <button type="button" className="btn small" disabled={filtering || pageQuery.isFetching || page.offset === 0} onClick={() => move(page.offset - PAGE_SIZE)}>Previous</button>
          <button type="button" className="btn small" disabled={filtering || pageQuery.isFetching || !data?.hasMore} onClick={() => move(page.offset + PAGE_SIZE)}>Next</button>
        </div>
      </div>
      {pageQuery.isError && <p className="err small" role="alert">{String(pageQuery.error)}</p>}
      {data?.items.length === 0 && <p className="muted small">No matching creator profiles.</p>}
      {!!data?.items.length && <div className="booru-cache-table-scroll">
        <table className="table small">
          <thead><tr><th>Creator</th><th>Linked accounts</th><th>Booru / social mappings</th><th>Profile</th></tr></thead>
          <tbody>{data.items.map(p => {
            const key = JSON.stringify([p.service, p.creatorId]);
            const count = p.blockedAccounts.length + p.blockedQueries.length + (p.blockedSocials?.length ?? 0);
            return <Fragment key={key}>
              <tr>
                <td><strong>{p.name || p.creatorId}</strong><div className="muted">{p.service}:{p.creatorId}</div></td>
                <td><div className="row gap-xs wrap">{p.accounts.slice(0, 5).map(a => <span key={`${a.service}:${a.id}`} className="row gap-xs" title={`${a.service}:${a.id}`}><SiteMark site={a.service} />{a.service}</span>)}{p.accounts.length > 5 && <span className="muted">+{p.accounts.length - 5}</span>}</div></td>
                <td><div className="row gap-xs wrap">{[...new Set(p.booruQueries.map(q => q.booru))].slice(0, 5).map(b => <span key={b} className="row gap-xs"><SiteMark site={b} board />{b}</span>)}<span className="muted">{p.booruQueries.length} queries</span></div>
                  {!!p.socialQueries?.length && <div className="row gap-xs wrap">{[...new Set(p.socialQueries.map(q=>q.target))].map(t=><SocialIcon key={t} target={t}/>)}<span className="muted">{p.socialQueries.length} socials</span></div>}
                </td>
                <td><div className="row gap-xs wrap">
                  <button type="button" className="btn small" disabled={opening !== null || (!!sites.data && !p.accounts.some(a => sites.data!.some(s => s.enabled && s.services.includes(a.service))))}
                    onClick={() => void openCreator(p, key)} title="Open creator in the app, with mirror copies merged where available">
                    {opening === key ? "Opening…" : "Open creator ↗"}
                  </button>
                  <button type="button" className="btn small ghost" aria-expanded={opened === key} onClick={() => setOpened(v => v === key ? null : key)}>{opened === key ? "Close details" : "Details"} · {count} blocked</button>
                </div></td>
              </tr>
              {opened === key && <tr><td colSpan={4}><ProfileDetails profile={p} changed={changed} /></td></tr>}
            </Fragment>;
          })}</tbody>
        </table>
      </div>}
    </div>}
  </>;
}

export function CreatorProfilesSettings({ autoSync, onAutoSync, externalBusy = false, onBusyChange }: {
  autoSync: boolean; onAutoSync: (v: boolean) => void; externalBusy?: boolean; onBusyChange?: (busy: boolean) => void;
}) {
  const qc = useQueryClient();
  const token = useQuery({ queryKey: ["cacheSubmissionTokenSaved"], queryFn: api.cacheSubmissionTokenSaved });
  const [busy, setBusy] = useState("");
  const [preview, setPreview] = useState<CreatorProfileUploadPreview | null>(null);
  const [receipt, setReceipt] = useState<CreatorProfileUploadReceipt | null>(null);
  useEffect(() => { onBusyChange?.(!!busy || !!preview); }, [busy, preview, onBusyChange]);
  useEffect(() => () => onBusyChange?.(false), [onBusyChange]);
  function refresh(discardPreview = true) {
    if (discardPreview) setPreview(null);
    for (const key of ["creatorProfileCacheStats", "creatorProfiles", "creatorProfileSocialLinks", "linkMapStatus", "linkedAccounts", "removedLinks", "accountSuggestions", "allCreators", "mergedCreatorPosts", "creatorCopies", "managedCreators", "creatorBoorus", "booruCreatorPosts"]) void qc.invalidateQueries({ queryKey: [key] });
  }
  // The backend validates the prepared digest again on submit. A late sync
  // event must not erase a preview prepared from that very sync.
  useTauriEvent("creator-links-changed", () => refresh(false));
  async function run(label: string, work: () => Promise<void>) {
    setBusy(label);
    try { await work(); }
    catch (e) { notify(String(e), "err"); }
    finally { setBusy(""); }
  }
  return <section className="card">
    <h2>Shared creator profiles</h2>
    <p className="muted small">One creator profile groups platform IDs, Booru search queries, public social identifiers, selected display names and their blacklists. Queries and links sync locally; opening the table does not visit creators' sites.</p>
    <label className="check"><input type="checkbox" checked={autoSync} onChange={e => onAutoSync(e.target.checked)} />Download shared creator profiles automatically</label>
    <p className="muted small">Checks hourly, or every five minutes for the hour after you submit a contribution.</p>
    <div className="row gap wrap">
      <button type="button" className="btn ghost" disabled={!!busy || externalBusy} onClick={() => void run("export", async () => {
        const path = await save({ defaultPath: "creator_profiles.json", filters: [{ name: "JSON", extensions: ["json"] }] });
        if (path) {
          const c = await api.exportCreatorProfiles(path);
          notify(`Saved ${c.links.toLocaleString()} link pairs and ${c.booruQueries.toLocaleString()} queries and ${(c.socialQueries ?? 0).toLocaleString()} social identifiers, including blacklists`);
        }
      })}>Export shared JSON…</button>
      <button type="button" className="btn ghost" disabled={!!busy || externalBusy} onClick={() => void run("import", async () => {
        const path = await open({ multiple: false, filters: [{ name: "Creator profiles or linked accounts", extensions: ["json", "zip"] }] });
        if (!path || Array.isArray(path)) return;
        await api.importLinkedAccounts(path);
        refresh();
        notify("Creator profile data imported; blacklist applied");
      })}>Import…</button>
      <button type="button" className="btn ghost" disabled={!!busy || externalBusy} onClick={() => void run("backup", async () => {
        const path = await save({ defaultPath: "argonaut_linked_accounts.zip", filters: [{ name: "ZIP", extensions: ["zip"] }] });
        if (path) {
          const [links, read] = await api.exportLinkedAccounts(path);
          notify(`Saved local account backup: ${links.toLocaleString()} links, ${read.toLocaleString()} creators read`);
        }
      })}>Export local account backup…</button>
    </div>
    <h3>Contribute to Argonaut-Cache</h3>
    <p className="muted small">Sync with the published cache first, review the public contribution, then explicitly submit it. Only mapped platform IDs, queries, explicit public social identifiers, blacklists and chosen display-name preferences are shared; local follow history, local names, and credentials are excluded. Nothing is uploaded without your confirmation. Approved cache writers’ contributions publish after validation; other drafts await owner review.</p>
    <div className="row gap wrap">
      <button type="button" className="btn primary" disabled={!!busy || externalBusy} onClick={() => void run("preview", async () => {
        setPreview(null); setReceipt(null);
        const p = await api.previewCreatorProfileUpload();
        refresh();
        setPreview(p);
      })}>{busy === "preview" ? "Syncing and preparing…" : "Sync & prepare contribution"}</button>
      {!token.data && <span className="muted small">Contributor access required to submit.</span>}
    </div>
    {preview && <div className="creator-profile-details">
      <strong>Review public creator-profile contribution</strong>
      <p className="small"><CountSummary value={preview} /> · {formatBytes(preview.bytes)}</p>
      {!!preview.excludedEntries && <p className="small warn-text">{preview.excludedEntries.toLocaleString()} mappings with missing site IDs stay local and are excluded.</p>}
      <p className="muted small">Snapshot <code>{preview.sha256.slice(0, 12)}…</code>. The submitted snapshot must match this exact digest. If the local or published map changes, prepare a new contribution.</p>
      <div className="row gap wrap">
        <button type="button" className="btn primary small" disabled={!token.data || !!busy || externalBusy} onClick={() => void run("upload", async () => {
          if (!await ask("Submit the reviewed creator-profile snapshot to the public Argonaut-Cache repository? The pull request must pass validation before publication.")) return;
          const r = await api.submitCreatorProfileUpload(preview.sha256);
          setReceipt(r); setPreview(null);
        })}>{busy === "upload" ? "Submitting…" : "Submit reviewed contribution"}</button>
        <button type="button" className="btn ghost small" disabled={!!busy || externalBusy} onClick={() => setPreview(null)}>Cancel</button>
      </div>
    </div>}
    {receipt && <p className="small" role="status">{receipt.status === "closed" ? "Contribution pull request closed; check its result in GitHub." : "Contribution pull request submitted; awaiting publication."} {receipt.detail}
      {" "}<a href={receipt.prUrl} target="_blank" rel="noreferrer" onClick={e => { e.preventDefault(); void openUrl(receipt.prUrl).catch(e => notify(String(e), "err")); }}>Open pull request ↗</a>
    </p>}
    <h3>Browse mappings</h3>
    <ProfilesTable changed={refresh} />
  </section>;
}
