import { appCreatorPath, appPostPath } from "../lib/nav";
import { booruIcon } from "../lib/favicons";
import { AccountIcon } from "./AccountIcon";
import { ShareCard } from "./ShareDrag";
import type React from "react";
import { BooruError } from "./BooruError";
import { findNextUncached } from "../lib/booruCacheSearch";
import { TagInput } from "./TagInput";
import { useEffect, useId, useRef, useState } from "react";
import { type InfiniteData, type UseInfiniteQueryResult, useInfiniteQuery, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { createPortal } from "react-dom";
import { openUrl } from "@tauri-apps/plugin-opener";
import { Link, useNavigate } from "react-router-dom";
import { ask } from "../lib/ask";
import {
  api,
  type BooruAccount,
  type BooruAccountInfo,
  type BooruSite,
  type BooruCard,
  type BooruKey,
  type BooruListed,
  type BooruPage,
  type BooruQueued,
  type BooruPost,
  type CreatorBooru,
  type LibraryPost,
  type Settings,
  type SitePostRef,
  type SiteId,
} from "../lib/api";
import { useTauriEvent } from "../lib/events";
import { booruFileSrc, kindFromName, localSrc, relayed, thumbSrc } from "../lib/media";
import { notify } from "./Toasts";
import { Thumb } from "./Thumb";
import { VideoStill } from "./VideoStill";
import { BooruPostTags, BooruTagListEditor } from "./BooruTags";
import { InfiniteSentinel } from "./InfiniteSentinel";
import { RememberBox, useSavedLogin } from "./SavedLogin";
import { usePersistent } from "../lib/usePersistent";
import { postCreator, useTagCreators } from "../lib/tagCreators";
import { BooruOrgDialog } from "./BooruOrgDialog";
import { BooruGapCheck } from "./BooruGapCheck";
import { BooruGapRanges } from "./BooruGapRanges";
import { MediaViewer, removeSavedFile, type ViewerItem } from "./MediaViewer";
import { SavedCredentialField } from "./SavedCredential";

export { booruIcon };

/** A sort key for boorus: the order set in Settings → Boorus, then the
 * built-in order. */
export function booruRanker(order: string[] | undefined, all: { key: BooruKey }[]) {
  return (k: BooruKey) => {
    const i = order?.indexOf(k) ?? -1;
    return i < 0 ? 1000 + all.findIndex((b) => b.key === k) : i;
  };
}

/** The boorus The Argonaut knows (src-tauri/data/boorus.json), in the user's
 * order, and their names; `byOrder` sorts anything keyed by booru. */
export function useBoorus() {
  const q = useQuery({ queryKey: ["booruSites"], queryFn: api.booruSites, staleTime: Infinity });
  const settings = useQuery({ queryKey: ["settings"], queryFn: api.settings, staleTime: 60_000 });
  const raw = q.data ?? [];
  const rank = booruRanker(settings.data?.boorus.order, raw);
  const sites = [...raw].sort((a, b) => rank(a.key) - rank(b.key));
  const label = (k: BooruKey) => sites.find((b) => b.key === k)?.label ?? k;
  const byOrder = <T,>(list: T[], key: (x: T) => BooruKey) => [...list].sort((a, b) => rank(key(a)) - rank(key(b)));
  return { sites, label, byOrder };
}

const NO_ACCOUNT: BooruAccount = { enabled: false, user: "", apiKey: "" };
const BOORU_KEY_SAVED = "<stored in system credential vault>";

type SetSetting = <K extends keyof Settings>(k: K, v: Settings[K]) => void;

/** Shared Cache → Background cache fill. Uses the existing Settings draft and Save. */
export function BooruCacheFillCard({ s, set }: { s: Settings; set: SetSetting }) {
  const b = s.boorus;
  const { sites: raw, label } = useBoorus();
  const setB = (v: Partial<Settings["boorus"]>) => set("boorus", { ...b, ...v });
  const rank = booruRanker(b.order, raw);
  const boards = new Set((b.booruOrg ?? []).map((n) => `borg-${n}`));
  const sites = raw.filter((x) => !x.group || boards.has(x.key)).sort((x, y) => rank(x.key) - rank(y.key));
  const [fillConfigOpen, setFillConfigOpen] = useState(false);
  const fillConfigId = useId();
  const fillSites = sites.filter((x) => {
    const a = b.sites[x.key];
    return a?.enabled && (!x.needsAccount || (!x.noAccount && !!a.user && !!a.apiKey));
  });
  const allFillSites = b.cacheFillSites == null;
  const chosenFillSites = new Set(b.cacheFillSites ?? []);
  const chosenFillCount = fillSites.filter((x) => chosenFillSites.has(x.key)).length;
  const fill = useQuery({ queryKey: ["booruFill"], queryFn: api.booruFillStatus, refetchInterval: b.cacheFill ? 30_000 : false });
  return (
    <section className="card">
      <h2>Background cache fill</h2>
      <p className="muted small">Build your local metadata cache from enabled Boorus, independent of contribution access.</p>
      <div className="row gap wrap">
        <label className="check">
          <input type="checkbox" checked={!!b.cacheFill} onChange={(e) => setB({ cacheFill: e.target.checked })} />
          Fill the booru cache in the background
        </label>
        <button
          type="button"
          className="btn small"
          aria-label="Configure background booru cache"
          aria-expanded={fillConfigOpen}
          aria-controls={fillConfigId}
          onClick={() => setFillConfigOpen((v) => !v)}
        >
          Configure…
        </button>
        <span className="small muted">
          {allFillSites ? "All enabled sites" : chosenFillCount === 0 ? "No sites selected" : `${chosenFillCount} site${chosenFillCount === 1 ? "" : "s"} selected`}
        </span>
      </div>
      <fieldset className="booru-fill-config" id={fillConfigId} hidden={!fillConfigOpen}>
        <legend>Background cache sites</legend>
        <label className="check">
          <input type="checkbox" checked={allFillSites} onChange={(e) =>
            setB({ cacheFillSites: e.target.checked ? null : [] })}
          />
          All enabled sites
        </label>
        <p className="small muted">
          Turn this off to limit which sites The Argonaut browses for this cache. Only enabled sites with any required account details appear here.
          This doesn't change which published caches you follow. Use Save to apply your choices.
        </p>
        {fillSites.length ? (
          <div className="booru-fill-sites">
            {fillSites.map((x) => (
              <label key={x.key} className="check">
                <input
                  type="checkbox"
                  checked={allFillSites || chosenFillSites.has(x.key)}
                  disabled={allFillSites}
                  onChange={(e) => {
                    const next = new Set(chosenFillSites);
                    if (e.target.checked) next.add(x.key);
                    else next.delete(x.key);
                    setB({ cacheFillSites: [...next] });
                  }}
                />
                {x.label}
              </label>
            ))}
          </div>
        ) : <p className="small muted">No sites are eligible. Enable a site in <Link to="/settings#boorus">Boorus settings</Link> to include it here.</p>}
      </fieldset>
      {!!fill.data?.pages && (
        <p className="small muted">{fill.data.pages.toLocaleString()} pages read · {fill.data.done.toLocaleString()} of {fill.data.searches.toLocaleString()} searches complete</p>
      )}
      {!!fill.data?.catchupUnverified?.length && (
        <p className="small warn-text">
          Couldn't verify catch-up coverage for {fill.data.catchupUnverified.map(label).join(", ")}. Some posts may still be missing.
        </p>
      )}
      <BooruGapCheck label={label} />
      <div className="row gap">
        <BooruGapRanges label={label} />
      </div>
    </section>
  );
}

/** Settings → Boorus. */
export function BoorusCard({ s, set, openBooruAccount }: {
  s: Settings;
  set: SetSetting;
  openBooruAccount: (site: BooruKey) => void;
}) {
  const qc = useQueryClient();
  const b = s.boorus;
  const { sites: raw, label } = useBoorus();
  const stats = useQuery({ queryKey: ["booruStats"], queryFn: api.booruStats, refetchInterval: 15_000 });
  const setB = (v: Partial<Settings["boorus"]>) => set("boorus", { ...b, ...v });
  // The draft's order (the saved one may lag behind while dragging).
  const rank = booruRanker(b.order, raw);
  // booru.org boards: those added (Manage booru.org boards).
  const boards = new Set((b.booruOrg ?? []).map((n) => `borg-${n}`));
  const sites = [...raw].filter((x) => !x.group || boards.has(x.key)).sort((x, y) => rank(x.key) - rank(y.key));
  const [borgOpen, setBorgOpen] = useState(false);
  // Rows whose own tag blacklist is open.
  const [tagsOpen, setTagsOpen] = useState<string | null>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const [dragging, setDragging] = useState<BooruKey | null>(null);
  // Pointer events: HTML5 drag-and-drop is unreliable in the Windows webview.
  const startDrag = (key: BooruKey, e: React.PointerEvent) => {
    e.preventDefault();
    setDragging(key);
    let current = sites.map((x) => x.key);
    const move = (ev: PointerEvent) => {
      const rows = Array.from(listRef.current?.querySelectorAll<HTMLElement>("[data-booru-row]") ?? []);
      let target = rows.length - 1;
      for (let i = 0; i < rows.length; i++) {
        const r = rows[i].getBoundingClientRect();
        if (ev.clientY < r.top + r.height / 2) {
          target = i;
          break;
        }
      }
      if (current.indexOf(key) === target) return;
      const next = current.filter((x) => x !== key);
      next.splice(target, 0, key);
      current = next;
      setB({ order: next });
    };
    const up = () => {
      setDragging(null);
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
  };
  const nudge = (key: BooruKey, dir: -1 | 1) => {
    const keys = sites.map((x) => x.key);
    const i = keys.indexOf(key);
    const j = i + dir;
    if (j < 0 || j >= keys.length) return;
    [keys[i], keys[j]] = [keys[j], keys[i]];
    setB({ order: keys });
  };
  const setAcct = (k: BooruKey, v: Partial<BooruAccount>) =>
    setB({ sites: { ...b.sites, [k]: { ...NO_ACCOUNT, ...b.sites[k], ...v } } });
  const forget = useMutation({
    mutationFn: api.booruForgetMisses,
    onSuccess: (n) => {
      notify(n ? `${n} "not found" answer${n === 1 ? "" : "s"} forgotten: those files get asked again` : "Nothing to forget");
      qc.invalidateQueries({ queryKey: ["booruStats"] });
    },
    onError: (e) => notify(String(e), "err"),
  });
  const st = stats.data;
  return (
    <>
      <section className="card">
        <h2>Boorus</h2>
        <p className="muted small">Background filling, cache downloads and contributions are under <Link to="/settings#shared-cache">Shared Cache</Link>.</p>
        <p className="muted small">
          Keeps the booru posts' links and tags for your downloaded images and videos (shown on the post page). Hydrus is
          always asked first, in the background: the booru links it already has are kept for every booru The Argonaut knows, and
          cost the boorus nothing.
        </p>
        <label className="check">
          <input type="checkbox" checked={b.lookup} onChange={(e) => setB({ lookup: e.target.checked })} />
          Look up downloaded files on the boorus by MD5 in the background
        </label>
        <p className="small warn-text">
          Heavy and slow: every downloaded file is searched for on every booru that's on, one request at a time, so a large
          library takes days and sends the boorus many thousands of requests. Boorus can block clients that ask too much.
          Files Hydrus already has booru links for are skipped; "Look up on boorus" on a post page asks for just that post.
        </p>
        <label className="check">
          <input type="checkbox" checked={!!b.verifyMismatches} onChange={(e) => setB({ verifyMismatches: e.target.checked })} />
          Find exact copies of booru hash mismatches while idle
        </label>
        <p className="small muted">
          Checks one known post at a time, at least five minutes apart. Only a copy matching the listed MD5 is kept.
          The existing file is never replaced. Files over 512 MiB are skipped.
        </p>
        <label className="check" title="Uses the Hydrus client and tag service set under Hydrus Network">
          <input type="checkbox" checked={b.sendToHydrus} onChange={(e) => setB({ sendToHydrus: e.target.checked })} />
          Send the booru posts' links and tags to Hydrus
        </label>
        {st && (
          <div className="small muted">
            {st.checked} file{st.checked === 1 ? "" : "s"} looked up, {st.found} found
            {st.waiting > 0 && `, ${st.waiting} waiting`}
            {st.resting.length > 0 && ` · resting: ${st.resting.map((k) => label(k)).join(", ")}`}
          </div>
        )}
        <div className="row gap">
          <button
            className="btn small"
            onClick={() => forget.mutate()}
            disabled={forget.isPending}
            title="Boorus get new posts all the time. The Argonaut asks again on its own after 60 days."
          >
            Ask again about files not found
          </button>
        </div>
      </section>
      <section className="card">
        <h2>Booru tag blacklist</h2>
        <p className="muted small">
          Booru posts whose file has any of these tags are never downloaded, for every creator (each creator can add their
          own under Rules). The tags of every booru post with the same file (by MD5) count. ⛔ on a booru post blacklists
          that file on every booru.
        </p>
        <BooruTagListEditor tags={b.blockedTags ?? []} onSave={(t) => setB({ blockedTags: t })} />
      </section>
      <section className="card">
        <h2>Boorus to ask</h2>
        <p className="muted small">
          An account is optional except on Gelbooru and Rule34.xxx, which answer only with one; with an account the others
          allow more requests. The API key is not your password: get it from the booru's account page. Drag <b>⠿</b> to
          change the boorus' order on creator pages, in My creators and in the Downloaded page's filter.
        </p>
        <div className="row gap">
          <Link className="btn small" to="/settings#accounts">Account settings</Link>
          <button className="btn small" onClick={() => setBorgOpen(true)} title="booru.org hosts thousands of small boorus: pick the ones to add">
            Manage booru.org boards{(b.booruOrg?.length ?? 0) > 0 ? ` (${b.booruOrg!.length})` : ""}
          </button>
        </div>
        {borgOpen && <BooruOrgDialog b={b} setB={setB} onClose={() => setBorgOpen(false)} />}
        <div className="booru-list" ref={listRef}>
          {sites.map((x, idx) => {
            const a = { ...NO_ACCOUNT, ...b.sites[x.key] };
            const counts = st?.perBooru[x.key];
            const missing = x.needsAccount && a.enabled && (!a.user || !a.apiKey);
            return (
              <div key={x.key} data-booru-row className={`booru-row${dragging === x.key ? " dragging" : ""}`}>
                <div className="row gap wrap">
                <span className="drag-handle" title="Drag to reorder" onPointerDown={(e) => startDrag(x.key, e)}>
                  ⠿
                </span>
                <span className="order-buttons">
                  <button className="icon-btn" title="Move up" disabled={idx === 0} onClick={() => nudge(x.key, -1)}>
                    ▲
                  </button>
                  <button className="icon-btn" title="Move down" disabled={idx === sites.length - 1} onClick={() => nudge(x.key, 1)}>
                    ▼
                  </button>
                </span>
                <label className="check">
                  <input type="checkbox" checked={a.enabled} onChange={(e) => setAcct(x.key, { enabled: e.target.checked })} />
                  {x.label}
                  <span className="muted small"> {x.host}</span>
                </label>
                {a.enabled && !x.noAccount && (x.needsAccount || (a.user && a.apiKey)) && (
                  <button
                    type="button"
                    className="btn small"
                    aria-label={`${missing ? "Set up" : "Manage"} ${x.label} sign-in`}
                    onClick={() => openBooruAccount(x.key)}
                  >
                    {missing ? "Set up sign-in" : "Manage sign-in"}
                  </button>
                )}
                {a.enabled && (
                  <label className="check small" title="Searches still ask it; the background lookup of downloaded files and Look up on boorus don't">
                    <input type="checkbox" checked={!!a.skipLookup} onChange={(e) => setAcct(x.key, { skipLookup: e.target.checked })} />
                    Leave out of MD5 lookups
                  </label>
                )}
                {a.enabled && x.smallThumbs && (
                  <label className="check small" title="Cards show the booru's sample images (about 850 pixels wide, a few hundred KB each) instead of its tiny thumbnails">
                    <input type="checkbox" checked={!!a.largeThumbs} onChange={(e) => setAcct(x.key, { largeThumbs: e.target.checked })} />
                    Larger thumbnails
                  </label>
                )}
                {a.enabled && (
                  <button
                    className="link small"
                    title="Tags blacklisted on this booru only (its posts with them are never downloaded)"
                    onClick={() => setTagsOpen((o) => (o === x.key ? null : x.key))}
                  >
                    Tag blacklist{a.blockedTags?.length ? ` (${a.blockedTags.length})` : ""}
                  </button>
                )}
                </div>
                {a.enabled && tagsOpen === x.key && (
                  <div className="booru-row-tags">
                    <p className="muted small">
                      {x.label}'s posts whose file has any of these tags are never downloaded, on top of the blacklist
                      above. Other boorus' tags for the same file count too, but their posts aren't blocked by this list.
                    </p>
                    <BooruTagListEditor tags={a.blockedTags ?? []} onSave={(t) => setAcct(x.key, { blockedTags: t })} />
                  </div>
                )}
                <div className="small muted">
                  {missing && <span className="warn-text">Sign-in required. </span>}
                  {counts && `${counts[0]} asked, ${counts[1]} found`}
                </div>
              </div>
            );
          })}
        </div>
      </section>
    </>
  );
}

/** Credential controls shared by the booru accounts in Settings. */
export function BooruLoginCard({ site: x, account: a, saved, highlighted, set }: {
  site: BooruSite;
  account: BooruAccount;
  saved?: BooruAccount;
  highlighted: boolean;
  set: (v: Partial<BooruAccount>) => void;
}) {
  const row = useRef<HTMLElement>(null);
  useEffect(() => {
    if (!highlighted || !row.current) return;
    row.current.focus({ preventScroll: true });
    row.current.scrollIntoView({
      block: "center",
      behavior: window.matchMedia("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth",
    });
  }, [highlighted]);
  const persisted = !!saved?.enabled && saved.user === a.user && saved.apiKey === a.apiKey;
  return (
    <section
      className={`card account-row${highlighted ? " account-target" : ""}`}
      ref={row}
      tabIndex={highlighted ? -1 : undefined}
      aria-label={highlighted ? `${x.label} sign-in` : undefined}
    >
      <div className="account-name">
        <div className="account-label">
          <AccountIcon src={booruIcon(x.key, x.host)} label={x.label} />
          <h2>{x.label}</h2>
        </div>
        <a href="#" className="muted small" title={x.host} onClick={(e) => { e.preventDefault(); void openUrl(accountPage(x.family, x.host)); }}>
          {x.host} ↗
        </a>
      </div>
      <div className="account-row-body">
        {PASSWORD_LOGIN.has(x.family) ? (
          <PasswordLogin booru={x.key} help={x.keyHelp} a={a} persisted={persisted} set={set} />
        ) : (
          <div className="row gap wrap">
            <input
              aria-label={x.userLabel ?? "User name"}
              placeholder={(x.userLabel ?? "User name") + (x.needsAccount ? "" : " (optional)")}
              value={a.user}
              onChange={(e) => set({ user: e.target.value.trim() })}
            />
            <SavedCredentialField saved={a.apiKey === BOORU_KEY_SAVED} label="Key">
              <input type="password" aria-label="API key" autoComplete="off"
                placeholder={"API key" + (x.needsAccount ? "" : " (optional)")}
                title={x.keyHelp ?? undefined} value={a.apiKey === BOORU_KEY_SAVED ? "" : a.apiKey}
                onChange={(e) => set({ apiKey: e.target.value.trim() })} />
            </SavedCredentialField>
            {a.apiKey === BOORU_KEY_SAVED && (
              <button type="button" className="btn small" onClick={() => set({ apiKey: "" })}>Remove key</button>
            )}
            {(!a.user || !a.apiKey) && (
              <a href="#" className="small link" onClick={(e) => { e.preventDefault(); void openUrl(accountPage(x.family, x.host)); }}>
                Find API key ↗
              </a>
            )}
          </div>
        )}
        {persisted && x.family === "danbooru" && <BooruAccountLine booru={x.key} a={a} />}
      </div>
    </section>
  );
}

/** Where a booru shows the user's id and API key (or its login). */
function accountPage(family: string, host: string) {
  if (family === "danbooru") return `https://${host}/profile`;
  if (family === "gelbooru") return `https://${host}/index.php?page=account&s=options`;
  if (family === "e621") return `https://${host}/users/home`;
  if (family === "moebooru") return `https://${host}/user/home`;
  if (family === "shimmie") return `https://${host}/user_admin/login`;
  return `https://${host}/`;
}

/** Boorus logged in to with a password (kept when remembered, to log in again). */
export const PASSWORD_LOGIN: ReadonlySet<string> = new Set(["shimmie", "sankaku"]);

/** Shimmie2 (Rule34Hentai, Paheal), Sankaku: log in with the password; the session or token is used, and the password is kept when remembered. */
function PasswordLogin({ booru, help, a, persisted, set }: { booru: BooruKey; help: string | null; a: BooruAccount; persisted: boolean; set: (v: Partial<BooruAccount>) => void }) {
  const [user, setUser] = useState(a.user);
  const [pass, setPass] = useState("");
  const saved = useSavedLogin("booru", booru, setUser, setPass);
  const login = useMutation({
    mutationFn: () => api.booruLogin(booru, user.trim(), pass, saved.remember),
    onSuccess: (session) => {
      setPass("");
      saved.refresh();
      set({ user: user.trim(), apiKey: session });
    },
  });
  const info = useQuery({
    queryKey: ["booruAccount", booru, a.user, !!a.apiKey],
    queryFn: () => api.booruAccountInfo(booru),
    enabled: persisted && !!a.user && !!a.apiKey,
    staleTime: 60 * 60_000,
    retry: false,
  });
  if (a.user && a.apiKey) {
    return (
      <div className="row gap wrap small">
        {!persisted ? (
          <span className="muted">Save Settings to apply this login.</span>
        ) : info.isLoading ? (
          <span className="muted">Checking the login…</span>
        ) : info.error ? (
          <span className="warn-text">{String(info.error)}</span>
        ) : (
          <span className="muted">Logged in as {a.user}</span>
        )}
        <button className="btn small" onClick={() => set({ apiKey: "" })}>
          Log out
        </button>
        {persisted && saved.saved && (
          <button className="link small" type="button" onClick={() => void saved.forget()}>
            Forget password and log out
          </button>
        )}
      </div>
    );
  }
  return (
    <>
      <form
        className="row gap wrap"
        onSubmit={(e) => {
          e.preventDefault();
          if (user.trim() && (pass || saved.matches(user.trim()))) login.mutate();
        }}
      >
        <input placeholder="User name" value={user} onChange={(e) => setUser(e.target.value)} autoComplete="username" />
        <SavedCredentialField saved={saved.matches(user.trim()) && !pass} label="Password">
          <input type="password" placeholder="Password" title={help ?? undefined} value={pass}
            onChange={(e) => setPass(e.target.value)} autoComplete="current-password" />
        </SavedCredentialField>
        <button className="btn small" type="submit" disabled={!user.trim() || (!pass && !saved.matches(user.trim())) || login.isPending}>
          {login.isPending ? "Logging in…" : "Log in"}
        </button>
        <RememberBox login={saved} />
      </form>
      {login.error && <div className="small warn-text">{String(login.error)}</div>}
    </>
  );
}

/** Why a booru post shows no file. */
function hiddenWhy(name: string, why: BooruPost["hidden"]) {
  if (why === "banned") return `Taken down on ${name} (the artist's request or a DMCA notice): no account level shows it`;
  if (why === "deleted") return `Deleted on ${name}: only a smaller copy remains, so it isn't downloaded`;
  if (why === "pending") return `Waiting for approval on ${name}: the original isn't shown until then, so it isn't downloaded`;
  if (why === "level" && /sankaku|idol/i.test(name)) return `${name} shows this file only when logged in (Settings → Accounts)`;
  if (why === "level") return `${name} shows this file only to higher account levels (e.g. a censored tag: Gold and above)`;
  return `${name} doesn't show this post's file without an account that may see it`;
}

/** Signed-in account and level (Danbooru-family boorus). */
function BooruAccountLine({ booru, a }: { booru: BooruKey; a: BooruAccount }) {
  const q = useQuery({
    queryKey: ["booruAccount", booru, a.user, !!a.apiKey],
    queryFn: () => api.booruAccountInfo(booru),
    enabled: a.enabled && !!a.user && !!a.apiKey,
    staleTime: 60 * 60_000,
    retry: false,
  });
  if (!a.enabled || !a.user || !a.apiKey) return null;
  if (q.isLoading) return <div className="small muted">Checking the account…</div>;
  if (q.error) return <div className="small warn-text">Account check failed: {String(q.error)}</div>;
  const i: BooruAccountInfo | null | undefined = q.data;
  if (!i) return null;
  return (
    <div className="small muted" title={i.timeoutMs ? `Search timeout ${i.timeoutMs / 1000}s` : undefined}>
      Signed in as {i.name} · {i.levelName || `level ${i.level}`} ·{" "}
      {i.tagLimit == null || i.tagLimit <= 0 ? "no tag limit per search" : `${i.tagLimit} tags per search`}
      {i.level < 30 && " · censored tags hidden (Gold and above)"}
    </div>
  );
}

/** The booru posts of a post's downloaded files (post page). */
export function PostBoorus({
  post,
  names,
}: {
  post: { site: SiteId; service: string; creatorId: string; postId: string };
  /** Library file id → the file's name. */
  names: Map<number, string>;
}) {
  const qc = useQueryClient();
  const { label } = useBoorus();
  const r = { siteId: post.site, service: post.service, creatorId: post.creatorId };
  const key = ["postBoorus", post.site, post.service, post.creatorId, post.postId];
  const q = useQuery({ queryKey: key, queryFn: () => api.postBoorus(r, post.postId) });
  const lookup = useMutation({
    mutationFn: () => api.booruLookupPost(r, post.postId),
    onSuccess: (n) => {
      notify(n ? `Found on the boorus: ${n}` : "Not found on the boorus that are on");
      qc.invalidateQueries({ queryKey: key });
    },
    onError: (e) => notify(String(e), "err"),
  });
  const files = q.data ?? [];
  const found = files.filter((f) => f.posts.length > 0);
  const asked = files.some((f) => f.posts.length > 0 || f.notFound.length > 0);
  return (
    <section className="post-boorus">
      <div className="row gap">
        <h3>Boorus</h3>
        <span className="muted small">
          {found.length > 0
            ? `${found.length} of ${files.length} file${files.length === 1 ? "" : "s"} found`
            : asked
              ? "Not found on the boorus asked"
              : "Not looked up yet"}
        </span>
        <button className="btn small" onClick={() => lookup.mutate()} disabled={lookup.isPending} title="Ask Hydrus, then the boorus that are on (Settings → Accounts)">
          {lookup.isPending ? "Looking up…" : "Look up on boorus"}
        </button>
      </div>
      {found.map((f) => (
        <div key={f.libraryId} className="post-boorus-file">
          <div className="small muted ellipsis">{names.get(f.libraryId) ?? f.md5}</div>
          {f.posts.map((p) => (
            <div key={p.booru + p.id} className="post-boorus-post">
              <button className="link" onClick={() => openUrl(p.url)} title={p.url}>
                {label(p.booru)} #{p.id}
              </button>
              {p.width && p.height && (
                <span className="muted small">
                  {p.width}×{p.height}
                </span>
              )}
              <BooruPostTags p={p} />
            </div>
          ))}
        </div>
      ))}
    </section>
  );
}

// ---- The creator on the boorus (creator page) -----------------------------

/** 1234 → "1.2k". */
function shortCount(n: number) {
  if (n >= 10_000) return `${Math.round(n / 1000)}k`;
  if (n >= 1000) return `${(n / 1000).toFixed(1).replace(/\.0$/, "")}k`;
  return String(n);
}

const FOUND_BY: Record<CreatorBooru["source"], string> = {
  user: "set by hand",
  files: "the artist tag of their files found there",
  other: "their artist tag on another booru",
  name: "their name is an artist there",
  shared: "shared creator profile",
  none: "not found there",
  unchecked: "not looked for yet",
};

/** The creator on the boorus that are on: as kept, then looked for again
 * (once per visit, when due). */
export function useCreatorBoorus(service: string, creatorId: string, names: string[]) {
  const qc = useQueryClient();
  const key = ["creatorBoorus", service, creatorId];
  // Refetched now and then: the rings follow downloads as they finish.
  const q = useQuery({ queryKey: key, queryFn: () => api.creatorBoorus(service, creatorId), refetchInterval: 20_000 });
  const refresh = useQuery({
    queryKey: ["creatorBoorusRefresh", service, creatorId],
    queryFn: async () => {
      const rows = await api.creatorBoorusRefresh(service, creatorId, names);
      qc.setQueryData(key, rows);
      return rows.length;
    },
    enabled: names.length > 0 && !!q.data?.length,
    staleTime: Infinity,
    retry: false,
  });
  return { rows: q.data ?? [], checking: refresh.isFetching };
}

/** A booru's favicon in a round button. */
function BooruCircle({
  icon,
  glyph,
  label,
  active,
  title,
  onClick,
}: {
  icon?: string;
  /** Shown instead of an icon. */
  glyph?: string;
  label: string;
  active: boolean;
  title: string;
  onClick?: () => void;
}) {
  const [failed, setFailed] = useState(false);
  return (
    <button
      type="button"
      className={`site-circle booru-circle${active ? " active" : ""}`}
      title={title}
      aria-label={label}
      aria-pressed={active}
      onClick={onClick}
    >
      {icon && !failed ? (
        <img src={icon} alt="" draggable={false} onError={() => setFailed(true)} />
      ) : (
        <span>{glyph ?? label.slice(0, 1).toUpperCase()}</span>
      )}
    </button>
  );
}

function mergedBoardCount(rows: CreatorBooru[]) {
  const boards = rows.filter((r) => r.search && r.count !== 0);
  let total = 0;
  let incomplete = false;
  for (const row of boards) {
    const progress = row.progress;
    if (progress?.indexed) total += progress.downloadable;
    else {
      total += Math.max(row.count ?? 0, progress?.downloadable ?? 0);
      if (row.count == null) incomplete = true;
    }
  }
  const label = total || !incomplete ? `~${shortCount(total)}${incomplete ? "*" : ""}` : "?";
  const title = `${total.toLocaleString()} known or estimated board listings before merging duplicates.${incomplete ? " Some boards have no complete count." : ""}`;
  return { boards: boards.length, label, title };
}

/** The boorus in the creator's row (after a divider), each with how many
 * posts it has of them; the open one lit. */
export function CreatorBooruCircles({
  rows,
  open,
  checking,
  onOpen,
}: {
  rows: CreatorBooru[];
  /** The open booru, or "all" (the merged listing). */
  open: BooruKey | "all" | null;
  checking: boolean;
  onOpen: (k: BooruKey | "all") => void;
}) {
  const { sites, label, byOrder } = useBoorus();
  rows = byOrder(rows, (r) => r.booru);
  const [all, setAll] = useState(false);
  // Only boorus that have the creator's posts (and the open one).
  const found = (r: CreatorBooru) => r.booru === open || (!!r.search && r.count !== 0);
  const shown = all ? rows : rows.filter(found);
  const hidden = rows.length - rows.filter(found).length;
  const mergedCount = mergedBoardCount(rows);
  if (!shown.length && !hidden) return null;
  return (
    <>
      <span className="sites-divider" aria-hidden="true" />
      {mergedCount.boards > 1 && (
        <span className="booru-slot">
          <BooruCircle
            glyph="✱"
            label="All boorus"
            active={open === "all"}
            title={`All boorus: the creator's posts on every booru, each file once. ${mergedCount.title}`}
            onClick={open === "all" ? undefined : () => onOpen("all")}
          />
          <span className="booru-count" title={mergedCount.title} aria-label={mergedCount.title}>{mergedCount.label}</span>
        </span>
      )}
      {shown.map((r) => {
        const lit = open === r.booru;
        const ring = booruRing(r);
        const count =
          r.source === "unchecked" ? (checking ? "…" : "") : r.search == null ? "–" : r.count == null ? "?" : shortCount(r.count);
        const title = `${label(r.booru)}${lit ? " (open)" : ""}: ${r.search ?? "not found"}${
          r.count != null ? ` · ${r.count.toLocaleString()} post${r.count === 1 ? "" : "s"}` : ""
        } (${FOUND_BY[r.source]})${ring ? `\n${ring.text}` : ""}`;
        return (
          <span key={r.booru} className={`booru-slot${r.search ? "" : " missing"}`}>
            {ring && <ProgressRing frac={ring.frac} synced={ring.synced} />}
            <BooruCircle
              icon={booruIcon(r.booru, sites.find((x) => x.key === r.booru)?.host)}
              label={label(r.booru)}
              active={lit}
              title={title}
              onClick={lit ? undefined : () => onOpen(r.booru)}
            />
            <span className="booru-count">{count}</span>
          </span>
        );
      })}
      {hidden > 0 && (
        <button
          type="button"
          className="booru-more"
          onClick={() => setAll(!all)}
          title={
            all
              ? "Hide the boorus without this creator's posts"
              : `${hidden} booru${hidden === 1 ? "" : "s"} without this creator's posts${
                  checking ? " (still looking)" : ""
                }: show them, to type a search by hand`
          }
        >
          {all ? "−" : `+${hidden}`}
        </button>
      )}
    </>
  );
}

/**
 * My creators' Boorus column: each booru with the creator's posts, as a small
 * icon ringed by how much is downloaded (pink when in sync), and whether the
 * creator is followed on the boorus. A click opens that booru's tab.
 */
export function BooruMiniList({ rows, followed, link }: { rows: CreatorBooru[]; followed: boolean; link: (k: BooruKey) => string }) {
  const { sites, label, byOrder } = useBoorus();
  rows = byOrder(rows, (r) => r.booru);
  if (!rows.length) return <span className="muted">—</span>;
  return (
    <span className="booru-minis">
      {followed && (
        <span className="follow-badge booru-follow" title="Followed on the boorus: new posts download">
          B
        </span>
      )}
      {rows.map((r) => {
        const ring = booruRing(r);
        const pct = ring ? Math.round(Math.max(0, Math.min(1, ring.frac)) * 100) : 0;
        return (
          <Link
            key={r.booru}
            to={link(r.booru)}
            className={`booru-mini${ring?.synced ? " synced" : ""}`}
            style={{ "--pct": `${pct}%` } as React.CSSProperties}
            title={`${label(r.booru)}: ${r.search}${r.count != null ? ` · ${r.count.toLocaleString()} posts` : ""}${ring ? `\n${ring.text}` : ""}`}
            onClick={(e) => e.stopPropagation()}
          >
            <img src={booruIcon(r.booru, sites.find((x) => x.key === r.booru)?.host)} alt={label(r.booru)} />
          </Link>
        );
      })}
    </span>
  );
}

/** How much of a creator's booru search is downloaded, for its ring. */
function booruRing(r: CreatorBooru): { frac: number; synced: boolean; text: string } | null {
  const p = r.progress;
  if (!r.search || !p) return null;
  // Until the whole search has been listed, the booru's count is the total.
  const total = p.indexed ? p.downloadable : Math.max(p.downloadable, r.count ?? 0);
  if (total <= 0) return null;
  const synced = p.indexed && p.have >= p.downloadable;
  return {
    frac: p.have / total,
    synced,
    text: synced
      ? `In sync: all ${total.toLocaleString()} downloadable posts downloaded`
      : `Downloaded ${p.have.toLocaleString()} of ${p.indexed ? "" : "about "}${total.toLocaleString()}${
          p.indexed ? "" : " (open the booru to list them all)"
        }`,
  };
}

/** A thin ring around a booru's circle: how much is downloaded. Pink once
 * every downloadable post is. */
function ProgressRing({ frac, synced }: { frac: number; synced: boolean }) {
  const size = 36;
  const stroke = 2.5;
  const r = size / 2 - stroke / 2;
  const c = 2 * Math.PI * r;
  const f = Math.max(0, Math.min(1, frac));
  return (
    <svg className={`booru-ring${synced ? " synced" : ""}`} width={size} height={size} viewBox={`0 0 ${size} ${size}`} aria-hidden>
      <circle className="booru-ring-track" cx={size / 2} cy={size / 2} r={r} strokeWidth={stroke} fill="none" />
      {f > 0 && (
        <circle
          className="booru-ring-fill"
          cx={size / 2}
          cy={size / 2}
          r={r}
          strokeWidth={stroke}
          fill="none"
          strokeLinecap="round"
          strokeDasharray={`${c * f} ${c}`}
          transform={`rotate(-90 ${size / 2} ${size / 2})`}
        />
      )}
    </svg>
  );
}

const sitePostPath = (s: SitePostRef) =>
  appPostPath(s.site, s.service, s.creatorId, s.postId);

/** Follow the creator's posts on every booru they're on: new posts download
 * on the follow schedule. Shows downloaded of downloadable across them. */
export function BooruFollowButton({
  site,
  service,
  creatorId,
  creatorName,
}: {
  site: SiteId;
  service: string;
  creatorId: string;
  creatorName: string;
}) {
  const qc = useQueryClient();
  const key = ["booruFollow", service, creatorId];
  const info = useQuery({ queryKey: key, queryFn: () => api.booruFollowInfo(service, creatorId), refetchInterval: 20_000 });
  const [asking, setAsking] = useState(false);
  const [backfill, setBackfill] = useState(true);
  const follow = useMutation({
    mutationFn: () => api.booruFollow(site, service, creatorId, creatorName, backfill),
    onSuccess: () => {
      setAsking(false);
      notify(backfill ? "Following on the boorus. Their posts there are being queued." : "Following on the boorus. New posts will download.");
      qc.invalidateQueries({ queryKey: key });
    },
    onError: (e) => notify(String(e), "err"),
  });
  const unfollow = useMutation({
    mutationFn: () => api.booruUnfollow(service, creatorId),
    onSuccess: () => {
      notify("Unfollowed on the boorus");
      qc.invalidateQueries({ queryKey: key });
    },
    onError: (e) => notify(String(e), "err"),
  });
  const i = info.data;
  if (!i || i.boorus === 0) return null;
  const counts = i.downloadable > 0 ? `${i.have.toLocaleString()}/${i.indexed ? "" : "~"}${i.downloadable.toLocaleString()}` : "";
  const synced = i.indexed && i.downloadable > 0 && i.have >= i.downloadable;
  const about = `${i.have.toLocaleString()} of ${i.indexed ? "" : "about "}${i.downloadable.toLocaleString()} posts downloaded across ${
    i.boorus
  } booru${i.boorus === 1 ? "" : "s"} (taken-down posts not counted)`;
  if (i.followed)
    return (
      <button
        className={`follow-badge following booru-follow${synced ? " complete" : ""}`}
        title={`Following on the boorus. ${about}.${
          i.checkedAt ? ` Last checked ${new Date(i.checkedAt * 1000).toLocaleString()}.` : ""
        } Click to unfollow.`}
        onClick={async () => (await ask("Stop following this creator on the boorus? Files already downloaded are kept.")) && unfollow.mutate()}
        disabled={unfollow.isPending}
      >
        <span className="when-idle">
          <span className="follow-check" aria-hidden>
            ✓
          </span>
          <span className="follow-count">{counts ? `Booru ${counts}` : "Booru"}</span>
        </span>
        <span className="when-hover">Unfollow</span>
      </button>
    );
  return (
    <div className="popover-anchor">
      <button className="follow-badge booru-follow" onClick={() => setAsking((a) => !a)} title={`Follow on the boorus. ${about}.`}>
        Booru{counts ? ` ${counts}` : ""}
      </button>
      {asking && (
        <div className="popover">
          <p>
            Follow this creator on the boorus ({i.boorus}): new posts of their saved booru searches download on the follow
            schedule. Blacklisted, taken-down and already downloaded posts are skipped.
          </p>
          <label className="check">
            <input type="checkbox" checked={backfill} onChange={(e) => setBackfill(e.target.checked)} />
            Also download all existing posts
          </label>
          <div className="row gap">
            <button className="btn primary" onClick={() => follow.mutate()} disabled={follow.isPending}>
              {follow.isPending ? "Following…" : "Follow"}
            </button>
            <button className="btn" onClick={() => setAsking(false)}>
              Cancel
            </button>
          </div>
        </div>
      )}
    </div>
  );
}

/** A booru download on the Downloaded page: its file from disk, the booru
 * post, and the site post with the same file (whose title it borrows). */
export function BooruLibraryCard({
  lp,
  showCreator,
  onView,
}: {
  lp: LibraryPost & { booru: BooruCard };
  showCreator?: boolean;
  /** Open the page's viewer at this file (else a viewer of this file alone). */
  onView?: () => void;
}) {
  const { label } = useBoorus();
  const b = lp.booru;
  const post = lp.post;
  const [viewing, setViewing] = useState(false);
  const [menu, setMenu] = useState<{ x: number; y: number } | null>(null);
  const links = useQuery({
    queryKey: ["fileBooruPosts", b.libraryId ?? null, null, null],
    queryFn: () => api.fileBooruPosts(b.libraryId ?? null, null, null),
    enabled: menu !== null && b.libraryId != null,
    staleTime: 60_000,
  });
  useEffect(() => {
    if (!menu) return;
    const close = () => setMenu(null);
    const key = (e: KeyboardEvent) => e.key === "Escape" && close();
    window.addEventListener("click", close);
    window.addEventListener("blur", close);
    window.addEventListener("resize", close);
    window.addEventListener("keydown", key);
    return () => {
      window.removeEventListener("click", close);
      window.removeEventListener("blur", close);
      window.removeEventListener("resize", close);
      window.removeEventListener("keydown", key);
    };
  }, [menu]);
  const urls = new Map([[b.url, { booru: b.booru, id: b.postId, url: b.url }]]);
  for (const p of links.data ?? []) {
    if (!urls.has(p.url)) urls.set(p.url, p);
  }
  const kind = b.name ? kindFromName(b.name) : "image";
  const creatorPath = appCreatorPath(post.site, post.service, post.creatorId);
  const creator = showCreator && post.service !== "booru" ? post.creatorName : null;
  const openFile = () => b.libraryId != null && (onView ? onView() : setViewing(true));
  return (
    <ShareCard className="post-card booru-card downloaded" items={[{ id: b.libraryId, size: lp.bytes, page: b.url }]}
      onClick={openFile}
      onContextMenu={(e) => {
        e.preventDefault();
        const rect = e.currentTarget.getBoundingClientRect();
        setMenu({ x: e.clientX || rect.left, y: e.clientY || rect.top });
      }}
    >
      <button
        type="button"
        className="post-cover"
        title={post.tags.slice(0, 30).join(", ")}
        aria-label={b.name ? `Open ${b.name}` : "Open saved file"}
      >
        {b.libraryId != null && kind === "video" ? (
          <VideoStill className="booru-card-video" src={localSrc(b.libraryId)} libraryId={b.libraryId} />
        ) : b.libraryId != null ? (
          <Thumb url={thumbSrc(b.libraryId)} direct fallback={<span className="thumb-fallback">?</span>} />
        ) : (
          <span className="thumb-fallback">?</span>
        )}
        <span className="booru-card-badges">
          {kind === "video" && <span className="badge">▶ Video</span>}
        </span>
      </button>
      {creator && (
        <div className="post-meta muted small">
          <Link to={creatorPath}>{creator}</Link>
        </div>
      )}
      {menu && createPortal(
        <div
          className="context-menu booru-file-links"
          style={{ left: Math.max(0, Math.min(menu.x, window.innerWidth - 240)), top: Math.max(0, Math.min(menu.y, window.innerHeight - 250)) }}
          onClick={(e) => e.stopPropagation()} onContextMenu={(e) => e.preventDefault()}
        >
          <details>
            <summary>Open URL</summary>
            <div>
              {[...urls.values()].map((p) => (
                <button key={p.url} onClick={() => { setMenu(null); void openUrl(p.url).catch((err) => notify(String(err), "err")); }}>
                  {label(p.booru)} #{p.id} ↗
                </button>
              ))}
              {links.isFetching && <span className="muted small">Loading known posts…</span>}
            </div>
          </details>
        </div>, document.body
      )}
      {viewing && b.libraryId != null && (
        <MediaViewer
          items={[{ src: localSrc(b.libraryId), name: b.name ?? `${label(b.booru)} ${b.postId}`, kind, localId: b.libraryId, hashes: { libraryId: b.libraryId }, booru: { label: label(b.booru), postId: b.postId, url: b.url, fileUrl: null, md5: null, width: null, height: null, sources: [] } }]}
          index={0}
          onIndex={() => {}}
          onClose={() => setViewing(false)}
        />
      )}
    </ShareCard>
  );
}

// A file named without an extension (paheal) carries it in the fragment ("#.mp4").
const fileName = (url: string) => {
  const name = decodeURIComponent(url.split(/[?#]/)[0].split("/").pop() ?? "");
  const frag = /#\.([a-z0-9]{1,5})$/i.exec(url)?.[1];
  return frag && !name.includes(".") ? `${name}.${frag}` : name;
};

/** The creator's posts on a booru, loaded from it page by page: in place of
 * the creator page's posts. */
export function BooruGallery({
  site,
  service,
  creatorId,
  creatorName,
  row,
  names,
}: {
  site: SiteId;
  service: string;
  creatorId: string;
  creatorName: string;
  row: CreatorBooru;
  names: string[];
}) {
  const qc = useQueryClient();
  const { label } = useBoorus();
  const name = label(row.booru);
  const [text, setText] = useState(row.search ?? "");
  useEffect(() => setText(row.search ?? ""), [row.search, row.booru]);
  const saved = (rows: CreatorBooru[]) => qc.setQueryData(["creatorBoorus", service, creatorId], rows);
  const setSearch = useMutation({
    mutationFn: (q: string | null) => api.setCreatorBooruSearch(service, creatorId, row.booru, q, names),
    onSuccess: saved,
    onError: (e) => notify(String(e), "err"),
  });
  const recheck = useMutation({
    mutationFn: () => api.creatorBoorusRefresh(service, creatorId, names, true),
    onSuccess: (rows) => {
      saved(rows);
      qc.invalidateQueries({ queryKey: ["booruCreatorPosts", service, creatorId] });
    },
    onError: (e) => notify(String(e), "err"),
  });
  const postsKey = ["booruCreatorPosts", service, creatorId, row.booru, row.search];
  const told = (r: BooruQueued) => toldQueued(r, name);
  const queueAll = useMutation({
    mutationFn: () => api.queueBooruCreator(site, service, creatorId, creatorName, row.booru),
    onSuccess: (r) => {
      told(r);
      qc.invalidateQueries({ queryKey: postsKey });
    },
    onError: (e) => notify(String(e), "err"),
  });
  const posts = useInfiniteQuery({
    queryKey: postsKey,
    queryFn: ({ pageParam }) => api.booruCreatorPosts(service, creatorId, row.booru, pageParam),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next ?? undefined,
    enabled: !!row.search,
    staleTime: 300_000,
  });
  // Each page listed is kept: the rings and the follow count move with it.
  const pages = posts.data?.pages.length ?? 0;
  const loadedPosts = new Set(posts.data?.pages.flatMap((page) => page.items.map((post) => post.id))).size;
  const count = row.count != null && row.count >= loadedPosts ? row.count : null;
  useEffect(() => {
    if (!pages) return;
    qc.invalidateQueries({ queryKey: ["creatorBoorus", service, creatorId] });
    qc.invalidateQueries({ queryKey: ["booruFollow", service, creatorId] });
  }, [pages, qc, service, creatorId]);
  const dirty = text.trim() !== (row.search ?? "");
  return (
    <>
      <div className="toolbar booru-toolbar">
        <form
          className="row gap"
          onSubmit={async (e) => {
            e.preventDefault();
            const query = text.trim().split(/\s+/).join(" ");
            if (row.search && row.search !== query &&
                !await ask(`Replace the mapped query on ${name}? The previous exact query will be blacklisted so it cannot return through automatic discovery or shared profiles.`)) return;
            setSearch.mutate(query || null);
          }}
        >
          <TagInput
            value={text}
            onChange={setText}
            booru={row.booru}
            placeholder={`Tags on ${name} (usually the artist tag)…`}
            title={`What to search ${name} for to find this creator's posts: usually their artist tag (e.g. some_artist). Press Enter to save it for this creator.`}
          />
          {dirty && (
            <button className="btn small" type="submit" disabled={setSearch.isPending}>
              Save
            </button>
          )}
        </form>
        <span className="muted small">
          {count != null ? `${count.toLocaleString()} post${count === 1 ? "" : "s"} · ` : row.search && "Post count unknown · "}
          {FOUND_BY[row.source]}
        </span>
        {(row.source === "user" || row.source === "shared") && row.search && (
          <button
            className="btn ghost small"
            onClick={async () => {
              if (await ask(`Blacklist this mapped query on ${name} and look for the creator again? It won't be restored by automatic or shared mappings.`)) setSearch.mutate(null);
            }}
            title="Blacklist this exact mapped query and look for the creator again"
          >
            Blacklist & find automatically
          </button>
        )}
        <button
          className="btn ghost small"
          onClick={() => recheck.mutate()}
          disabled={recheck.isPending}
          title="Look for the creator on the boorus again, and count their posts"
        >
          {recheck.isPending ? "Checking…" : "↻ Check again"}
        </button>
        {row.search && (
          <button
            className="btn small"
            onClick={async () => { if (await ask(`Queue all eligible posts for ${creatorName} on ${name}?`)) queueAll.mutate(); }}
            disabled={queueAll.isPending}
            title={`Download the original file of every post of this search on ${name} (not the blacklisted ones, nor ones already downloaded)`}
          >
            {queueAll.isPending ? "Queuing…" : `⬇ Download all from ${name}`}
          </button>
        )}
        {row.url && (
          <button className="btn ghost small" onClick={() => openUrl(row.url!)}>
            Open on {name} ↗
          </button>
        )}
      </div>
      {!row.search && (
        <div className="muted pad">
          {row.source === "unchecked"
            ? `Looking for this creator on ${name}…`
            : `Not found on ${name}. Type the tags they're under there (usually their artist tag) and press Enter.`}
        </div>
      )}
      {posts.isError && <BooruError error={posts.error} onRetry={() => void posts.refetch()} />}
      {posts.isLoading && (
        <div className="muted pad">
          <span className="spinner" /> Loading {name}…
        </div>
      )}
      {row.search && <BooruPostGrid site={site} service={service} creatorId={creatorId} creatorName={creatorName} creatorBooru={row.booru} postsKey={postsKey} posts={posts} />}
    </>
  );
}

/** The creator's posts on all of their boorus, merged: each file once. */
export function MergedBooruGallery({
  site,
  service,
  creatorId,
  creatorName,
  rows,
}: {
  site: SiteId;
  service: string;
  creatorId: string;
  creatorName: string;
  rows: CreatorBooru[];
}) {
  const qc = useQueryClient();
  const { label } = useBoorus();
  const found = rows.filter((r) => r.search && r.count !== 0);
  // Keyed by the searches only: the counts change as pages load, and a
  // new key would start the list over (and drop the selection).
  const postsKey = [
    "booruCreatorPosts",
    service,
    creatorId,
    "all",
    rows
      .filter((r) => r.search)
      .map((r) => `${r.booru}=${r.search}`)
      .join(" "),
  ];
  const posts = useInfiniteQuery({
    queryKey: postsKey,
    queryFn: ({ pageParam }) => api.booruCreatorMerged(service, creatorId, pageParam),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next ?? undefined,
    enabled: found.length > 0,
    staleTime: 300_000,
  });
  const pages = posts.data?.pages.length ?? 0;
  useEffect(() => {
    if (!pages) return;
    qc.invalidateQueries({ queryKey: ["creatorBoorus", service, creatorId] });
    qc.invalidateQueries({ queryKey: ["booruFollow", service, creatorId] });
  }, [pages, qc, service, creatorId]);
  const queueAll = useMutation({
    mutationFn: async () => {
      const total: BooruQueued = { queued: 0, had: 0, blocked: 0, tagBlocked: 0, noFile: 0 };
      // One booru after another. The same file from several boorus is fetched
      // once: the other downloads wait for it and link to it.
      for (const r of found) {
        const q = await api.queueBooruCreator(site, service, creatorId, creatorName, r.booru);
        total.queued += q.queued;
        total.had += q.had;
        total.blocked += q.blocked;
        total.tagBlocked += q.tagBlocked;
        total.noFile += q.noFile;
      }
      return total;
    },
    onSuccess: (r) => {
      toldQueued(r, "the boorus");
      qc.invalidateQueries({ queryKey: postsKey });
    },
    onError: (e) => notify(String(e), "err"),
  });
  return (
    <>
      <div className="toolbar booru-toolbar">
        <span className="muted small">
          {found.map((r) => `${label(r.booru)}: ${r.search}`).join(" · ")} · each file once (by MD5)
        </span>
        {found.length > 0 && (
          <button
            className="btn small"
            onClick={async () => { if (await ask(`Queue all eligible posts for ${creatorName} from every matched booru?`)) queueAll.mutate(); }}
            disabled={queueAll.isPending}
            title="Download every post's original file from all of these boorus (each file once; not the blacklisted ones, nor ones already downloaded)"
          >
            {queueAll.isPending ? "Queuing…" : "⬇ Download all from every booru"}
          </button>
        )}
      </div>
      {posts.isError && <BooruError error={posts.error} onRetry={() => void posts.refetch()} />}
      {posts.isLoading && (
        <div className="muted pad">
          <span className="spinner" /> Loading the boorus…
        </div>
      )}
      <BooruPostGrid site={site} service={service} creatorId={creatorId} creatorName={creatorName} postsKey={postsKey} posts={posts} />
    </>
  );
}

/** A file the cache or listing leaves out, but the booru can resolve by ID. */
const fetchedApart = (p: BooruPost) => !p.fileUrl && !p.hidden &&
  (p.booru === "sankaku" || p.booru === "idolcomplex" ? /^[a-z0-9]+$/i : /^\d+$/).test(p.id);

/** Whether a listed booru post can be queued for download. */
/** Only open a local video while its thumbnail is on screen. */
function LocalBooruStill({ libraryId, fallback, onError }: {
  libraryId: number;
  fallback: React.ReactNode;
  onError: () => void;
}) {
  const box = useRef<HTMLDivElement>(null);
  const [visible, setVisible] = useState(false);
  useEffect(() => {
    if (!box.current) return;
    const observer = new IntersectionObserver(([entry]) => setVisible(entry.isIntersecting));
    observer.observe(box.current);
    return () => observer.disconnect();
  }, []);
  return (
    <div className="thumb" ref={box}>
      {visible
        ? <VideoStill src={localSrc(libraryId)} libraryId={libraryId} onError={onError} />
        : <div className="thumb-fallback">{fallback}</div>}
    </div>
  );
}

/** The thumbnail of a post whose list left its file out (deleted or
 * pending on a Danbooru-type booru), read from its page when shown. */
function PagePostThumb({ booru, id }: { booru: BooruKey; id: string }) {
  const q = useQuery({ queryKey: ["booruPageThumb", booru, id], queryFn: () => api.booruPageThumb(booru, id), staleTime: Infinity, retry: false });
  return <Thumb url={q.data} fallback={<span className="thumb-fallback">{q.isLoading ? "…" : "?"}</span>} />;
}

function BooruGridThumb({ post, large, video }: { post: BooruListed; large: boolean; video: boolean }) {
  const [localFailed, setLocalFailed] = useState(false);
  const fallback = <span className="thumb-fallback">?</span>;
  if (post.libraryId != null && !localFailed) {
    const onError = () => setLocalFailed(true);
    return video
      ? <LocalBooruStill libraryId={post.libraryId} fallback={fallback} onError={onError} />
      : <Thumb url={thumbSrc(post.libraryId)} direct retry={false} fallback={fallback} onError={onError} />;
  }
  return !post.previewUrl && post.pageFile
    ? <PagePostThumb booru={post.booru} id={post.id} />
    : <Thumb url={(large && post.sampleUrl) || post.previewUrl} fallback={fallback} />;
}

export function canQueueBooru(p: BooruListed) {
  return !p.downloaded && !p.queued && !p.blocked && !p.tagBlocked && (!!p.fileUrl || fetchedApart(p));
}

/** What queueing booru posts did, as a message. */
export function toldQueued(r: BooruQueued, name: string) {
  const parts = [
    `${r.queued.toLocaleString()} file${r.queued === 1 ? "" : "s"} queued from ${name}`,
    r.had ? `${r.had.toLocaleString()} already downloaded or queued` : "",
    r.blocked ? `${r.blocked.toLocaleString()} blacklisted` : "",
    r.tagBlocked ? `${r.tagBlocked.toLocaleString()} blocked by tag` : "",
    r.noFile ? `${r.noFile.toLocaleString()} without a file ${name} shows` : "",
  ].filter(Boolean);
  notify(parts.join(" · "));
}

/**
 * Booru posts as cards (one booru's search, or all of the creator's boorus
 * merged): view, download, blacklist.
 */
/** Each grid's picked posts, kept if the grid is drawn anew (a refresh). */
const SELECTIONS = new Map<string, Set<string>>();

function useStickySelection(key: string): [Set<string>, (v: Set<string> | ((s: Set<string>) => Set<string>)) => void] {
  const [sel, setSel] = useState<Set<string>>(() => SELECTIONS.get(key) ?? new Set());
  useEffect(() => setSel(SELECTIONS.get(key) ?? new Set()), [key]);
  const set = (v: Set<string> | ((s: Set<string>) => Set<string>)) =>
    setSel((cur) => {
      const next = typeof v === "function" ? v(cur) : v;
      if (next.size) SELECTIONS.set(key, next);
      else SELECTIONS.delete(key);
      return next;
    });
  return [sel, set];
}

export function BooruPostGrid({
  site,
  service,
  creatorId,
  creatorName,
  creatorBooru,
  queue,
  postsKey,
  posts,
  keepLiveCachePages = false,
  directPost = false,
}: {
  site?: SiteId;
  service?: string;
  creatorId?: string;
  creatorName?: string;
  /** A single-site creator gallery does not need to repeat the active site's icon. */
  creatorBooru?: BooruKey;
  /** How posts are queued (instead of under the creator above). */
  queue?: (ps: BooruListed[]) => Promise<BooruQueued>;
  postsKey: readonly unknown[];
  posts: UseInfiniteQueryResult<InfiniteData<BooruPage>>;
  /** Live cache misses are classified and then stored; do not replay old pages. */
  keepLiveCachePages?: boolean;
  directPost?: boolean;
}) {
  const manualPage = keepLiveCachePages && !posts.data?.pages.at(-1)?.items.length;
  const searchId = JSON.stringify(postsKey);
  const activeSearch = useRef(searchId);
  useEffect(() => {
    activeSearch.current = searchId;
    return () => { activeSearch.current = ""; };
  }, [searchId]);
  const [findingFor, setFindingFor] = useState<string | null>(null);
  const findingMissing = findingFor === searchId;
  const nextPage = () => {
    if (!findingMissing && posts.hasNextPage && !posts.isFetchingNextPage) void posts.fetchNextPage({ cancelRefetch: false });
  };
  const findMissing = async () => {
    if (findingMissing || posts.isFetchingNextPage) return;
    setFindingFor(searchId);
    try {
      // A deliberate, bounded search through already-cached pages. Each uses
      // the same site's request gate; stop at a post, the end, or an error.
      await findNextUncached(() => posts.fetchNextPage({ cancelRefetch: false }), () => activeSearch.current === searchId);
    } finally {
      setFindingFor((current) => current === searchId ? null : current);
    }
  };
  const qc = useQueryClient();
  const { sites, label } = useBoorus();
  // Boorus whose cards show samples instead of tiny thumbnails (setting).
  const booruSettings = useQuery({ queryKey: ["settings"], queryFn: api.settings, staleTime: 60_000 });
  const largeThumbs = new Set(
    Object.entries(booruSettings.data?.boorus.sites ?? {})
      .filter(([, a]) => a?.largeThumbs)
      .map(([k]) => k),
  );
  const same = (a: BooruListed, b: BooruListed) =>
    (a.booru === b.booru && a.id === b.id) || (!!a.md5 && a.md5.toLowerCase() === b.md5?.toLowerCase());
  // Change listed posts in place (after queueing or blacklisting).
  const patch = (p: BooruListed, change: Partial<BooruListed>) =>
    qc.setQueryData<InfiniteData<BooruPage>>(postsKey, (d) =>
      d && {
        ...d,
        pages: d.pages.map((pg) => ({ ...pg, items: pg.items.map((x) => (same(x, p) ? { ...x, ...change } : x)) })),
      },
    );
  // Downloads finishing (or failing) change the cards as they happen: the
  // listed posts' state is read again from the database (not the booru).
  const stateTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const refreshStates = () => {
    if (stateTimer.current) return;
    stateTimer.current = setTimeout(async () => {
      stateTimer.current = null;
      const d = qc.getQueryData<InfiniteData<BooruPage>>(postsKey);
      const listed = d?.pages.flatMap((pg) => pg.items) ?? [];
      if (!listed.length) return;
      try {
        const states = await api.booruStates(listed.map((p) => ({ booru: p.booru, id: p.id, md5: p.md5 })));
        const by = new Map(states.map((x) => [`${x.booru}:${x.id}`, x]));
        qc.setQueryData<InfiniteData<BooruPage>>(postsKey, (d) =>
          d && {
            ...d,
            pages: d.pages.map((pg) => ({
              ...pg,
              items: pg.items.map((x) => {
                const st = by.get(`${x.booru}:${x.id}`);
                if (!st || (st.downloaded === x.downloaded && st.libraryId === x.libraryId && st.queued === x.queued)) return x;
                return { ...x, downloaded: st.downloaded, libraryId: st.libraryId, queued: st.queued };
              }),
            })),
          },
        );
      } catch {
        // Shown as it was; the next change tries again.
      }
    }, 800);
  };
  useEffect(() => () => {
    if (stateTimer.current) clearTimeout(stateTimer.current);
  }, []);
  useTauriEvent("download-status", refreshStates);
  useTauriEvent("downloads-changed", refreshStates);
  const queueSome = useMutation({
    mutationFn: (ps: BooruListed[]) =>
      queue ? queue(ps) : api.queueBooruPosts(site!, service!, creatorId!, creatorName!, ps),
    // Shown as queued at once: the buttons stay free for the next files.
    onMutate: (ps) => ps.forEach((p) => patch(p, { queued: true })),
    onSuccess: (r, ps) => {
      if (!r.queued) ps.forEach((p) => patch(p, { queued: false }));
      const boorus = new Set(ps.map((p) => p.booru));
      toldQueued(r, boorus.size === 1 ? label(ps[0].booru) : "the boorus");
      // Only these leave the selection: posts picked meanwhile stay picked.
      setSelected((sel) => {
        const next = new Set(sel);
        ps.forEach((p) => next.delete(`${p.booru}:${p.id}`));
        return next;
      });
    },
    onError: (e, ps) => {
      ps.forEach((p) => patch(p, { queued: false }));
      notify(String(e), "err");
    },
  });
  const download = (ps: BooruListed[]) => {
    const ok = ps.filter(canQueueBooru);
    if (ok.length) queueSome.mutate(ok);
    else notify("Nothing to download: already downloaded, queued, blacklisted or without a file");
  };
  // The blacklist is by file: every listed post with the same MD5 changes.
  const block = useMutation({
    mutationFn: ({ p, on }: { p: BooruListed; on: boolean }) => api.setBooruBlocked(p.booru, p.id, on),
    onSuccess: (_, { p, on }) => patch(p, on ? { blocked: true, queued: false } : { blocked: false }),
    onError: (e) => notify(String(e), "err"),
  });
  // Each file once (a later page can repeat a post, or the same file).
  const seen = new Set<string>();
  const listed: BooruListed[] = [];
  for (const p of posts.data?.pages.flatMap((pg) => pg.items) ?? []) {
    const keys = [`${p.booru}:${p.id}`, ...(p.md5 ? [p.md5.toLowerCase()] : [])];
    if (keys.some((k) => seen.has(k))) continue;
    keys.forEach((k) => seen.add(k));
    listed.push(p);
  }
  // Searches (not a creator's own booru tab) can be narrowed to, or away
  // from, the creators you follow (by their artist tags), and hide what's
  // downloaded.
  const filtering = !creatorId;
  const creators = useTagCreators();
  const [followFilter, setFollowFilter] = usePersistent<"all" | "only" | "hide">("booru-follow-filter", "all");
  const [hideDownloaded, setHideDownloaded] = usePersistent("booru-hide-downloaded", false);
  const [hideHidden, setHideHidden] = usePersistent("booru-hide-hidden", false);
  const [hideDeleted, setHideDeleted] = usePersistent("booru-hide-deleted", false);
  const [creatorDownloads, setCreatorDownloads] = usePersistent<"all" | "downloaded" | "notDownloaded" | "queued">("creator-booru-download-filter", "all");
  const followedBy = (p: BooruListed) => {
    const c = postCreator(p.tags, creators);
    return c?.followed ? c : undefined;
  };
  const items = listed.filter((p) => {
    if (directPost) return true;
    if (!filtering) {
      if (creatorDownloads === "downloaded") return p.downloaded;
      if (creatorDownloads === "queued") return !p.downloaded && p.queued;
      if (creatorDownloads === "notDownloaded") return !p.downloaded && !p.queued;
      return true;
    }
    if (hideDownloaded && p.downloaded) return false;
    if (p.hidden === "deleted" ? hideDeleted : p.hidden && hideHidden) return false;
    return followFilter === "all" || !!followedBy(p) === (followFilter === "only");
  });
  // The viewer shows the posts whose file is downloaded (from disk) or
  // that the booru lets us see.
  const viewable = items.filter((p) => p.libraryId != null || p.fileUrl || fetchedApart(p));
  const viewerItems: ViewerItem[] = viewable.map((p) => {
    const file = p.fileUrl ? fileName(p.fileUrl) : "";
    return {
      src: p.libraryId != null ? localSrc(p.libraryId) : p.fileUrl ? relayed(p.fileUrl) : booruFileSrc(p.booru, p.id),
      localId: p.libraryId ?? undefined,
      neverDownload: p.downloaded || p.blocked || p.tagBlocked ? undefined : async () => {
        await api.setBooruBlocked(p.booru, p.id, true);
        patch(p, { blocked: true, queued: false });
      },
      booruFile: fetchedApart(p) && (!p.fileType || p.libraryId != null) ? { booru: p.booru, id: p.id } : undefined,
      name: file || `${label(p.booru)} ${p.id}`,
      link: { label: `${label(p.booru)} #${p.id}`, url: p.url },
      kind: file ? kindFromName(file) : p.fileType?.startsWith("video/") ? "video" : "image",
      hashes: { libraryId: p.libraryId, md5: p.md5 },
      booru: {
        label: label(p.booru),
        postId: p.id,
        url: p.url,
        fileUrl: p.fileUrl,
        md5: p.md5,
        width: p.width,
        height: p.height,
        sources: p.sources,
        hidden: p.hidden,
      },
    };
  });
  const [viewing, setViewing] = useState<number | null>(null);
  // A new search (a tag clicked in the viewer): the viewer closes.
  const searchKey = JSON.stringify(postsKey);
  useEffect(() => setViewing(null), [searchKey]);
  const openedDirect = useRef<string | null>(null);
  useEffect(() => {
    if (!directPost) { openedDirect.current = null; return; }
    if (viewable.length && openedDirect.current !== searchKey) {
      openedDirect.current = searchKey;
      setViewing(0);
    }
  }, [directPost, searchKey, viewable.length]);
  // Ctrl-click picks posts, Shift-click picks a run of them.
  const keyOf = (p: BooruListed) => `${p.booru}:${p.id}`;
  const [selected, setSelected] = useStickySelection(JSON.stringify(postsKey.slice(0, 4)));
  const anchor = useRef<number | null>(null);
  const [menu, setMenu] = useState<{ x: number; y: number; posts: BooruListed[] } | null>(null);
  const picked = items.filter((p) => selected.has(keyOf(p)));
  useEffect(() => {
    if (!selected.size) return;
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && viewing == null && setSelected(new Set());
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [selected.size, viewing]);
  const pick = (e: React.MouseEvent, i: number) => {
    const k = keyOf(items[i]);
    if (e.shiftKey && anchor.current != null) {
      const [a, b] = anchor.current < i ? [anchor.current, i] : [i, anchor.current];
      const next = new Set(e.ctrlKey || e.metaKey ? selected : []);
      items.slice(a, b + 1).forEach((p) => next.add(keyOf(p)));
      setSelected(next);
    } else {
      const next = new Set(selected);
      if (next.has(k)) next.delete(k);
      else next.add(k);
      setSelected(next);
      anchor.current = i;
    }
  };
  const viewerPost = (i: number) => viewable[i];
  const afterDelete = (p: BooruListed, blacklisted: boolean) => {
    patch(p, { downloaded: false, libraryId: null, blocked: blacklisted || p.blocked });
    refreshStates();
  };
  const deletingCard = useRef(false);
  const deleteCard = async (p: BooruListed) => {
    // Use the current gallery row: the copy may have gone since right-click.
    const row = listed.find((x) => keyOf(x) === keyOf(p));
    if (row?.libraryId == null || deletingCard.current) return;
    deletingCard.current = true;
    try {
      const name = row.fileUrl ? fileName(row.fileUrl) : `${label(row.booru)} #${row.id}`;
      if (await removeSavedFile(row.libraryId, name, true)) afterDelete(row, true);
    } catch (e) {
      notify(String(e), "err");
    } finally {
      deletingCard.current = false;
    }
  };
  return (
    <>
      {directPost && viewing == null && posts.isSuccess && (
        <div className="row gap pad">
          {viewable.length > 0
            ? <button className="btn" onClick={() => setViewing(0)}>Open post in viewer</button>
            : listed.length > 0
              ? <><span className="muted">The site did not provide a viewable file.</span><button className="btn small" onClick={() => void openUrl(listed[0].url)}>Open on site</button></>
              : <span className="muted">No matching post was returned.</span>}
        </div>
      )}
      {!directPost && <>
      {picked.length > 0 && (
        <div className="toolbar booru-selection">
          <b>{picked.length.toLocaleString()} selected</b>
          <button className="btn small primary" disabled={queueSome.isPending} onClick={() => download(picked)}>
            ⬇ Download {picked.filter(canQueueBooru).length.toLocaleString()}
          </button>
          <button className="btn small ghost" onClick={() => setSelected(new Set(items.map(keyOf)))}>
            Select all listed
          </button>
          <button className="btn small ghost" onClick={() => setSelected(new Set())}>
            Clear (Esc)
          </button>
          <span className="muted small">Ctrl-click picks posts · Shift-click picks a run · right-click for more</span>
        </div>
      )}
      {!filtering && listed.length > 0 && (
        <div className="booru-filters small">
          <label className="row gap">
            Download state
            <select aria-label="Download state" value={creatorDownloads} onChange={(e) => setCreatorDownloads(e.target.value as typeof creatorDownloads)}>
              <option value="all">All posts</option>
              <option value="downloaded">Downloaded</option>
              <option value="notDownloaded">Not downloaded</option>
              <option value="queued">Queued</option>
            </select>
          </label>
          {items.length < listed.length && <span className="muted">{items.length.toLocaleString()} of {listed.length.toLocaleString()} loaded posts shown</span>}
        </div>
      )}
      {filtering && listed.length > 0 && (
        <div className="booru-filters small">
          <label className="check" title="Only posts tagged with the artist tag of a creator you follow on the mirror sites">
            <input type="radio" checked={followFilter === "only"} onChange={() => setFollowFilter("only")} onClick={() => followFilter === "only" && setFollowFilter("all")} />
            Only my creators
          </label>
          <label className="check" title="Hide posts tagged with the artist tag of a creator you follow on the mirror sites">
            <input type="radio" checked={followFilter === "hide"} onChange={() => setFollowFilter("hide")} onClick={() => followFilter === "hide" && setFollowFilter("all")} />
            Hide followed creators
          </label>
          <label className="check">
            <input type="checkbox" checked={hideDownloaded} onChange={(e) => setHideDownloaded(e.target.checked)} />
            Hide downloaded
          </label>
          <label className="check" title="Hide posts marked hidden, pending, or taken down">
            <input type="checkbox" checked={hideHidden} onChange={(e) => setHideHidden(e.target.checked)} />
            Hide hidden
          </label>
          <label className="check">
            <input type="checkbox" checked={hideDeleted} onChange={(e) => setHideDeleted(e.target.checked)} />
            Hide deleted
          </label>
          {followFilter !== "all" && (
            <button className="link small" onClick={() => setFollowFilter("all")}>
              show all
            </button>
          )}
          {items.length < listed.length && (
            <span className="muted">
              {items.length.toLocaleString()} of {listed.length.toLocaleString()} loaded posts shown
            </span>
          )}
        </div>
      )}
      <div className="grid posts">
        {items.map((p, i) => {
          const mine = filtering ? followedBy(p) : undefined;
          const at = viewable.indexOf(p);
          const video = !!p.fileType?.startsWith("video/") || (!!p.fileUrl && kindFromName(fileName(p.fileUrl)) === "video");
          const sources = filtering
            ? p.also ?? []
            : [p, ...(p.also ?? [])]
              .filter((source, i, all) => source.booru !== creatorBooru && all.findIndex((x) => x.booru === source.booru) === i)
              .slice(0, 4);
          return (
            <ShareCard
              key={keyOf(p)}
              items={p.blocked || p.tagBlocked ? [] : [{ id: p.libraryId, url: p.fileUrl, page: p.url }]}
              onClick={(e) => {
                if (e.ctrlKey || e.metaKey || e.shiftKey) {
                  e.preventDefault();
                  pick(e, i);
                } else if (selected.size) pick(e, i);
                else if (at >= 0) setViewing(at);
                else void openUrl(p.url);
              }}
              className={`post-card booru-card${p.downloaded ? " downloaded" : ""}${p.blocked || p.tagBlocked ? " blocked" : ""}${!p.fileUrl && (p.hidden === "deleted" || p.hidden === "banned") ? " gone" : ""}${!p.fileUrl && p.hidden === "pending" ? " pending" : ""}${selected.has(keyOf(p)) ? " selected" : ""}`}
              onContextMenu={(e) => {
                e.preventDefault();
                const inSel = selected.has(keyOf(p)) && picked.length > 1;
                setMenu({ x: e.clientX, y: e.clientY, posts: inSel ? picked : [p] });
              }}
            >
              <button
                type="button"
                className="post-cover"
                title={at >= 0 || fetchedApart(p) ? p.tags.slice(0, 30).join(", ") : hiddenWhy(label(p.booru), p.hidden)}
              >
                <BooruGridThumb key={p.libraryId ?? "remote"} post={p} large={largeThumbs.has(p.booru)} video={video} />
                <span className="booru-card-badges">
                  {p.downloaded && <span className="badge ok">✓ Downloaded</span>}
                  {!p.downloaded && p.queued && <span className="badge">Queued</span>}
                  {p.blocked && <span className="badge warn">Blacklisted</span>}
                  {!p.blocked && p.tagBlocked && (
                    <span className="badge warn" title={`Has the blacklisted tag "${p.tagBlocked}"`}>
                      Blocked by tag
                    </span>
                  )}
                  {video && <span className="badge">▶ Video</span>}
                  {mine && (
                    <span className="badge creator-followed" title={`You follow ${mine.name}`}>
                      ✓ {mine.name}
                    </span>
                  )}
                  {/* rule34.us lists leave the file out (it's read from the post page): not hidden. */}
                  {!p.fileUrl && (!fetchedApart(p)) && (
                    <span className={`badge${p.hidden === "banned" || p.hidden === "deleted" ? " gone" : p.hidden === "pending" ? " pending" : ""}`}>
                      {p.hidden === "banned" ? "Taken down" : p.hidden === "deleted" ? "Deleted" : p.hidden === "pending" ? "Pending" : "Hidden"}
                    </span>
                  )}
                </span>
              </button>
              <div className={`post-meta small row gap${filtering ? "" : " booru-creator-meta"}`}>
                {filtering && (
                  <>
                    <button type="button" className="link" onClick={() => void openUrl(p.url)} title={`Open on ${label(p.booru)}`}>
                      {p.also?.length ? `${label(p.booru)} ` : ""}#{p.id}
                    </button>
                    {p.width && p.height ? <span className="muted">{p.width}×{p.height}</span> : null}
                  </>
                )}
                {sources.map((source) => {
                  const name = label(source.booru);
                  const title = filtering ? `Also on ${name}: #${source.id}` : `Open on ${name}`;
                  return (
                    <button key={`${source.booru}:${source.id}`} type="button" className="link booru-also"
                      onClick={() => void openUrl(source.url)} title={title} aria-label={title}>
                      <AccountIcon src={booruIcon(source.booru, sites.find((x) => x.key === source.booru)?.host)} label={name} />
                    </button>
                  );
                })}
                {filtering && p.sitePost && (
                  <Link
                    to={sitePostPath(p.sitePost)}
                    className="booru-site-post"
                    title={`The same file is in this post: ${p.sitePost.title || p.sitePost.postId}`}
                  >
                    {p.sitePost.title || "Site post"}
                  </Link>
                )}
                <span className="booru-card-actions">
                  {filtering && canQueueBooru(p) && (
                    <button
                      className="btn ghost small"
                      onClick={() => download([p])}
                      title="Download this post's original file"
                    >
                      ⬇
                    </button>
                  )}
                  <button
                    className="btn ghost small"
                    onClick={() => block.mutate({ p, on: !p.blocked })}
                    title={p.blocked ? "Take off the blacklist" : "Blacklist: never download this file (on any booru)"}
                    aria-label={p.blocked ? "Take off the blacklist" : "Blacklist this file"}
                  >
                    {p.blocked ? "Unblock" : "⛔"}
                  </button>
                </span>
              </div>
            </ShareCard>
          );
        })}
      </div>
      {posts.isSuccess && listed.length === 0 && <div className="muted pad">
        {keepLiveCachePages
          ? `No uncached posts found in ${posts.data?.pages.length ?? 0} checked page(s).${posts.hasNextPage ? " More results may be farther down." : " The site returned no more pages."}`
          : "No posts."}
      </div>}
      {posts.isSuccess && listed.length > 0 && items.length === 0 && <div className="muted pad">None of the loaded posts match these filters.</div>}
      {manualPage && posts.hasNextPage ? (
        <button type="button" className="btn small" disabled={posts.isFetchingNextPage || findingMissing} onClick={() => void findMissing()}>
          {findingMissing ? "Checking pages…" : "Find next uncached posts (up to 5 pages)"}
        </button>
      ) : (
        <InfiniteSentinel onVisible={nextPage} disabled={!posts.hasNextPage} version={posts.data?.pages.length} />
      )}
      {posts.isFetchingNextPage && (
        <div className="muted pad">
          <span className="spinner" /> Loading more…
        </div>
      )}
      </>}
      {viewing != null && viewerItems[viewing] && (
        <MediaViewer
          key={searchKey}
          items={viewerItems}
          index={viewing}
          gallery={{
            hasMore: posts.hasNextPage,
            loadedPages: posts.data?.pages.length ?? 0,
            fetchMore: async () => (await posts.fetchNextPage({ cancelRefetch: false, throwOnError: true })).data?.pages.length ?? 0,
          }}
          onIndex={setViewing}
          onClose={() => setViewing(null)}
          onDeleted={(f, blacklisted) => {
            const p = listed.find((row) => row.libraryId === f.localId);
            if (p) afterDelete(p, !!blacklisted);
          }}
          onDownload={(i) => {
            const p = viewerPost(i);
            const fresh = p && (items.find((x) => same(x, p)) ?? p);
            if (fresh && canQueueBooru(fresh)) download([fresh]);
          }}
          actions={(i) => {
            const p = viewerPost(i);
            if (!p) return null;
            const fresh = items.find((x) => same(x, p)) ?? p;
            if (fresh.downloaded) return null;
            if (fresh.queued) return <span className="badge">Queued</span>;
            return (
              canQueueBooru(fresh) && (
                <button onClick={() => download([fresh])} title="Download this post's original file (Enter)">
                  ⬇ Download
                </button>
              )
            );
          }}
        />
      )}
      {menu && (
        <BooruMenu
          at={menu}
          posts={menu.posts}
          label={label}
          onClose={() => setMenu(null)}
          onDownload={() => download(menu.posts)}
          onBlock={(on) => menu.posts.forEach((p) => block.mutate({ p, on }))}
          onDelete={(p) => void deleteCard(p)}
          onSelect={() => setSelected(new Set([...selected, ...menu.posts.map(keyOf)]))}
        />
      )}
    </>
  );
}

/** Right-click menu for booru cards (one post, or the selected ones). */
function BooruMenu({
  at,
  posts,
  label,
  onClose,
  onDownload,
  onBlock,
  onDelete,
  onSelect,
}: {
  at: { x: number; y: number };
  posts: BooruListed[];
  label: (k: BooruKey) => string;
  onClose: () => void;
  onDownload: () => void;
  onBlock: (on: boolean) => void;
  onDelete: (p: BooruListed) => void;
  onSelect: () => void;
}) {
  const navigate = useNavigate();
  useEffect(() => {
    const close = () => onClose();
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("click", close);
    window.addEventListener("blur", close);
    window.addEventListener("resize", close);
    window.addEventListener("keydown", onKey);
    document.addEventListener("scroll", close, true);
    return () => {
      window.removeEventListener("click", close);
      window.removeEventListener("blur", close);
      window.removeEventListener("resize", close);
      window.removeEventListener("keydown", onKey);
      document.removeEventListener("scroll", close, true);
    };
  }, [onClose]);
  const run = (f: () => void) => () => {
    onClose();
    f();
  };
  const one = posts.length === 1 ? posts[0] : null;
  const n = posts.filter(canQueueBooru).length;
  const allBlocked = posts.every((p) => p.blocked);
  return createPortal(
    <div
      className="context-menu"
      style={{ left: Math.min(at.x, window.innerWidth - 250), top: Math.min(at.y, window.innerHeight - 200) }}
      onClick={(e) => e.stopPropagation()}
      onContextMenu={(e) => e.preventDefault()}
    >
      <div className="context-title ellipsis">{one ? `${label(one.booru)} #${one.id}` : `${posts.length} posts`}</div>
      <button disabled={!n} onClick={run(onDownload)}>
        ⬇ Download{one ? "" : ` ${n}`}
        {one && !n ? (one.downloaded ? " (downloaded)" : one.queued ? " (queued)" : "") : ""}
      </button>
      {one && <button onClick={run(() => void openUrl(one.url))}>Open on {label(one.booru)} ↗</button>}
      {one?.sitePost && <button onClick={run(() => one.sitePost && navigate(sitePostPath(one.sitePost)))}>Open matching mirror post</button>}
      {one && <button onClick={run(() => void navigator.clipboard.writeText(one.url))}>Copy link</button>}
      {one && <button onClick={run(onSelect)}>Select</button>}
      <hr />
      {one?.libraryId != null && <button className="danger" onClick={run(() => onDelete(one))}>Delete and blacklist</button>}
      <button className={allBlocked ? undefined : "danger"} onClick={run(() => onBlock(!allBlocked))}>
        {allBlocked ? "Take off the blacklist" : "⛔ Blacklist (never download)"}
      </button>
    </div>,
    document.body,
  );
}
