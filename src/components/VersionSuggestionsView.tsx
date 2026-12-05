import { Link } from "react-router-dom";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, ref, type VersionSuggestion } from "../lib/api";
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

/**
 * Suggested actions for My creators: rules that would skip lower versions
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
  const needle = q.trim().toLowerCase();
  const rows = (list.data ?? []).filter((s) => !needle || s.name.toLowerCase().includes(needle));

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
      {list.data && rows.length === 0 && <div className="empty">No suggestions{needle ? " match" : " right now"}.</div>}
      {rows.map((s) => {
        const link = `/c/${s.site}/${s.service}/${encodeURIComponent(s.creatorId)}`;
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
        <div className="muted small">A rule can be changed later on the creator's page, under Skip ▾ → Lower versions.</div>
      )}
    </div>
  );
}
