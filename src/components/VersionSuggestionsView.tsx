import { appCreatorPath, appPostPath } from "../lib/nav";
import { Link } from "react-router-dom";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, ref, type AccountSuggestion, type GifSuggestion, type VersionSuggestion } from "../lib/api";
import { usePersistent } from "../lib/usePersistent";
import { useTauriEvent } from "../lib/events";
import { formatRelative } from "../lib/media";
import { SITE_LABELS } from "../lib/site";
import { Thumb } from "./Thumb";
import { notify } from "./Toasts";
import { refreshVersions } from "./VersionsPanel";

const sourceLabel: Record<VersionSuggestion["source"], string> = {
  reused: "the rule you use for another creator",
  detected: "found in their titles",
  preset: "a common pattern",
};

/** Hook for the suggestions list (also used for the tab's count). */
export function useVersionSuggestions() {
  const qc = useQueryClient();
  useTauriEvent("version-suggestions-changed", () => qc.invalidateQueries({ queryKey: ["versionSuggestions"] }));
  return useQuery({ queryKey: ["versionSuggestions"], queryFn: api.versionSuggestions, staleTime: 60_000 });
}

/** Hook for the "Hide preview GIFs" suggestions. */
export function useGifSuggestions() {
  const qc = useQueryClient();
  useTauriEvent("version-suggestions-changed", () => qc.invalidateQueries({ queryKey: ["gifSuggestions"] }));
  return useQuery({ queryKey: ["gifSuggestions"], queryFn: api.gifSuggestions, staleTime: 60_000 });
}

/** All open suggestions (rules and preview GIFs), for the tab and menu counts. */
export function useSuggestionCount(): number {
  return (
    (useVersionSuggestions().data?.length ?? 0) + (useGifSuggestions().data?.length ?? 0) + (useAccountSuggestions().data?.length ?? 0) + (useLockedLinkPosts().data?.length ?? 0)
  );
}

/** Last explicit password failures, based on the existing listing cache. */
function useLockedLinkPosts() {
  const qc = useQueryClient();
  useTauriEvent("locked-link-posts-changed", () => qc.invalidateQueries({ queryKey: ["lockedLinkPosts"] }));
  return useQuery({ queryKey: ["lockedLinkPosts"], queryFn: api.lockedLinkPosts, staleTime: 60_000 });
}

/** Possible other accounts of the followed creators. */
export function useAccountSuggestions() {
  return useQuery({ queryKey: ["accountSuggestions"], queryFn: api.accountSuggestions, staleTime: 600_000 });
}

/**
 * My creators → Suggestions: each kind in its own group that folds away
 * (remembered), so one can be dealt with at a time.
 */
export function SuggestionsView({ q }: { q: string }) {
  const [open, setOpen] = usePersistent<Record<string, boolean>>("suggestionGroups", { rules: true, linked: true, name: false });
  const rules = (useVersionSuggestions().data?.length ?? 0) + (useGifSuggestions().data?.length ?? 0);
  const accounts = useAccountSuggestions();
  const passwordPosts = useLockedLinkPosts();
  const needle = q.trim().toLowerCase();
  const match = (s: AccountSuggestion) => !needle || s.name.toLowerCase().includes(needle) || s.other.name.toLowerCase().includes(needle);
  const locked = (passwordPosts.data ?? []).filter((p) => !needle || `${p.title} ${p.creatorName} ${p.host} ${p.postId}`.toLowerCase().includes(needle));
  const linked = (accounts.data ?? []).filter((s) => s.kind === "linked" && match(s));
  const named = (accounts.data ?? []).filter((s) => s.kind === "name" && match(s));
  const group = (key: string, title: string, count: number, body: React.ReactNode) => (
    <details
      className="suggestion-group"
      open={open[key] ?? false}
      onToggle={(e) => {
        const now = (e.currentTarget as HTMLDetailsElement).open;
        if (now !== (open[key] ?? false)) setOpen({ ...open, [key]: now });
      }}
    >
      <summary>
        <h3>{title}</h3>
        <span className="muted">({count})</span>
      </summary>
      {open[key] && body}
    </details>
  );
  return (
    <div className="suggestions">
      {group("rules", "Filter rules", rules, <VersionSuggestionsView q={q} />)}
      {group("locked", "Unresolved password-protected links", locked.length,
        <div className="stack pad">
          <p className="small muted">Previously checked posts with a confirmed password problem. Open a post to review or refresh its links; resolved links disappear automatically. Ordinary network failures are not included.</p>
          {passwordPosts.isLoading ? <span className="muted">Loading…</span> : passwordPosts.isError ? <span className="muted">Could not load password issues.</span> : !locked.length ? <span className="muted">No unresolved password links{needle ? " match" : ""}.</span> : locked.map((p) =>
            <div className="row gap wrap" key={`${p.site}:${p.service}:${p.creatorId}:${p.postId}:${p.host}:${p.reason}`}>
              <Link to={appPostPath(p.site, p.service, p.creatorId, p.postId)}>{p.title || p.postId}</Link>
              <span className="muted small">{p.creatorName} · {SITE_LABELS[p.site]}</span>
              <span className="small">{p.host}: {p.reason}</span>
            </div>
          )}
        </div>
      )}
      {group(
        "linked",
        "Linked accounts",
        linked.length,
        <AccountSuggestionList
          list={linked}
          canRead
          loading={accounts.isLoading}
          intro="Other accounts of creators you follow (another platform: SubscribeStar, Gumroad, Fanbox…), as Kemono, Coomer and Pawchive list them. Read for followed creators in the background, about once a month each."
        />,
      )}
      {group(
        "name",
        "Possibly the same creator",
        named.length,
        <AccountSuggestionList
          list={named}
          loading={accounts.isLoading}
          intro="Creators with the same handle as one you follow, on another platform or under another ID. A guess: open them to check."
        />,
      )}
    </div>
  );
}

