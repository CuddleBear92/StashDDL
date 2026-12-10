import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, type BooruAccount, type BooruKey, type BooruPost, type Settings, type SiteId } from "../lib/api";
import { notify } from "./Toasts";

export const BOORUS: { key: BooruKey; label: string; host: string; needsAccount?: boolean; userLabel: string; keyHelp: string }[] = [
  { key: "danbooru", label: "Danbooru", host: "danbooru.donmai.us", userLabel: "User name", keyHelp: "My Account → API Key" },
  { key: "safebooru", label: "Safebooru (Danbooru)", host: "safebooru.donmai.us", userLabel: "User name", keyHelp: "My Account → API Key" },
  {
    key: "gelbooru",
    label: "Gelbooru",
    host: "gelbooru.com",
    needsAccount: true,
    userLabel: "User id",
    keyHelp: "Account → Options → API Access Credentials",
  },
  {
    key: "rule34",
    label: "Rule34.xxx",
    host: "rule34.xxx",
    needsAccount: true,
    userLabel: "User id",
    keyHelp: "My Account → Options → API Access Credentials",
  },
  { key: "safebooruorg", label: "Safebooru.org", host: "safebooru.org", userLabel: "User id", keyHelp: "Options → API Access" },
  { key: "e621", label: "e621", host: "e621.net", userLabel: "User name", keyHelp: "Account → Manage API Access" },
  { key: "e926", label: "e926", host: "e926.net", userLabel: "User name", keyHelp: "Account → Manage API Access" },
  { key: "yandere", label: "Yande.re", host: "yande.re", userLabel: "User name", keyHelp: "not used" },
  { key: "konachan", label: "Konachan", host: "konachan.com", userLabel: "User name", keyHelp: "not used" },
];

export const BOORU_LABELS = Object.fromEntries(BOORUS.map((b) => [b.key, b.label])) as Record<BooruKey, string>;

const NO_ACCOUNT: BooruAccount = { enabled: false, user: "", apiKey: "" };

type Set = <K extends keyof Settings>(k: K, v: Settings[K]) => void;

/** Settings → Boorus. */
export function BoorusCard({ s, set }: { s: Settings; set: Set }) {
  const qc = useQueryClient();
  const b = s.boorus;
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
            {st.resting.length > 0 && ` · resting: ${st.resting.map((k) => BOORU_LABELS[k]).join(", ")}`}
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
          {BOORUS.map((x) => {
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
                {a.enabled && x.key !== "yandere" && x.key !== "konachan" && (
                  <div className="row gap wrap">
                    <input
                      placeholder={x.userLabel + (x.needsAccount ? "" : " (optional)")}
                      value={a.user}
                      onChange={(e) => setAcct(x.key, { user: e.target.value.trim() })}
                    />
                    <input
                      type="password"
                      placeholder={"API key" + (x.needsAccount ? "" : " (optional)")}
                      title={x.keyHelp}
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
                {BOORU_LABELS[p.booru]} #{p.id}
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
