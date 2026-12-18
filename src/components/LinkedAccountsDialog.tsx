import { appCreatorPath } from "../lib/nav";
import { useEffect, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "react-router-dom";
import { api, ref, type LinkedAccount, type SiteId } from "../lib/api";
import { SITE_LABELS } from "../lib/site";
import { ServiceCircle } from "./CreatorSites";
import { notify } from "./Toasts";

export interface DialogCreator {
  site: SiteId;
  service: string;
  id: string;
  name: string;
}

const sourceLabel = (s: string) =>
  s === "manual" ? "added by you" : s === "" ? "through another account" : `listed on ${SITE_LABELS[s as SiteId] ?? s}`;

/** Refresh everything that shows linked accounts or grouped listings. */
function refreshLinks(qc: ReturnType<typeof useQueryClient>) {
  for (const key of ["linkedAccounts", "removedLinks", "accountSuggestions", "allCreators", "mergedCreatorPosts", "creatorCopies"]) {
    qc.invalidateQueries({ queryKey: [key] });
  }
}

/**
 * The creator's mappings: the accounts it's linked with (and why), to take
 * out or add by hand, and the ones taken out, to put back.
 */
export function LinkedAccountsDialog({ creator: c, onClose }: { creator: DialogCreator; onClose: () => void }) {
  const qc = useQueryClient();
  const nav = useNavigate();
  const [query, setQuery] = useState("");
  const [busy, setBusy] = useState(false);
  const linked = useQuery({
    queryKey: ["linkedAccounts", c.site, c.service, c.id],
    queryFn: () => api.linkedAccounts(ref(c.site, c.service, c.id)),
  });
  const removed = useQuery({
    queryKey: ["removedLinks", c.service, c.id],
    queryFn: () => api.removedLinkedAccounts(c.site, c.service, c.id),
  });
  const [q, setQ] = useState("");
  useEffect(() => {
    const t = setTimeout(() => setQ(query.trim()), 300);
    return () => clearTimeout(t);
  }, [query]);
  const found = useQuery({ queryKey: ["findAccounts", q], queryFn: () => api.findAccounts(q), enabled: q.length >= 2 });

  useEffect(() => {
    const esc = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", esc);
    return () => window.removeEventListener("keydown", esc);
  }, [onClose]);

  const act = async (f: () => Promise<unknown>, ok: string) => {
    setBusy(true);
    try {
      await f();
      notify(ok);
    } catch (e) {
      notify(String(e), "err");
    }
    setBusy(false);
    refreshLinks(qc);
  };
  const reread = () =>
    act(async () => {
      await api.linkedAccounts(ref(c.site, c.service, c.id), true);
    }, "Read the links again");

  const open = (a: LinkedAccount) => {
    if (!a.site) return;
    onClose();
    nav(appCreatorPath(a.site, a.service, a.id));
  };
  const isLinked = (a: LinkedAccount) =>
    (a.service === c.service && a.id === c.id) || !!linked.data?.some((l) => l.service === a.service && l.id === a.id);

  const row = (a: LinkedAccount, actions: React.ReactNode, note: string) => (
    <div key={`${a.service}:${a.id}`} className="link-row">
      <ServiceCircle service={a.service} active={false} title={a.service} onClick={a.site ? () => open(a) : undefined} />
      <div className="link-row-text">
        <button className="link-name" disabled={!a.site} onClick={() => open(a)} title={a.site ? "Open this account" : "No enabled site has this platform"}>
          {a.name}
        </button>
        <span className="muted small">
          {a.service} · {a.id}
          {note && ` · ${note}`}
          {a.followed && " · followed"}
          {!a.known && a.site && " · not in a site's list yet"}
        </span>
      </div>
      <div className="link-row-actions">{actions}</div>
    </div>
  );

  return (
    <div className="dialog-backdrop" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div className="dialog" role="dialog" aria-label="Linked accounts">
        <div className="dialog-head">
          <h3>Linked accounts of {c.name}</h3>
          <button className="btn small" onClick={onClose} aria-label="Close">
            ✕
          </button>
        </div>
        <p className="muted small">
          The same person on other platforms. Their posts are listed together under All sites, and following one follows
          the others when that setting is on. Taking an account out keeps it out, even when a site lists the link again.
        </p>

        <div className="link-section-head">
          <h4>Linked ({linked.data?.length ?? "…"})</h4>
          <button className="btn small" disabled={busy} onClick={reread} title="Ask the sites for this creator's links now">
            ↻ Read from the sites
          </button>
        </div>
        {linked.isLoading && <div className="muted small"><span className="spinner" /> Loading…</div>}
        {linked.data?.length === 0 && <div className="muted small">No linked accounts yet.</div>}
        {linked.data?.map((a) =>
          row(
            a,
            <button
              className="btn small danger"
              disabled={busy}
              onClick={() => act(() => api.removeLinkedAccount(c.site, c.service, c.id, a.service, a.id), `Took ${a.name} (${a.service}) out`)}
            >
              Remove
            </button>,
            sourceLabel(a.source),
          ),
        )}

        <h4>Add an account</h4>
        <input
          className="input"
          placeholder="Name, a creator link (…/patreon/user/123) or service:id"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
        />
        {found.isFetching && <div className="muted small"><span className="spinner" /> Looking…</div>}
        {q.length >= 2 && found.data?.length === 0 && <div className="muted small">Nothing found. Paste the account's link from a site.</div>}
        {found.data?.map((a) =>
          row(
            a,
            isLinked(a) ? (
              <span className="muted small">{a.service === c.service && a.id === c.id ? "this account" : "linked"}</span>
            ) : (
              <button
                className="btn small"
                disabled={busy}
                onClick={() => act(() => api.addLinkedAccount(c.site, c.service, c.id, a.service, a.id, a.name), `Linked ${a.name} (${a.service})`)}
              >
                Link
              </button>
            ),
            "",
          ),
        )}

        {!!removed.data?.length && (
          <>
            <h4>Taken out ({removed.data.length})</h4>
            {removed.data.map((a) =>
              row(
                a,
                <button
                  className="btn small"
                  disabled={busy}
                  onClick={() => act(() => api.addLinkedAccount(c.site, c.service, c.id, a.service, a.id, a.name), `Put ${a.name} (${a.service}) back`)}
                >
                  Put back
                </button>,
                "",
              ),
            )}
          </>
        )}
      </div>
    </div>
  );
}
