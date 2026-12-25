import { useEffect, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { api, type ListCreator } from "../lib/api";
import { notify } from "./Toasts";

export const creatorListKey = ["creatorLists"] as const;
export const listCreatorKey = (c: ListCreator) => JSON.stringify([c.site, c.service, c.id]);

/** Add or remove this exact site account from one or more lists. */
export function AddCreatorToLists({ creator, onClose }: { creator: ListCreator; onClose: () => void }) {
  const qc = useQueryClient();
  const lists = useQuery({ queryKey: creatorListKey, queryFn: api.creatorLists });
  const [newName, setNewName] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const member = { site: creator.site, service: creator.service, id: creator.id, name: creator.name };
  const run = async (work: () => Promise<unknown>) => {
    setBusy(true);
    setError("");
    try { await work(); } catch (e) { setError(String(e)); }
    finally {
      await qc.invalidateQueries({ queryKey: creatorListKey });
      setBusy(false);
    }
  };
  useEffect(() => {
    const close = (e: KeyboardEvent) => { if (e.key === "Escape" && !busy) onClose(); };
    window.addEventListener("keydown", close);
    return () => window.removeEventListener("keydown", close);
  }, [busy, onClose]);
  return (
    <div className="dialog-backdrop" onClick={() => !busy && onClose()}>
      <section className="dialog" role="dialog" aria-modal="true" aria-labelledby="creator-list-dialog" onClick={(e) => e.stopPropagation()}>
        <header className="dialog-head">
          <h3 id="creator-list-dialog">Creator lists</h3>
          <button className="icon-btn" disabled={busy} onClick={onClose} title="Close" aria-label="Close">✕</button>
        </header>
        <div className="muted">Choose lists for <b>{creator.name || creator.id}</b> ({creator.site} · {creator.service}). This does not change your follows.</div>
        {lists.isLoading && <div className="muted pad"><span className="spinner" /> Loading lists…</div>}
        {lists.isError && <div className="error">{String(lists.error)}</div>}
        <div className="creator-picker-list">
          {(lists.data ?? []).map((list) => {
            const present = list.creators.some((c) => listCreatorKey(c) === listCreatorKey(member));
            return (
              <label className="tri-row" key={list.id}>
                <input type="checkbox" checked={present} disabled={busy} onChange={() => void run(() =>
                  api.editCreatorList({ action: present ? "remove" : "add", id: list.id, creator: member }))} />
                <span className="ellipsis">{list.name}</span>
                <span className="muted small">{list.creators.length} creators</span>
              </label>
            );
          })}
        </div>
        <form className="toolbar" onSubmit={(e) => {
          e.preventDefault();
          if (!newName.trim()) return;
          void run(async () => {
            const id = await api.editCreatorList({ action: "create", name: newName.trim() });
            await api.editCreatorList({ action: "add", id, creator: member });
            setNewName("");
            notify("Creator added to a new list.");
          });
        }}>
          <input autoFocus className="search" value={newName} onChange={(e) => setNewName(e.target.value)} maxLength={128} disabled={busy} placeholder="Name a new list…" aria-label="New list name" />
          <button className="btn primary" disabled={busy || !newName.trim()}>Create and add</button>
        </form>
        {error && <div className="error" role="alert">{error}</div>}
        <button className="btn" disabled={busy} onClick={onClose}>Done</button>
      </section>
    </div>
  );
}
