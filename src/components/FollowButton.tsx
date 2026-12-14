import { useEffect, useState } from "react";
import { ask } from "../lib/ask";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, ref, type SiteId } from "../lib/api";
import { notify } from "./Toasts";

/**
 * Follow a creator. Not followed: "Follow". Followed: a pink check (it
 * spins in right after following), then how many of the creator's posts
 * with files are downloaded. Hovering offers to unfollow.
 */
export function FollowButton({ site, service, creatorId, merged, countReady }: {
  site: SiteId; service: string; creatorId: string; merged: boolean; countReady: boolean;
}) {
  const r = ref(site, service, creatorId);
  const qc = useQueryClient();
  const [asking, setAsking] = useState(false);
  const [backfill, setBackfill] = useState(true);
  const [justFollowed, setJustFollowed] = useState(false);
  const followed = useQuery({ queryKey: ["followed", site, service, creatorId], queryFn: () => api.isSubscribed(r) });
  const stats = useQuery({
    queryKey: ["creatorStats", site, service, creatorId, merged],
    queryFn: () => api.creatorStats(r, merged),
    enabled: !!followed.data && countReady,
    refetchInterval: 15_000,
  });
  useEffect(() => {
    if (!justFollowed) return;
    const t = setTimeout(() => setJustFollowed(false), 1400);
    return () => clearTimeout(t);
  }, [justFollowed]);
  const done = (now: boolean) => {
    // Flip the button right away, then refresh anything listing follows.
    qc.setQueryData(["followed", site, service, creatorId], now);
    qc.invalidateQueries({ queryKey: ["followed", site, service, creatorId] });
    qc.invalidateQueries({ queryKey: ["subscriptions"] });
  };
  const follow = useMutation({
    mutationFn: () => api.subscribe(r, backfill),
    onSuccess: () => {
      setAsking(false);
      setJustFollowed(true);
      notify(backfill ? "Following. Existing posts are being queued." : "Following. New posts will download.");
      done(true);
    },
    onError: (e) => notify(String(e), "err"),
  });
  const unfollow = useMutation({
    mutationFn: () => api.unsubscribe(r),
    onSuccess: () => {
      notify("Unfollowed");
      done(false);
    },
    onError: (e) => notify(String(e), "err"),
  });

  if (followed.data) {
    const s = countReady ? stats.data : undefined;
    const total = s ? s.postsWithFiles : 0;
    const showStats = !justFollowed && s && total > 0;
    const complete = !!s && total > 0 && s.completePosts >= total;
    return (
      <button
        className={`follow-badge following${justFollowed ? " just" : ""}${complete ? " complete" : ""}`}
        title={
          s && total > 0
            ? `Following. Downloaded posts: ${s.completePosts.toLocaleString()} of ${total.toLocaleString()} posts with files ${merged ? "across linked mirrors" : "on this mirror"}${
                s.partialPosts ? ` (${s.partialPosts.toLocaleString()} partly)` : ""
              }. Click to unfollow.`
            : "Following. Click to unfollow."
        }
        onClick={async () => (await ask("Unfollow this creator? Files already downloaded are kept.")) && unfollow.mutate()}
        disabled={unfollow.isPending}
      >
        <span className="when-idle">
          <span className="follow-check" aria-hidden>
            ✓
          </span>
          {showStats ? (
            <span className="follow-count">
              {s.completePosts.toLocaleString()}/{total.toLocaleString()}
            </span>
          ) : (
            <span className="follow-count">{justFollowed ? "" : "Following"}</span>
          )}
        </span>
        <span className="when-hover">Unfollow</span>
      </button>
    );
  }
  return (
    <div className="popover-anchor">
      <button className="follow-badge" onClick={() => setAsking((a) => !a)} disabled={followed.isLoading}>
        Follow
      </button>
      {asking && (
        <div className="popover">
          <p>Follow this creator and download new posts automatically.</p>
          <label className="check">
            <input type="checkbox" checked={backfill} onChange={(e) => setBackfill(e.target.checked)} />
            Also download all existing posts
          </label>
          <div className="row gap">
            <button className="btn primary" onClick={() => follow.mutate()} disabled={follow.isPending}>
              Follow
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
