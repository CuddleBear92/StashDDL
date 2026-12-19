import { useMutation, useMutationState, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, type NetworkPrefs } from "../lib/api";
import { notify } from "./Toasts";

const stateKey = ["networkPause"];
const mutationKey = ["setNetworkPause"];

export function useNetworkPause() {
  const queryClient = useQueryClient();
  const state = useQuery({ queryKey: stateKey, queryFn: api.networkStatus, staleTime: Infinity }).data;
  const mutation = useMutation({
    mutationKey,
    mutationFn: api.setNetworkStatus,
    onSuccess: (prefs) => queryClient.setQueryData(stateKey, prefs),
    onError: (e) => {
      notify(String(e), "err");
      void queryClient.invalidateQueries({ queryKey: stateKey });
    },
  });
  const changes = useMutationState({
    filters: { mutationKey, status: "pending", exact: true },
    select: (m) => m.state.variables as Partial<NetworkPrefs> | undefined,
  });
  return { state, set: mutation.mutate, busy: changes.length > 0, pausing: changes.some((c) => c?.paused === true) };
}

export function NetworkPause({ compact = false }: { compact?: boolean }) {
  const { state, set, busy, pausing } = useNetworkPause();
  if (!state) return null;
  const label = pausing ? "Pausing…" : state.paused ? "Network paused" : "Network on";
  const action = state.paused ? "Resume network traffic" : "Pause network traffic";
  return (
    <button
      type="button"
      className={`login-ring network-pause${compact ? " compact" : ""}`}
      aria-label={action}
      title={state.paused && state.allowLocalHydrus ? `${action} (local Hydrus is allowed)` : action}
      disabled={busy}
      onClick={() => set({ paused: !state.paused })}
    >
      <svg
        aria-hidden="true"
        className={state.paused || pausing ? "network-pause-symbol paused" : "network-pause-symbol"}
        width={compact ? 16 : 28}
        height={compact ? 16 : 28}
        viewBox="0 0 24 24"
      >
        <circle cx="12" cy="12" r="10.5" fill="none" stroke="currentColor" strokeWidth="1.5" />
        {state.paused ? <path d="M10 7.5l6 4.5-6 4.5z" fill="currentColor" />
          : <path d="M10 8v8m4-8v8" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" />}
      </svg>
      <span>{label}</span>
    </button>
  );
}

export function NetworkPauseNotice() {
  const { state, set, busy, pausing } = useNetworkPause();
  if (!state?.paused && !pausing) return null;
  return (
    <div className="network-pause-notice row gap wrap" role="status">
      <b>{pausing ? "Pausing network…" : "Network paused"}</b>
      <span className="muted small">
        Downloads and background network jobs are on hold.
        {state?.allowLocalHydrus ? " Local Hydrus is allowed." : ""}
      </span>
      {!pausing && <button className="btn small" disabled={busy} onClick={() => set({ paused: false })}>Resume network</button>}
    </div>
  );
}

export function ResumeNetworkToastAction() {
  const { state, set, busy, pausing } = useNetworkPause();
  return state?.paused && !pausing
    ? <button type="button" className="btn small" disabled={busy} onClick={() => set({ paused: false })}>Resume network</button>
    : null;
}

export function LocalHydrusWhilePaused() {
  const { state, set, busy } = useNetworkPause();
  if (!state) return null;
  return (
    <label className="check" title="Allows only the Hydrus API on this computer, not on the LAN.">
      <input type="checkbox" checked={state.allowLocalHydrus} disabled={busy}
        onChange={(e) => set({ allowLocalHydrus: e.target.checked })} />
      Allow local Hydrus while network is paused
    </label>
  );
}
