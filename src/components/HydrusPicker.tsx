import { useEffect, useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { api, ref, type HydrusClient, type SiteId } from "../lib/api";
import { notify } from "./Toasts";

/** Client names for ids, or "nowhere". */
export function clientNames(clients: HydrusClient[], ids: string[]): string {
  const names = ids.map((id) => clients.find((c) => c.id === id)?.name).filter(Boolean);
  return names.length ? names.join(" + ") : "not sent";
}

/**
 * "Hydrus: Home ▾": which Hydrus clients something's files go to. Either
 * inherited (from the creator, the site or the default client) or its own
 * pick of one or more clients, or none.
 */
export function HydrusPicker({
  clients,
  value,
  inherited,
  inheritLabel,
  onChange,
  align = "right",
  className = "btn ghost",
}: {
  clients: HydrusClient[];
  /** Its own pick; null when inherited. */
  value: string[] | null;
  /** What it gets when it has no pick of its own. */
  inherited: string[];
  /** Where that comes from, e.g. "the creator", "the default client". */
  inheritLabel: string;
  onChange: (v: string[] | null) => void;
  align?: "left" | "right";
  className?: string;
}) {
  const [open, setOpen] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    const away = (e: MouseEvent) => !box.current?.contains(e.target as Node) && setOpen(false);
    const esc = (e: KeyboardEvent) => e.key === "Escape" && setOpen(false);
    document.addEventListener("mousedown", away);
    document.addEventListener("keydown", esc);
    return () => {
      document.removeEventListener("mousedown", away);
      document.removeEventListener("keydown", esc);
    };
  }, [open]);
  const shown = value ?? inherited;
  const toggle = (id: string, on: boolean) => {
    const cur = value ?? inherited;
    const next = on ? [...cur.filter((x) => x !== id), id] : cur.filter((x) => x !== id);
    // Keep settings order.
    onChange(clients.map((c) => c.id).filter((x) => next.includes(x)));
  };
  return (
    <div className="popover-anchor" ref={box}>
      <button
        className={`${className}${value ? " active-filter" : ""}`}
        title={open ? undefined : value ? "Its own Hydrus clients" : `Hydrus clients from ${inheritLabel}`}
        onClick={() => setOpen((o) => !o)}
      >
        Hydrus: {clientNames(clients, shown)}
        {value ? "" : " ·"} {value ? "" : <span className="muted">{inheritLabel}</span>} ▾
      </button>
      {open && (
        <div className={`popover hydrus-picker${align === "left" ? " left" : ""}`}>
          <label className="check">
            <input type="radio" checked={value === null} onChange={() => onChange(null)} />
            <span>
              Same as {inheritLabel}
              <span className="muted small block">{clientNames(clients, inherited)}</span>
            </span>
          </label>
          <hr />
          {clients.map((c) => (
            <label key={c.id} className="check">
              <input type="checkbox" checked={!!value && value.includes(c.id)} onChange={(e) => toggle(c.id, e.target.checked)} />
              <span>
                {c.name}
                {!c.enabled && <span className="muted small"> (off)</span>}
              </span>
            </label>
          ))}
          <label className="check">
            <input type="radio" checked={!!value && value.length === 0} onChange={() => onChange([])} />
            <span>Don't send to Hydrus</span>
          </label>
        </div>
      )}
    </div>
  );
}

/** The post page's picker: the post's own clients over its creator's. */
export function PostHydrusPicker({ site, service, creatorId, postId }: { site: SiteId; service: string; creatorId: string; postId: string }) {
  const qc = useQueryClient();
  const settings = useQuery({ queryKey: ["settings"], queryFn: api.settings });
  const picks = useQuery({ queryKey: ["hydrusPicks"], queryFn: api.hydrusPicks });
  const h = settings.data?.hydrus;
  if (!h || !h.clients.length || !picks.data) return null;
  const own = picks.data.find((p) => p.service === service && p.postId === postId)?.clients ?? null;
  const creator = picks.data.find((p) => p.site === site && p.service === service && p.creatorId === creatorId && !p.postId);
  const siteDefault = h.siteClients[site];
  const inherited = creator?.clients ?? siteDefault ?? (h.alwaysPush && h.defaultClient ? [h.defaultClient] : []);
  const from = creator ? "the creator" : siteDefault ? "the site default" : "the default client";
  return (
    <HydrusPicker
      clients={h.clients}
      value={own}
      inherited={inherited}
      inheritLabel={from}
      onChange={(v) =>
        api
          .hydrusSetPostClients(ref(site, service, creatorId), postId, v)
          .then(() => {
            qc.invalidateQueries({ queryKey: ["hydrusPicks"] });
            qc.invalidateQueries({ queryKey: ["hydrusOverview"] });
          })
          .catch((e) => notify(String(e), "err"))
      }
    />
  );
}

/** The creator page's picker: the creator's own clients (on every linked site). */
export function CreatorHydrusPicker({ site, service, creatorId }: { site: SiteId; service: string; creatorId: string }) {
  const qc = useQueryClient();
  const settings = useQuery({ queryKey: ["settings"], queryFn: api.settings });
  const picks = useQuery({ queryKey: ["hydrusPicks"], queryFn: api.hydrusPicks });
  const h = settings.data?.hydrus;
  if (!h || !h.clients.length || !picks.data) return null;
  const own = picks.data.find((p) => p.site === site && p.service === service && p.creatorId === creatorId && !p.postId)?.clients ?? null;
  const siteDefault = h.siteClients[site];
  const inherited = siteDefault ?? (h.alwaysPush && h.defaultClient ? [h.defaultClient] : []);
  return (
    <HydrusPicker
      clients={h.clients}
      value={own}
      inherited={inherited}
      inheritLabel={siteDefault ? "the site default" : "the default client"}
      onChange={(v) =>
        api
          .hydrusSetCreatorClients(ref(site, service, creatorId), v)
          .then(() => {
            qc.invalidateQueries({ queryKey: ["hydrusPicks"] });
            qc.invalidateQueries({ queryKey: ["hydrusOverview"] });
          })
          .catch((e) => notify(String(e), "err"))
      }
    />
  );
}
