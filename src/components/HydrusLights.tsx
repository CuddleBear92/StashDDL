import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "react-router-dom";
import { api, type HydrusState, type HydrusStatus } from "../lib/api";
import { useTauriEvent } from "../lib/events";

export const STATE_LABEL: Record<HydrusState, string> = {
  disabled: "Off",
  checking: "Connecting",
  online: "Online",
  busy: "Busy",
  offline: "Offline",
  unauthorized: "Needs access",
  error: "Error",
};

/** A coloured dot for a Hydrus client's state. */
export function HydrusDot({ state }: { state: HydrusState }) {
  return <span className={`hydrus-dot ${state}`} aria-label={STATE_LABEL[state]} />;
}

/** The Hydrus clients' status lights in the lower left of the window, one
 *  per client, with its name and latest message. Click: Hydrus settings. */
export function HydrusLights() {
  const qc = useQueryClient();
  const nav = useNavigate();
  const status = useQuery({ queryKey: ["hydrusStatus"], queryFn: api.hydrusStatus, refetchInterval: 60_000 });
  useTauriEvent<HydrusStatus[]>("hydrus-status", (list) => qc.setQueryData(["hydrusStatus"], list));
  const list = status.data ?? [];
  if (!list.length) return null;
  return (
    <div className="hydrus-lights">
      {list.map((c) => (
        <button
          key={c.id}
          className="hydrus-light"
          title={[
            `${c.name}: ${STATE_LABEL[c.state]}${c.message ? ` · ${c.message}` : ""}${c.latencyMs != null ? ` (${c.latencyMs} ms)` : ""}`,
            c.activity,
            c.synced || c.pending ? `${c.synced.toLocaleString()} files in Hydrus, ${c.pending.toLocaleString()} waiting` : "",
            c.foldersUnreachable ? `${c.foldersUnreachable} of ${c.folders} storage folders can't be reached` : "",
            "Click for Hydrus settings",
          ]
            .filter(Boolean)
            .join("\n")}
          onClick={() => nav("/settings#hydrus")}
        >
          <HydrusDot state={c.state} />
          <span className="name ellipsis">{c.name}</span>
          {c.state !== "online" ? (
            <span className="msg ellipsis">{c.state === "disabled" ? "off" : c.message}</span>
          ) : c.activity ? (
            <span className="msg ellipsis">{c.activity}</span>
          ) : (
            c.foldersUnreachable > 0 && <span className="msg ellipsis">storage not reachable</span>
          )}
        </button>
      ))}
    </div>
  );
}
