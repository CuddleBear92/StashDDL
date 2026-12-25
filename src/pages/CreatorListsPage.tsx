import { useState } from "react";
import { Link } from "react-router-dom";
import { open, save } from "@tauri-apps/plugin-dialog";
import { useQueries, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, ref, type CreatorList, type ListCreator, type Post } from "../lib/api";
import { useUrlState } from "../lib/urlState";
import { appCreatorPath, useLinkState } from "../lib/nav";
import { SITE_LABELS, useSites } from "../lib/site";
import { SiteDot } from "../components/CreatorSites";
import { useCreatorMenu } from "../components/CreatorMenu";
import { creatorListKey, listCreatorKey } from "../components/AddCreatorToLists";
import { PostCard } from "../components/PostCard";
import { notify } from "../components/Toasts";
import { ask } from "../lib/ask";
import logo from "../assets/argonaut-logo.webp";

const MAX_BATCH = 12;

function RecentListPosts({ list }: { list: CreatorList }) {
  const sites = useSites();
  const [limit, setLimit] = useState(0);
  const eligible = list.creators.filter((c) => sites.data?.some((s) => s.enabled && s.id === c.site));
  const chosen = eligible.slice(0, limit);
  // Explicit bounded batches, with normal cache/site gates. Importing or
  // opening a list never starts requests for all its members.
  const queries = useQueries({ queries: chosen.map((c) => ({
    queryKey: ["creatorListRecent", c.site, c.service, c.id],
    queryFn: async () => {
      if (await api.isBlacklisted(ref(c.site, c.service, c.id))) return [];
      const page = await api.creatorPosts(ref(c.site, c.service, c.id), { offset: 0 });
      return page.items.map((p) => ({ ...p, creatorName: p.creatorName || c.name || c.id }));
    },
    staleTime: 5 * 60_000, retry: false,
  })) });
  const loading = queries.some((q) => q.isFetching);
  const failed = queries.flatMap((q, i) => q.isError ? [{ q, creator: chosen[i] }] : []);
  const posts = queries.flatMap((q) => q.data ?? []).sort((a, b) => b.published - a.published);
  const queue = async (p: Post) => {
    try {
      const n = await api.downloadPost(ref(p.site, p.service, p.creatorId), p.id);
      notify(n ? "Queued " + n + " files" : "Nothing to download: already saved or queued");
    } catch (e) { notify(String(e), "err"); }
  };

  return (
    <>
      <div className="card pad">
        <div className="toolbar">
          <b>Recent posts</b>
          <span className="muted small">{chosen.length} / {eligible.length} enabled creator accounts selected · newest first</span>
          <button className="btn" disabled={loading || !eligible.length || chosen.length >= eligible.length}
            onClick={() => setLimit((n) => n + MAX_BATCH)}>
            {loading ? "Reading…" : !limit ? "Load recent posts" : "Load next creators"}
          </button>
          {!!failed.length && <button className="btn" disabled={loading} onClick={() => failed.forEach(({ q }) => void q.refetch())}>Retry failed ({failed.length})</button>}
        </div>
        <div className="muted small">Up to one recent page per creator; results are sorted together as more creator accounts are loaded. Disabled sites and blacklisted creators are not requested. Open a creator for older posts.</div>
        {sites.isError && <div className="error">{String(sites.error)}</div>}
        {failed.map(({ q, creator }) => <div className="error small" key={listCreatorKey(creator)}>{creator.name || creator.id}: {String(q.error)}</div>)}
      </div>
      <div className="grid posts">
        {posts.map((p) => <PostCard key={JSON.stringify([p.site, p.service, p.creatorId, p.id])} post={p} showCreator onDownload={queue} />)}
      </div>
      {!posts.length && !loading && chosen.length > 0 && <div className="muted pad">No recent posts from the loaded creators.</div>}
    </>
  );
}

