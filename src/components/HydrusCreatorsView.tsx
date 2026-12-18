import { appCreatorPath } from "../lib/nav";
import { useMemo, useState } from "react";
import { Link } from "react-router-dom";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, ref, type ClientCounts, type CreatorHydrus, type ManagedCreator, type Settings, type TargetSource } from "../lib/api";
import { useTauriEvent } from "../lib/events";
import { SITE_LABELS } from "../lib/site";
import { Thumb } from "./Thumb";
import { SourceIcon } from "./SourceIcon";
import { HydrusPicker, clientNames } from "./HydrusPicker";
import { notify } from "./Toasts";

const SOURCE_LABEL: Record<TargetSource, string> = {
  post: "the post",
  creator: "own pick",
  site: "the site default",
  default: "the default client",
  none: "not sent",
};

interface RowData {
  c: ManagedCreator;
  key: string;
  /** Its own pick (saved on every linked site), or null. */
  own: string[] | null;
  /** What it gets without a pick: the row's site default, else the default client. */
  inherited: string[];
  inheritFrom: string;
  /** Where its files go now. */
  clients: string[];
  counts: ClientCounts[];
  postPicks: number;
}

/** My creators → Hydrus: where each creator's files go, and how far along each client is. */
export function HydrusCreatorsView({ all, q, settings }: { all: ManagedCreator[]; q: string; settings: Settings }) {
  const qc = useQueryClient();
  const h = settings.hydrus;
  const clients = h.clients;
  const overview = useQuery({ queryKey: ["hydrusOverview"], queryFn: api.hydrusCreatorOverview, refetchInterval: 30_000 });
  useTauriEvent("downloads-changed", () => qc.invalidateQueries({ queryKey: ["hydrusOverview"] }));
  const [clientFilter, setClientFilter] = useState("");
  const [ownOnly, setOwnOnly] = useState(false);
  const [waitingOnly, setWaitingOnly] = useState(false);
  const [selected, setSelected] = useState<Set<string>>(new Set());

  const rows: RowData[] = useMemo(() => {
    const byKey = new Map<string, CreatorHydrus>();
    for (const o of overview.data ?? []) byKey.set(`${o.site}:${o.service}:${o.creatorId}`, o);
    const needle = q.trim().toLowerCase();
    return all
      .filter((c) => !needle || c.name.toLowerCase().includes(needle) || c.sites.some((m) => m.creatorId.toLowerCase() === needle))
      .map((c) => {
        const entries = c.sites
          .map((m) => byKey.get(`${m.site}:${c.service}:${m.creatorId}`))
          .filter((x): x is CreatorHydrus => !!x);
        const ownEntry = entries.find((e) => e.source === "creator");
        const siteDefault = h.siteClients[c.site];
        const inherited = siteDefault ?? (h.alwaysPush && h.defaultClient ? [h.defaultClient] : []);
        const inheritFrom = siteDefault ? `the ${SITE_LABELS[c.site]} default` : "the default client";
        const own = ownEntry ? ownEntry.clients : null;
        // Counts over every site's copy of the creator, per client.
        const sum = new Map<string, ClientCounts>();
        for (const e of entries)
          for (const x of e.counts) {
            const cur = sum.get(x.clientId) ?? { clientId: x.clientId, sent: 0, waiting: 0, notSent: 0 };
            sum.set(x.clientId, { ...cur, sent: cur.sent + x.sent, waiting: cur.waiting + x.waiting, notSent: cur.notSent + x.notSent });
          }
        const now = own ?? inherited;
        return {
          c,
          key: `${c.site}:${c.service}:${c.creatorId}`,
          own,
          inherited,
          inheritFrom,
          clients: now,
          counts: now.map((id) => sum.get(id) ?? { clientId: id, sent: 0, waiting: 0, notSent: 0 }),
          postPicks: entries.reduce((a, e) => a + e.postPicks, 0),
        };
      })
      .filter(
        (r) =>
          (!clientFilter || (clientFilter === "-" ? r.clients.length === 0 : r.clients.includes(clientFilter))) &&
          (!ownOnly || r.own !== null || r.postPicks > 0) &&
          (!waitingOnly || r.counts.some((x) => x.waiting > 0)),
      )
      .sort((a, b) => a.c.name.localeCompare(b.c.name));
  }, [all, overview.data, q, h, clientFilter, ownOnly, waitingOnly]);

  const setPick = useMutation({
    mutationFn: async ({ list, clients }: { list: ManagedCreator[]; clients: string[] | null }) => {
      for (const c of list) await api.hydrusSetCreatorClients(ref(c.site, c.service, c.creatorId), clients);
    },
    onSuccess: () => {
      qc.invalidateQueries({ queryKey: ["hydrusOverview"] });
      qc.invalidateQueries({ queryKey: ["hydrusPicks"] });
    },
    onError: (e) => notify(String(e), "err"),
  });

  const totals = useMemo(() => {
    const t = new Map<string, ClientCounts>();
    for (const r of rows)
      for (const x of r.counts) {
        const cur = t.get(x.clientId) ?? { clientId: x.clientId, sent: 0, waiting: 0, notSent: 0 };
        t.set(x.clientId, { ...cur, sent: cur.sent + x.sent, waiting: cur.waiting + x.waiting, notSent: cur.notSent + x.notSent });
      }
    return [...t.values()];
  }, [rows]);

  const chosen = rows.filter((r) => selected.has(r.key)).map((r) => r.c);
  const allChosen = rows.length > 0 && rows.every((r) => selected.has(r.key));
  const toggle = (key: string, on: boolean) =>
    setSelected((s) => {
      const n = new Set(s);
      if (on) n.add(key);
      else n.delete(key);
      return n;
    });

  if (!clients.length)
    return (
      <div className="empty">
        No Hydrus client yet. Add one under <Link to="/settings#hydrus">Settings → Hydrus Network</Link>.
      </div>
    );

  return (
    <div className="hydrus-creators">
      <div className="row gap wrap">
        <select value={clientFilter} onChange={(e) => setClientFilter(e.target.value)}>
          <option value="">Any client</option>
          {clients.map((c) => (
            <option key={c.id} value={c.id}>
              Going to {c.name}
            </option>
          ))}
          <option value="-">Not sent to Hydrus</option>
        </select>
        <label className="check">
          <input type="checkbox" checked={ownOnly} onChange={(e) => setOwnOnly(e.target.checked)} />
          With their own pick
        </label>
        <label className="check">
          <input type="checkbox" checked={waitingOnly} onChange={(e) => setWaitingOnly(e.target.checked)} />
          With files waiting
        </label>
        <span className="muted small">
          {totals.map((t) => `${clientNames(clients, [t.clientId])}: ${t.sent.toLocaleString()} sent, ${t.waiting.toLocaleString()} waiting`).join(" · ")}
        </span>
      </div>
      {chosen.length > 0 && (
        <div className="row gap wrap bulk-bar">
          <span>{chosen.length} selected:</span>
          <HydrusPicker
            clients={clients}
            value={null}
            inherited={[]}
            inheritLabel="their site or the default client"
            align="left"
            className="btn small"
            onChange={(v) => setPick.mutate({ list: chosen, clients: v })}
          />
          <button className="btn small ghost" onClick={() => setSelected(new Set())}>
            Clear selection
          </button>
        </div>
      )}
      {overview.isLoading && (
        <div className="muted pad">
          <span className="spinner" /> Counting files…
        </div>
      )}
      <div className="hydrus-creator-list">
        <div className="hydrus-creator-row follow-head muted small">
          <input
            type="checkbox"
            checked={allChosen}
            title="Select all shown"
            onChange={(e) => setSelected(e.target.checked ? new Set(rows.map((r) => r.key)) : new Set())}
          />
          <span>Creator</span>
          <span>Goes to</span>
          <span>Files per client</span>
        </div>
        {rows.map((r) => (
          <div key={r.key} className="hydrus-creator-row">
            <input type="checkbox" checked={selected.has(r.key)} onChange={(e) => toggle(r.key, e.target.checked)} />
            <Link to={appCreatorPath(r.c.site, r.c.service, r.c.creatorId)} className="row gap follow-name">
              <Thumb url={r.c.avatarUrl} thumbhash={r.c.avatarThumbhash} className="avatar small" fallback={r.c.name[0]} />
              <span className="ellipsis">
                {r.c.name}
                <div className="muted small row gap-xs">
                  {r.c.service} ·
                  {r.c.sites.map((m) => (
                    <SourceIcon key={m.site} site={m.site} url="" />
                  ))}
                </div>
              </span>
            </Link>
            <span>
              <HydrusPicker
                clients={clients}
                value={r.own}
                inherited={r.inherited}
                inheritLabel={r.inheritFrom}
                align="left"
                className="btn small"
                onChange={(v) => setPick.mutate({ list: [r.c], clients: v })}
              />
              {r.postPicks > 0 && (
                <div className="muted small">
                  {r.postPicks} post{r.postPicks === 1 ? "" : "s"} with {r.postPicks === 1 ? "its" : "their"} own pick
                </div>
              )}
            </span>
            <span className="small">
              {r.counts.length === 0 && <span className="muted">{SOURCE_LABEL.none}</span>}
              {r.counts.map((x) => (
                <div key={x.clientId}>
                  <b>{clientNames(clients, [x.clientId])}</b> {x.sent.toLocaleString()} sent
                  {x.waiting > 0 && <span className="warn-text"> · {x.waiting.toLocaleString()} waiting</span>}
                  {x.notSent > 0 && (
                    <span className="muted" title="Deleted in Hydrus, archives that need a password or can't be opened, or files not on disk">
                      {" "}
                      · {x.notSent.toLocaleString()} not sent
                    </span>
                  )}
                </div>
              ))}
            </span>
          </div>
        ))}
      </div>
      {rows.length === 0 && !overview.isLoading && <div className="empty">No creators match.</div>}
    </div>
  );
}