function AccountSuggestionList({ list, loading, intro, canRead }: { list: AccountSuggestion[]; loading: boolean; intro: string; canRead?: boolean }) {
  const qc = useQueryClient();
  const check = useMutation({
    mutationFn: api.checkFollowedLinks,
    onSuccess: (n) => notify(n ? `Read the linked accounts of ${n} creator${n === 1 ? "" : "s"}` : "All followed creators were read lately"),
    onError: (e) => notify(String(e), "err"),
    onSettled: () => qc.invalidateQueries({ queryKey: ["accountSuggestions"] }),
  });
  const dismiss = useMutation({
    mutationFn: (s: AccountSuggestion) => api.dismissSuggestion(s.key),
    onSettled: () => qc.invalidateQueries({ queryKey: ["accountSuggestions"] }),
  });
  // Approving links the accounts: one creator in My creators (followed
  // together when that setting is on).
  const refresh = () => {
    qc.invalidateQueries({ queryKey: ["accountSuggestions"] });
    qc.invalidateQueries({ queryKey: ["subscriptions"] });
    qc.invalidateQueries({ queryKey: ["followed"] });
  };
  const approve = useMutation({
    mutationFn: async (list: AccountSuggestion[]) => {
      let done = 0;
      for (const s of list) {
        await api.approveAccountSuggestion(s);
        done++;
      }
      return done;
    },
    onSuccess: (n, list) =>
      notify(n === 1 ? `Linked ${list[0].other.name} (${list[0].other.service}) to ${list[0].name}` : `Linked ${n} accounts`),
    onError: (e) => notify(String(e), "err"),
    onSettled: refresh,
  });
  return (
    <>
      <div className="row gap wrap between">
        <span className="muted small">{intro}</span>
        <span className="row gap">
          {list.length > 1 && (
            <button className="btn primary" disabled={approve.isPending} onClick={() => approve.mutate(list)} title="Link every one listed here">
              Approve all ({list.length})
            </button>
          )}
          {canRead && (
            <button className="btn" disabled={check.isPending} onClick={() => check.mutate()}>
              {check.isPending ? "Reading…" : "Read my creators' links now"}
            </button>
          )}
        </span>
      </div>
      {loading && (
        <div className="muted pad">
          <span className="spinner" /> Loading…
        </div>
      )}
      {!loading && list.length === 0 && <div className="empty">Nothing here right now.</div>}
      {list.map((s) => {
        const own = appCreatorPath(s.site, s.service, s.creatorId);
        const other = s.other.site ? appCreatorPath(s.other.site, s.other.service, s.other.id) : null;
        return (
          <div key={s.key} className="card suggestion-card">
            <Link to={own} className="row gap follow-name">
              <span className="ellipsis">
                {s.name}
                <div className="muted small">
                  {s.service} · {SITE_LABELS[s.site]}
                </div>
              </span>
            </Link>
            <div className="suggestion-body">
              <div>
                {s.kind === "linked" ? "Also on " : "Same handle on "}
                <span className={`service svc-${s.other.service}`}>{s.other.service}</span>{" "}
                {other ? <Link to={other}>{s.other.name}</Link> : <b>{s.other.name}</b>}
                <span className="muted small">
                  {" "}
                  ({s.other.id}
                  {s.otherPostCount != null ? ` · ${s.otherPostCount} posts` : ""}
                  {s.other.site ? ` · on ${SITE_LABELS[s.other.site]}` : " · no enabled site has this platform"}
                  {s.other.source ? ` · listed on ${s.other.source}` : ""})
                </span>
              </div>
            </div>
            <div className="suggestion-actions">
              <button
                className="btn small primary"
                disabled={approve.isPending}
                title="Link this account to the creator: they show as one creator, and it's followed with them when following linked accounts together is on (Settings)"
                onClick={() => approve.mutate([s])}
              >
                Approve
              </button>
              {other && (
                <Link className="btn small" to={other}>
                  Open…
                </Link>
              )}
              <button className="btn ghost small" title="Don't suggest this again" onClick={() => dismiss.mutate(s)}>
                Dismiss
              </button>
            </div>
          </div>
        );
      })}
    </>
  );
}

