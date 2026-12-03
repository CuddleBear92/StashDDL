import { useState } from "react";
import { ask } from "../lib/ask";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, ref, type SiteId } from "../lib/api";
import { notify } from "./Toasts";

export function FollowButton({ site, service, creatorId }: { site: SiteId; service: string; creatorId: string }) {
  const r = ref(site, service, creatorId);
  const qc = useQueryClient();
  const [asking, setAsking] = useState(false);
  const [backfill, setBackfill] = useState(true);
  const followed = useQuery({ queryKey: ["followed", site, service, creatorId], queryFn: () => api.isSubscribed(r) });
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
    return (
      <button
        className="btn following"
        title="Click to unfollow"
        onClick={async () => await ask("Unfollow this creator? Files already downloaded are kept.") && unfollow.mutate()}
        disabled={unfollow.isPending}
      >
        <span className="when-idle">✓ Following</span>
        <span className="when-hover">Unfollow</span>
      </button>
    );
  }
  return (
    <div className="popover-anchor">
      <button className="btn primary" onClick={() => setAsking((a) => !a)}>
        + Follow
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
