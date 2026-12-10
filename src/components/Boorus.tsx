import { useEffect, useState } from "react";
import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  api,
  type BooruAccount,
  type BooruKey,
  type BooruListed,
  type BooruPost,
  type CreatorBooru,
  type Settings,
  type SiteId,
} from "../lib/api";
import { cached, kindFromName, remote } from "../lib/media";
import { notify } from "./Toasts";
import { Thumb } from "./Thumb";
import { InfiniteSentinel } from "./InfiniteSentinel";
import { MediaViewer, type ViewerItem } from "./MediaViewer";

/** The boorus StashDDL knows (src-tauri/data/boorus.json) and their names. */
export function useBoorus() {
  const q = useQuery({ queryKey: ["booruSites"], queryFn: api.booruSites, staleTime: Infinity });
  const sites = q.data ?? [];
  const label = (k: BooruKey) => sites.find((b) => b.key === k)?.label ?? k;
  return { sites, label };
}

const NO_ACCOUNT: BooruAccount = { enabled: false, user: "", apiKey: "" };

type Set = <K extends keyof Settings>(k: K, v: Settings[K]) => void;

/** Settings → Boorus. */
export function BoorusCard({ s, set }: { s: Settings; set: Set }) {
  const qc = useQueryClient();
  const b = s.boorus;
  const { sites, label } = useBoorus();
  const stats = useQuery({ queryKey: ["booruStats"], queryFn: api.booruStats, refetchInterval: 15_000 });
  const setB = (v: Partial<Settings["boorus"]>) => set("boorus", { ...b, ...v });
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
        <p className="muted small">
          Finds your downloaded images and videos on image boards by their MD5 hash, and keeps the booru posts' links and tags
          (shown on the post page). Hydrus is asked first: a file whose booru links Hydrus already has isn't looked up again.
          Each booru is asked one request at a time, slowly, and left alone for a while when it rate limits or refuses the
          account.
        </p>
        <label className="check">
          <input type="checkbox" checked={b.lookup} onChange={(e) => setB({ lookup: e.target.checked })} />
          Look up downloaded files in the background
        </label>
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
            title="Boorus get new posts all the time. StashDDL asks again on its own after 60 days."
          >
            Ask again about files not found
          </button>
        </div>
      </section>
      <section className="card">
        <h2>Boorus to ask</h2>
        <p className="muted small">
          An account is optional except on Gelbooru and Rule34.xxx, which answer only with one; with an account the others
          allow more requests. The API key is not your password: get it from the booru's account page.
        </p>
        <div className="booru-list">
          {sites.map((x) => {
            const a = { ...NO_ACCOUNT, ...b.sites[x.key] };
            const counts = st?.perBooru[x.key];
            const missing = x.needsAccount && a.enabled && (!a.user || !a.apiKey);
            return (
              <div key={x.key} className="booru-row">
                <label className="check">
                  <input type="checkbox" checked={a.enabled} onChange={(e) => setAcct(x.key, { enabled: e.target.checked })} />
                  {x.label}
                  <span className="muted small"> {x.host}</span>
                </label>
                {a.enabled && !x.noAccount && (
                  <div className="row gap wrap">
                    <input
                      placeholder={(x.userLabel ?? "User name") + (x.needsAccount ? "" : " (optional)")}
                      value={a.user}
                      onChange={(e) => setAcct(x.key, { user: e.target.value.trim() })}
                    />
                    <input
                      type="password"
                      placeholder={"API key" + (x.needsAccount ? "" : " (optional)")}
                      title={x.keyHelp ?? undefined}
                      value={a.apiKey}
                      onChange={(e) => setAcct(x.key, { apiKey: e.target.value.trim() })}
                    />
                  </div>
                )}
                <div className="small muted">
                  {missing && <span className="warn-text">Needs the user id and API key ({x.keyHelp}). </span>}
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

/** A tag's namespace for its colour. */
function tagKind(t: string) {
  const i = t.indexOf(":");
  return i > 0 ? t.slice(0, i) : "";
}

function BooruPostTags({ p }: { p: BooruPost }) {
  const [all, setAll] = useState(false);
  const named = p.tags.filter((t) => tagKind(t) && !t.startsWith("rating:"));
  const rest = p.tags.filter((t) => !tagKind(t) || t.startsWith("rating:"));
  const shown = all ? [...named, ...rest] : named;
  if (p.viaHydrus && p.tags.length === 0) return <span className="muted small">Link from Hydrus</span>;
  return (
    <div className="booru-tags">
      {shown.map((t) => (
        <span key={t} className={`booru-tag ns-${tagKind(t) || "none"}`}>
          {t}
        </span>
      ))}
      {rest.length > 0 && (
        <button className="link small" onClick={() => setAll(!all)}>
          {all ? "fewer" : `+${rest.length} tags`}
        </button>
      )}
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
        <button className="btn small" onClick={() => lookup.mutate()} disabled={lookup.isPending} title="Ask Hydrus, then the boorus that are on (Settings → Boorus)">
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
  none: "not found there",
  unchecked: "not looked for yet",
};

/** The creator on the boorus that are on: as kept, then looked for again
 * (once per visit, when due). */
export function useCreatorBoorus(service: string, creatorId: string, names: string[]) {
  const qc = useQueryClient();
  const key = ["creatorBoorus", service, creatorId];
  const q = useQuery({ queryKey: key, queryFn: () => api.creatorBoorus(service, creatorId) });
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
function BooruCircle({ host, label, active, title, onClick }: { host?: string; label: string; active: boolean; title: string; onClick?: () => void }) {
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
      {host && !failed ? (
        <img src={cached(`https://${host}/favicon.ico`)} alt="" draggable={false} onError={() => setFailed(true)} />
      ) : (
        <span>{label.slice(0, 1).toUpperCase()}</span>
      )}
    </button>
  );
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
  open: BooruKey | null;
  checking: boolean;
  onOpen: (k: BooruKey) => void;
}) {
  const { sites, label } = useBoorus();
  if (!rows.length) return null;
  return (
    <>
      <span className="sites-divider" aria-hidden="true" />
      {rows.map((r) => {
        const lit = open === r.booru;
        const count =
          r.source === "unchecked" ? (checking ? "…" : "") : r.search == null ? "–" : r.count == null ? "?" : shortCount(r.count);
        const title = `${label(r.booru)}${lit ? " (open)" : ""}: ${r.search ?? "not found"}${
          r.count != null ? ` · ${r.count.toLocaleString()} post${r.count === 1 ? "" : "s"}` : ""
        } (${FOUND_BY[r.source]})`;
        return (
          <span key={r.booru} className={`booru-slot${r.search ? "" : " missing"}`}>
            <BooruCircle
              host={sites.find((x) => x.key === r.booru)?.host}
              label={label(r.booru)}
              active={lit}
              title={title}
              onClick={lit ? undefined : () => onOpen(r.booru)}
            />
            <span className="booru-count">{count}</span>
          </span>
        );
      })}
    </>
  );
}

const fileName = (url: string) => decodeURIComponent(url.split(/[?#]/)[0].split("/").pop() ?? "");

/** The creator's posts on a booru, loaded from it page by page: in place of
 * the creator page's posts. */
export function BooruGallery({ service, creatorId, row, names }: { service: string; creatorId: string; row: CreatorBooru; names: string[] }) {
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
  const posts = useInfiniteQuery({
    queryKey: ["booruCreatorPosts", service, creatorId, row.booru, row.search],
    queryFn: ({ pageParam }) => api.booruCreatorPosts(service, creatorId, row.booru, pageParam),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next ?? undefined,
    enabled: !!row.search,
    staleTime: 300_000,
  });
  const seen = new Set<string>();
  const items: BooruListed[] = [];
  for (const p of posts.data?.pages.flatMap((pg) => pg.items) ?? [])
    if (!seen.has(p.id)) {
      seen.add(p.id);
      items.push(p);
    }
  // The viewer shows the posts that have a file the booru lets us see.
  const viewable = items.filter((p) => p.fileUrl);
  const viewerItems: ViewerItem[] = viewable.map((p) => ({
    src: remote(p.fileUrl!),
    name: `${name} ${p.id} - ${fileName(p.fileUrl!)}`,
    kind: kindFromName(fileName(p.fileUrl!)),
  }));
  const [viewing, setViewing] = useState<number | null>(null);
  const dirty = text.trim() !== (row.search ?? "");
  return (
    <>
      <div className="toolbar booru-toolbar">
        <form
          className="row gap"
          onSubmit={(e) => {
            e.preventDefault();
            setSearch.mutate(text.trim() || null);
          }}
        >
          <span className="search-wrap">
            <input
              className={`search${text ? " has-value" : ""}`}
              placeholder={`Tags on ${name} (usually the artist tag)…`}
              title={`What to search ${name} for to find this creator's posts: usually their artist tag (e.g. some_artist). Press Enter to save it for this creator.`}
              value={text}
              onChange={(e) => setText(e.target.value)}
            />
          </span>
          {dirty && (
            <button className="btn small" type="submit" disabled={setSearch.isPending}>
              Save
            </button>
          )}
        </form>
        <span className="muted small">
          {row.count != null && `${row.count.toLocaleString()} post${row.count === 1 ? "" : "s"} · `}
          {FOUND_BY[row.source]}
        </span>
        {row.source === "user" && (
          <button
            className="btn ghost small"
            onClick={() => setSearch.mutate(null)}
            title="Forget the search set by hand and look for the creator again"
          >
            Find automatically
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
      {posts.isError && <div className="error">{String(posts.error)}</div>}
      {posts.isLoading && (
        <div className="muted pad">
          <span className="spinner" /> Loading {name}…
        </div>
      )}
      <div className="grid posts">
        {items.map((p) => {
          const at = p.fileUrl ? viewable.indexOf(p) : -1;
          const video = p.fileUrl ? kindFromName(fileName(p.fileUrl)) === "video" : false;
          return (
            <div key={p.id} className={`post-card booru-card${p.downloaded ? " downloaded" : ""}`}>
              <button
                type="button"
                className="post-cover"
                title={at >= 0 ? p.tags.slice(0, 30).join(", ") : `${name} doesn't show this post's file without an account that may see it`}
                onClick={() => (at >= 0 ? setViewing(at) : openUrl(p.url))}
              >
                <Thumb url={p.previewUrl} fallback={<span className="thumb-fallback">?</span>} />
                <span className="booru-card-badges">
                  {p.downloaded && <span className="badge ok">✓ Downloaded</span>}
                  {video && <span className="badge">▶ Video</span>}
                  {at < 0 && <span className="badge">Hidden</span>}
                </span>
              </button>
              <div className="post-meta small row gap">
                <button className="link" onClick={() => openUrl(p.url)} title={`Open on ${name}`}>
                  #{p.id}
                </button>
                {p.width && p.height ? (
                  <span className="muted">
                    {p.width}×{p.height}
                  </span>
                ) : null}
              </div>
            </div>
          );
        })}
      </div>
      {row.search && !posts.isLoading && !posts.isError && items.length === 0 && <div className="muted pad">No posts.</div>}
      <InfiniteSentinel
        onVisible={() => posts.hasNextPage && !posts.isFetchingNextPage && posts.fetchNextPage()}
        disabled={!posts.hasNextPage}
        version={posts.data?.pages.length}
      />
      {posts.isFetchingNextPage && (
        <div className="muted pad">
          <span className="spinner" /> Loading more…
        </div>
      )}
      {viewing != null && viewerItems[viewing] && (
        <MediaViewer items={viewerItems} index={viewing} onIndex={setViewing} onClose={() => setViewing(null)} />
      )}
    </>
  );
}
