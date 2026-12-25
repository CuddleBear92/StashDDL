import { appPageLink, copyText } from "../lib/clipboard";
import { createContext, useContext, useEffect, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, ref, type SiteId } from "../lib/api";
import { creatorPath, siteUrl, useSites } from "../lib/site";
import { notify } from "./Toasts";
import { ask } from "../lib/ask";
import { formatBytes } from "../lib/media";
import { LinkedAccountsDialog } from "./LinkedAccountsDialog";
import { AddCreatorToLists } from "./AddCreatorToLists";

export interface MenuCreator {
  site: SiteId;
  service: string;
  id: string;
  name: string;
  /** Offer both shareable creator links. */
  copyLink?: boolean;
}

interface MenuState {
  creator: MenuCreator;
  x: number;
  y: number;
}

const Ctx = createContext<(c: MenuCreator, e: React.MouseEvent) => void>(() => {});

/** Right-click handler for anything that represents a creator. */
export function useCreatorMenu() {
  return useContext(Ctx);
}

export function CreatorMenuProvider({ children }: { children: React.ReactNode }) {
  const [state, setState] = useState<MenuState | null>(null);
  const [links, setLinks] = useState<MenuCreator | null>(null);
  const [lists, setLists] = useState<MenuCreator | null>(null);
  const open = (creator: MenuCreator, e: React.MouseEvent) => {
    e.preventDefault();
    e.stopPropagation();
    setState({ creator, x: e.clientX, y: e.clientY });
  };
  return (
    <Ctx.Provider value={open}>
      {children}
      {state && <CreatorMenu state={state} onClose={() => setState(null)} onLinks={setLinks} onLists={setLists} />}
      {links && <LinkedAccountsDialog creator={links} onClose={() => setLinks(null)} />}
      {lists && <AddCreatorToLists creator={lists} onClose={() => setLists(null)} />}
    </Ctx.Provider>
  );
}

/** Invalidate everything that shows follow/blacklist state. */
export function refreshCreatorState(qc: ReturnType<typeof useQueryClient>) {
  for (const key of ["followed", "subscriptions", "creators", "feed", "blacklist", "blacklisted"]) {
    qc.invalidateQueries({ queryKey: [key] });
  }
}

/** Invalidate everything that shows what's on disk. */
export function refreshLibrary(qc: ReturnType<typeof useQueryClient>) {
  for (const key of ["postStates", "post", "localFiles", "creatorLibraryPosts", "managedCreators", "creatorFolder", "deletedCount", "libraryCreators", "libraryPosts", "creatorStats", "dlSummary", "diskUsage", "storageInfo", "downloads", "archiveLinks", "savedFiles", "recentSavedFiles", "blacklist"]) {
    qc.invalidateQueries({ queryKey: [key] });
  }
}