function ListEntry({ creator, onRemove, disabled }: { creator: ListCreator; onRemove: () => void; disabled: boolean }) {
  const menu = useCreatorMenu();
  const state = useLinkState();
  return (
    <div className="creator-list-entry" onContextMenu={(e) => menu(creator, e)}>
      <SiteDot site={creator.site} />
      <Link className="creator-list-member-name" to={appCreatorPath(creator.site, creator.service, creator.id) + "?only=1"} state={state} title={creator.name || creator.id}>
        <b>{creator.name || creator.id}</b>
        <span className="muted small">{SITE_LABELS[creator.site]} · {creator.service} · {creator.id}</span>
      </Link>
      <button className="btn small" disabled={disabled} onClick={onRemove} aria-label={"Remove " + (creator.name || creator.id) + " from list"}>Remove</button>
    </div>
  );
}

export function CreatorListsPage() {
  const qc = useQueryClient();
  const lists = useQuery({ queryKey: creatorListKey, queryFn: api.creatorLists });
  const [rawId, setId] = useUrlState("list");
  const [tab, setTab] = useUrlState("view", "creators");
  const [newName, setNewName] = useState("");
  const [rename, setRename] = useState<string | null>(null);
  const [search, setSearch] = useState("");
  const [busy, setBusy] = useState(false);
  const selected = (lists.data ?? []).find((l) => String(l.id) === rawId) ?? lists.data?.[0];
  const cover = useQuery({ queryKey: ["creatorListCover", selected?.id], enabled: !!selected?.hasCover,
    queryFn: () => api.creatorListCover(selected!.id), staleTime: Infinity });
  const select = (id: number) => { setId(String(id)); setRename(null); setSearch(""); };
  const run = async (work: () => Promise<unknown>) => {
    setBusy(true);
    try { await work(); } catch (e) { notify(String(e), "err"); }
    finally { await qc.invalidateQueries({ queryKey: creatorListKey }); setBusy(false); }
  };
  const changeCover = (id: number, path: string | null) => run(async () => {
    await api.editCreatorList({ action: "cover", id, path });
    await qc.invalidateQueries({ queryKey: ["creatorListCover", id] });
  });
  const exportList = (list: CreatorList, png: boolean) => run(async () => {
    const extension = png ? "png" : "json";
    const safe = list.name.replace(/[<>:"/\\|?*]/g, "_").replace(/[. ]+$/, "") || "creator-list";
    const path = await save({ defaultPath: safe + "." + extension, filters: [{ name: png ? "Shareable PNG" : "Creator list JSON", extensions: [extension] }] });
    if (!path) return;
    await api.exportCreatorList(list.id, path, png);
    notify(png ? "PNG list exported. Share the original file to keep its embedded list." : "Creator list JSON exported.");
  });
  const needle = search.trim().toLowerCase();
  const members = (selected?.creators ?? []).filter((c) => !needle || [c.name, c.id, c.service, c.site].some((s) => s.toLowerCase().includes(needle)));

  return (
    <div className="page">
      <header className="page-head">
        <h1>Creator lists</h1>
        <form className="toolbar" onSubmit={(e) => {
          e.preventDefault();
          if (!newName.trim()) return;
          void run(async () => {
            const id = await api.editCreatorList({ action: "create", name: newName.trim() });
            setNewName(""); select(id);
          });
        }}>
          <input className="search" aria-label="List name" placeholder="Name a new list…" value={newName} maxLength={128} onChange={(e) => setNewName(e.target.value)} disabled={busy} />
          <button className="btn primary" disabled={busy || !newName.trim()}>Create list</button>
          <button type="button" className="btn" disabled={busy} onClick={() => void run(async () => {
            const path = await open({ multiple: false, directory: false, filters: [{ name: "Argonaut creator lists", extensions: ["json", "png"] }] });
            if (typeof path !== "string") return;
            const id = await api.importCreatorList(path);
            select(id);
            notify("Imported a new creator list. Your follows and downloads are unchanged.");
          })}>Import JSON / PNG…</button>
        </form>
        <p className="muted small">Lists are private until you export them. Add a creator from its right-click menu or the ⋯ menu on its page. Importing never follows or downloads anything automatically.</p>
      </header>
      {lists.isLoading && <div className="muted pad"><span className="spinner" /> Loading lists…</div>}
      {lists.isError && <div className="error">{String(lists.error)}</div>}
      <div className="creator-lists-layout">
        <aside className="card pad creator-lists-sidebar" aria-label="Your lists">
          <b>Your lists</b>
          {!lists.data?.length && <div className="muted small">Create a list or import one to begin.</div>}
          {(lists.data ?? []).map((list) => (
            <button className={"btn creator-list-select " + (list.id === selected?.id ? "active-filter" : "")} key={list.id}
              aria-pressed={list.id === selected?.id} onClick={() => select(list.id)} disabled={busy}>
              <span className="ellipsis">{list.name}</span>
              <span className="muted small">{list.creators.length}</span>
            </button>
          ))}
        </aside>
        {selected && (
          <section className="creator-list-detail">
            <div className="card pad creator-list-heading">
              <img className="creator-list-cover" src={selected.hasCover ? cover.data ?? logo : logo} alt="List cover" />
              <div className="creator-list-main">
                {rename == null ? <div className="toolbar"><h2>{selected.name}</h2><button className="btn small" disabled={busy} onClick={() => setRename(selected.name)}>Rename</button></div> :
                  <form className="toolbar" onSubmit={(e) => {
                    e.preventDefault();
                    void run(async () => {
                      await api.editCreatorList({ action: "rename", id: selected.id, name: rename.trim() });
                      setRename(null);
                    });
                  }}>
                    <input autoFocus aria-label="New list name" value={rename} maxLength={128} onChange={(e) => setRename(e.target.value)} />
                    <button className="btn primary" disabled={busy || !rename.trim()}>Save name</button>
                    <button type="button" className="btn" onClick={() => setRename(null)} disabled={busy}>Cancel</button>
                  </form>}
                <div className="muted small">{selected.creators.length} creator accounts</div>
                <div className="toolbar">
                  <button className="btn" disabled={busy} onClick={() => void run(async () => {
                    const path = await open({ multiple: false, directory: false, filters: [{ name: "Cover image", extensions: ["png", "jpg", "jpeg", "webp", "gif", "bmp"] }] });
                    if (typeof path !== "string") return;
                    await api.editCreatorList({ action: "cover", id: selected.id, path });
                    await qc.invalidateQueries({ queryKey: ["creatorListCover", selected.id] });
                  })}>{selected.hasCover ? "Change cover…" : "Set cover…"}</button>
                  {selected.hasCover && <button className="btn" disabled={busy} onClick={() => void changeCover(selected.id, null)}>Clear cover</button>}
                  {cover.isError && selected.hasCover && <span className="error small">{String(cover.error)}</span>}
                </div>
                <div className="toolbar">
                  <button className="btn" disabled={busy} onClick={() => void exportList(selected, false)}>Export JSON…</button>
                  <button className="btn" disabled={busy} onClick={() => void exportList(selected, true)}>Export PNG…</button>
                  <button className="btn danger" disabled={busy} onClick={() => void run(async () => {
                    if (!(await ask("Delete creator list “" + selected.name + "”? This will not unfollow creators or delete downloaded files."))) return;
                    await api.editCreatorList({ action: "delete", id: selected.id });
                    setId(""); setRename(null);
                  })}>Delete list…</button>
                </div>
              </div>
            </div>
            <div className="tabs">
              <button className={tab !== "posts" ? "active" : ""} onClick={() => setTab("creators")}>Creators</button>
              <button className={tab === "posts" ? "active" : ""} onClick={() => setTab("posts")}>Recent posts</button>
            </div>
            {tab === "posts" ? <RecentListPosts list={selected} key={selected.id} /> : (
              <div className="card pad">
                <input className="search" aria-label="Search this list" placeholder="Find a creator in this list…" value={search} onChange={(e) => setSearch(e.target.value)} />
                {members.map((c) => <ListEntry creator={c} key={listCreatorKey(c)} disabled={busy} onRemove={() => void run(() => api.editCreatorList({ action: "remove", id: selected.id, creator: c }))} />)}
                {!members.length && <div className="muted pad">{selected.creators.length ? "No creators match." : "No creators yet. Add one from its creator page or a creator card."}</div>}
              </div>
            )}
          </section>
        )}
      </div>
    </div>
  );
}