/**
 * Filter suggestions for My Creator: rules that would skip lower versions
 * of posts (tiers, qualities), found among the stored posts of every
 * followed or downloaded creator. Nothing changes until approved.
 */
export function VersionSuggestionsView({ q }: { q: string }) {
  const qc = useQueryClient();
  const list = useVersionSuggestions();
  const check = useMutation({
    mutationFn: api.checkVersionSuggestions,
    onSuccess: (r) =>
      notify(
        `Looked at ${r.checked} creator${r.checked === 1 ? "" : "s"}: ${r.found === 0 ? "nothing new to suggest" : `${r.found} suggestion${r.found === 1 ? "" : "s"}`}`,
      ),
    onError: (e) => notify(String(e), "err"),
    onSettled: () => refreshVersions(qc),
  });
  const approve = useMutation({
    mutationFn: async (list: VersionSuggestion[]) => {
      let files = 0;
      for (const s of list) files += (await api.setVersionRule(ref(s.site, s.service, s.creatorId), s.rule)).files;
      return { n: list.length, files };
    },
    onSuccess: ({ n, files }) =>
      notify(
        `Approved ${n} rule${n === 1 ? "" : "s"}${files ? `; ${files} queued lower-version download${files === 1 ? "" : "s"} removed` : ""}`,
      ),
    onError: (e) => notify(String(e), "err"),
    onSettled: () => refreshVersions(qc),
  });
  const dismiss = useMutation({
    mutationFn: (s: VersionSuggestion) => api.dismissVersionSuggestion(ref(s.site, s.service, s.creatorId)),
    onSettled: () => refreshVersions(qc),
  });
  const gifs = useGifSuggestions();
  const approveGifs = useMutation({
    mutationFn: async (list: GifSuggestion[]) => {
      for (const s of list) await api.approveGifSuggestion(ref(s.site, s.service, s.creatorId));
      return list.length;
    },
    onSuccess: (n) => notify(`Preview GIFs hidden for ${n} creator${n === 1 ? "" : "s"}`),
    onError: (e) => notify(String(e), "err"),
    onSettled: () => {
      refreshVersions(qc);
      qc.invalidateQueries({ queryKey: ["gifSuggestions"] });
      qc.invalidateQueries({ queryKey: ["creatorPrefs"] });
    },
  });
  const dismissGif = useMutation({
    mutationFn: (s: GifSuggestion) => api.dismissGifSuggestion(ref(s.site, s.service, s.creatorId)),
    onSettled: () => qc.invalidateQueries({ queryKey: ["gifSuggestions"] }),
  });
  const needle = q.trim().toLowerCase();
  const rows = (list.data ?? []).filter((s) => !needle || s.name.toLowerCase().includes(needle));
  const gifRows = (gifs.data ?? []).filter((s) => !needle || s.name.toLowerCase().includes(needle));

  return (
    <div className="suggestions">
      <div className="row gap wrap between">
        <span className="muted small">
          Creators who post the same thing in several versions (per tier or quality). Approving saves a rule so only the
          best version is downloaded; a lower one still is when the better one fails. Worked out from posts already stored,
          so nothing is fetched; checked in the background every few hours.
        </span>
        <div className="row gap">
          {rows.length > 1 && (
            <button className="btn" disabled={approve.isPending} onClick={() => approve.mutate(rows)}>
              Approve all {rows.length}
            </button>
          )}
          <button className="btn" disabled={check.isPending} onClick={() => check.mutate()}>
            {check.isPending ? "Checking…" : "Check my creators now"}
          </button>
        </div>
      </div>
      {list.isLoading && (
        <div className="muted pad">
          <span className="spinner" /> Loading suggestions…
        </div>
      )}
      {list.data && gifs.data && rows.length === 0 && gifRows.length === 0 && (
        <div className="empty">No suggestions{needle ? " match" : " right now"}.</div>
      )}
      {rows.map((s) => {
        const link = appCreatorPath(s.site, s.service, s.creatorId);
        return (
          <div key={`${s.site}:${s.service}:${s.creatorId}`} className="card suggestion-card">
            <Link to={link} className="row gap follow-name">
              <Thumb url={s.avatarUrl} className="avatar small" fallback={s.name[0]} />
              <span className="ellipsis">
                {s.name}
                <div className="muted small">
                  {s.service} · {SITE_LABELS[s.site]} · checked {formatRelative(s.checkedAt)}
                </div>
              </span>
            </Link>
            <div className="suggestion-body">
              <div>
                <b>Only download the best version:</b>{" "}
                {s.rule.markers.map((m, i) => (
                  <span key={i}>
                    {i > 0 && <span className="muted"> {s.rule.joined?.[i] ? "=" : "›"} </span>}
                    <span className="chip on version-chip">{m || "no marker"}</span>
                  </span>
                ))}
                <span className="muted small"> ({sourceLabel[s.source]})</span>
              </div>
              <div className="muted small">
                Skips {s.skips} lower version{s.skips === 1 ? "" : "s"} in {s.groups} post{s.groups === 1 ? "" : "s"} with several
                versions, e.g.:
              </div>
              {s.examples.slice(0, 2).map((ex, i) => (
                <div key={i} className="suggestion-example small">
                  {ex.titles.map(([t, r], j) => (
                    <span key={j} className={r === ex.titles[0][1] ? "ok-text" : "muted strike"}>
                      {j > 0 && " · "}
                      {t}
                    </span>
                  ))}
                </div>
              ))}
            </div>
            <div className="suggestion-actions">
              <button className="btn primary small" disabled={approve.isPending} onClick={() => approve.mutate([s])}>
                Approve
              </button>
              <Link className="btn small" to={`${link}?versions=1`}>
                Review…
              </Link>
              <button className="btn ghost small" title="Don't suggest this again" onClick={() => dismiss.mutate(s)}>
                Dismiss
              </button>
            </div>
          </div>
        );
      })}
      {(list.data?.length ?? 0) > 0 && (
        <div className="muted small">A rule can be changed later on the creator's page, under Rules ▾ → Lower versions.</div>
      )}
      {gifRows.length > 0 && (
        <>
          <div className="row gap wrap between">
            <h3 className="suggestion-head">Hide preview GIFs</h3>
            {gifRows.length > 1 && (
              <button className="btn" disabled={approveGifs.isPending} onClick={() => approveGifs.mutate(gifRows)}>
                Approve all {gifRows.length}
              </button>
            )}
          </div>
          <span className="muted small">
            Creators who post a GIF next to a video, usually a short preview of it. Approving skips those GIFs for the creator
            (GIFs on file hosts like MEGA are still downloaded).
          </span>
          {gifRows.map((s) => {
            const link = appCreatorPath(s.site, s.service, s.creatorId);
            return (
              <div key={`gif:${s.site}:${s.service}:${s.creatorId}`} className="card suggestion-card">
                <Link to={link} className="row gap follow-name">
                  <Thumb url={s.avatarUrl} className="avatar small" fallback={s.name[0]} />
                  <span className="ellipsis">
                    {s.name}
                    <div className="muted small">
                      {s.service} · {SITE_LABELS[s.site]}
                    </div>
                  </span>
                </Link>
                <div className="suggestion-body">
                  <div>
                    <b>Hide preview GIFs:</b> skips {s.gifs} GIF{s.gifs === 1 ? "" : "s"} in {s.posts} post{s.posts === 1 ? "" : "s"}{" "}
                    that also have a video, e.g.:
                  </div>
                  {s.examples.slice(0, 2).map((t, i) => (
                    <div key={i} className="suggestion-example small muted">
                      {t || "(untitled)"}
                    </div>
                  ))}
                </div>
                <div className="suggestion-actions">
                  <button className="btn primary small" disabled={approveGifs.isPending} onClick={() => approveGifs.mutate([s])}>
                    Approve
                  </button>
                  <Link className="btn small" to={link}>
                    Review…
                  </Link>
                  <button className="btn ghost small" title="Don't suggest this again" onClick={() => dismissGif.mutate(s)}>
                    Dismiss
                  </button>
                </div>
              </div>
            );
          })}
          <div className="muted small">Change it later on the creator's page, under Rules ▾ → File rules.</div>
        </>
      )}
    </div>
  );
}
