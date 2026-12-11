import { useMemo, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { api, type BooruAccount, type BooruSettings } from "../lib/api";
import { notify } from "./Toasts";

/** Boards shown at a time (the directory has about 3000). */
const SHOWN = 150;

/** Settings → Boorus → Manage booru.org boards: booru.org's directory with
 * a toggle per board, a filter, and a field for boards not in the list. */
export function BooruOrgDialog({ b, setB, onClose }: { b: BooruSettings; setB: (v: Partial<BooruSettings>) => void; onClose: () => void }) {
  const dir = useQuery({ queryKey: ["booruOrgDirectory"], queryFn: api.booruOrgDirectory, staleTime: Infinity });
  const [filter, setFilter] = useState("");
  const [onlyAdded, setOnlyAdded] = useState(false);
  const [nsfw, setNsfw] = useState(true);
  const [more, setMore] = useState(0);
  const [manual, setManual] = useState("");
  const added = b.booruOrg ?? [];
  const on = (name: string) => added.includes(name) && !!b.sites[`borg-${name}`]?.enabled;

  const toggle = (name: string, yes: boolean) => {
    const key = `borg-${name}`;
    const acct: BooruAccount = { user: "", apiKey: "", ...b.sites[key], enabled: yes };
    setB({
      booruOrg: yes ? (added.includes(name) ? added : [...added, name]) : added.filter((n) => n !== name),
      sites: { ...b.sites, [key]: acct },
    });
  };

  const addManual = async () => {
    const name = await api.booruOrgName(manual);
    if (!name) {
      notify(`"${manual}" isn't a booru.org board name`, "err");
      return;
    }
    toggle(name, true);
    setManual("");
    notify(`${name} added`);
  };

  const list = useMemo(() => {
    const all = dir.data ?? [];
    const known = new Set(all.map((d) => d[0]));
    // Boards added by hand that the directory doesn't list.
    const extra = added.filter((n) => !known.has(n)).map((n) => [n, "", 0, 0] as [string, string, number, number]);
    const f = filter.trim().toLowerCase();
    return [...extra, ...all].filter(
      (d) =>
        (!onlyAdded || added.includes(d[0])) &&
        (nsfw || !d[3]) &&
        (!f || d[0].includes(f) || d[1].toLowerCase().includes(f)),
    );
  }, [dir.data, filter, onlyAdded, nsfw, added]);
  const shown = list.slice(0, SHOWN * (more + 1));

  return (
    <div className="dialog-backdrop" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div className="dialog" role="dialog" aria-label="booru.org boards">
        <div className="dialog-head">
          <h3>booru.org boards</h3>
          <button className="btn small" onClick={onClose} aria-label="Close">
            ✕
          </button>
        </div>
        <p className="muted small">
          booru.org hosts thousands of small boorus, each at booru.org/<i>name</i>. Turn on the ones you want: they are asked
          like the other boorus (searched by tag; booru.org can't be searched by MD5, so they take no part in looking up
          downloaded files). Save the settings to add them to the list. {added.length > 0 && `${added.length} added.`}
        </p>
        <div className="row gap wrap">
          <input
            className="input"
            style={{ flex: 1, width: "auto" }}
            placeholder="Board name or link (booru.org/name or name.booru.org)"
            value={manual}
            onChange={(e) => setManual(e.target.value)}
            onKeyDown={(e) => e.key === "Enter" && manual.trim() && void addManual()}
          />
          <button className="btn small" disabled={!manual.trim()} onClick={() => void addManual()}>
            Add
          </button>
        </div>
        <div className="row gap wrap">
          <input
            className="input"
            style={{ flex: 1, width: "auto" }}
            placeholder={`Filter ${dir.data?.length ?? "…"} boards`}
            value={filter}
            onChange={(e) => {
              setFilter(e.target.value);
              setMore(0);
            }}
          />
          <label className="check small">
            <input type="checkbox" checked={onlyAdded} onChange={(e) => setOnlyAdded(e.target.checked)} />
            Added only
          </label>
          <label className="check small">
            <input type="checkbox" checked={nsfw} onChange={(e) => setNsfw(e.target.checked)} />
            NSFW boards
          </label>
        </div>
        <div className="borg-list">
          {dir.isLoading && <div className="muted small">Loading…</div>}
          {shown.map(([name, title, images, adult]) => (
            <label key={name} className="check borg-row" title={`booru.org/${name}`}>
              <input type="checkbox" checked={on(name)} onChange={(e) => toggle(name, e.target.checked)} />
              <span className="borg-name">{title || name}</span>
              {title && <span className="muted small">{name}</span>}
              {adult ? <span className="borg-nsfw small">NSFW</span> : null}
              <span className="muted small borg-count">{images ? images.toLocaleString() : ""}</span>
            </label>
          ))}
          {!dir.isLoading && list.length === 0 && <div className="muted small">No board matches. Type its name above to add it.</div>}
          {list.length > shown.length && (
            <button className="btn small" onClick={() => setMore(more + 1)}>
              Show more ({list.length - shown.length} left)
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