function CreatorMenu({ state, onClose, onLinks, onLists }: { state: MenuState; onClose: () => void; onLinks: (c: MenuCreator) => void; onLists: (c: MenuCreator) => void }) {
  const { creator: c } = state;
  const r = ref(c.site, c.service, c.id);
  const qc = useQueryClient();
  const sites = useSites();
  const info = sites.data?.find((s) => s.id === c.site);
  const followed = useQuery({ queryKey: ["followed", c.site, c.service, c.id], queryFn: () => api.isSubscribed(r) });
  const folder = useQuery({ queryKey: ["creatorFolder", c.site, c.service, c.id], queryFn: () => api.creatorFolder(r) });
  const deleted = useQuery({ queryKey: ["deletedCount", c.site, c.service, c.id], queryFn: () => api.deletedCount(r) });

  useEffect(() => {
    const close = () => onClose();
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("click", close);
    window.addEventListener("blur", close);
    window.addEventListener("resize", close);
    window.addEventListener("keydown", onKey);
    document.addEventListener("scroll", close, true);
    return () => {
      window.removeEventListener("click", close);
      window.removeEventListener("blur", close);
      window.removeEventListener("resize", close);
      window.removeEventListener("keydown", onKey);
      document.removeEventListener("scroll", close, true);
    };
  }, [onClose]);

  const run = (f: () => Promise<unknown>, ok?: string) => async () => {
    onClose();
    try {
      await f();
      if (ok) notify(ok);
    } catch (e) {
      notify(String(e), "err");
    }
    refreshCreatorState(qc);
  };

  // Keep the menu on screen.
  const x = Math.min(state.x, window.innerWidth - 250);
  const y = Math.max(0, Math.min(state.y, window.innerHeight - (c.copyLink ? 472 : 412)));

  return (
    <div className="context-menu" style={{ left: x, top: y }} onClick={(e) => e.stopPropagation()} onContextMenu={(e) => e.preventDefault()}>
      <div className="context-title ellipsis">{c.name}</div>
      {followed.data ? (
        <button onClick={run(() => api.unsubscribe(r), `Unfollowed ${c.name}`)}>Unfollow</button>
      ) : (
        <>
          <button onClick={run(() => api.subscribe(r, false), `Following ${c.name}. New posts will download.`)}>
            Follow (new posts only)
          </button>
          <button onClick={run(() => api.subscribe(r, true), `Following ${c.name}. Existing posts are being queued.`)}>
            Follow + download everything
          </button>
        </>
      )}
      <button onClick={() => { onClose(); onLists(c); }}>Add to creator lists…</button>
      <hr />
      <button onClick={run(() => api.downloadCreator(r), `Queueing everything from ${c.name} that isn't downloaded yet…`)}>
        Download all (missing files)
      </button>
      {followed.data && <button onClick={run(() => api.syncSubscription(r))}>Check for new posts</button>}
      <button onClick={run(() => api.refreshCreatorPosts(r), `Refreshing ${c.name}'s post list for stats…`)}>Refresh post list</button>
      <button
        title="The same person's accounts on other platforms: see why they're linked, take one out or add one"
        onClick={() => {
          onClose();
          onLinks(c);
        }}
      >
        Linked accounts…
      </button>
      <hr />
      <button onClick={run(() => openUrl(siteUrl(info, creatorPath(c.site, c.service, c.id))))}>Open on site ↗</button>
      {c.copyLink && <>
        <button onClick={run(() => copyText(appPageLink(c.site, c.service, c.id)), "Argonaut link copied")}>Copy Argonaut link</button>
        <button disabled={!info} onClick={run(() => copyText(siteUrl(info, creatorPath(c.site, c.service, c.id))), "Site link copied")}>Copy site link</button>
      </>}
      <button disabled={!folder.data} title={folder.data ?? "Nothing downloaded yet"} onClick={run(() => api.openCreatorFolder(r))}>
        Open download folder
      </button>
      <hr />
      <button
        className="danger"
        disabled={!folder.data}
        title="Deletes the downloaded files and post folders. The posts stay in the app, and their files won't be downloaded again unless you allow it."
        onClick={run(async () => {
          if (!(await ask(`Delete everything downloaded from ${c.name}?\n\nFiles and post folders are removed from disk. Posts stay in the app, and these files won't be downloaded again until you allow them.`))) return;
          const d = await api.deleteCreatorContent(r);
          notify(`Deleted ${d.files} files (${formatBytes(d.bytes)}) from ${d.posts} posts`);
          refreshLibrary(qc);
        })}
      >
        Delete all downloaded content…
      </button>
      <button
        className="danger"
        disabled={!folder.data}
        title="Deletes files on disk that your skip rules (lower resolutions, earlier versions, filters) now skip"
        onClick={run(async () => {
          const dry = await api.deleteSkippedFiles(r, true);
          if (!dry.files) return notify("No skipped files on disk");
          if (!(await ask(`Delete ${dry.files} skipped files (${formatBytes(dry.bytes)}) from ${dry.posts} posts?\n\nThese are files already on disk that your current skip rules skip.`))) return;
          const d = await api.deleteSkippedFiles(r, false);
          notify(`Deleted ${d.files} skipped files (${formatBytes(d.bytes)})`);
          refreshLibrary(qc);
        })}
      >
        Delete skipped files on disk…
      </button>
      {!!deleted.data && (
        <button
          title="Files you deleted aren't downloaded again. This lets Download all fetch them again."
          onClick={run(async () => {
            const n = await api.undeleteCreator(r);
            notify(`${n} deleted files can download again`);
            refreshLibrary(qc);
          })}
        >
          Allow deleted files again ({deleted.data})
        </button>
      )}
      <hr />
      <button
        className="danger"
        onClick={run(async () => {
          await api.blacklistAdd(r);
          notify(`${c.name} blacklisted: hidden everywhere and unfollowed (files kept). Undo on the Blacklist page.`);
        })}
      >
        Blacklist creator
      </button>
    </div>
  );
}
