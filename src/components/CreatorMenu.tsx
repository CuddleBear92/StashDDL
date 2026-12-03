import { createContext, useContext, useEffect, useState } from "react";
import { ask } from "../lib/ask";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, ref, type SiteId } from "../lib/api";
import { creatorPath, siteUrl, useSites } from "../lib/site";
import { notify } from "./Toasts";

export interface MenuCreator {
  site: SiteId;
  service: string;
  id: string;
  name: string;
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
  const open = (creator: MenuCreator, e: React.MouseEvent) => {
    e.preventDefault();
    e.stopPropagation();
    setState({ creator, x: e.clientX, y: e.clientY });
  };
  return (
    <Ctx.Provider value={open}>
      {children}
      {state && <CreatorMenu state={state} onClose={() => setState(null)} />}
    </Ctx.Provider>
  );
}

/** Invalidate everything that shows follow/blacklist state. */
export function refreshCreatorState(qc: ReturnType<typeof useQueryClient>) {
  for (const key of ["followed", "subscriptions", "subscriptionStats", "creators", "feed", "blacklist", "blacklisted"]) {
    qc.invalidateQueries({ queryKey: [key] });
  }
}

function CreatorMenu({ state, onClose }: { state: MenuState; onClose: () => void }) {
  const { creator: c } = state;
  const r = ref(c.site, c.service, c.id);
  const qc = useQueryClient();
  const sites = useSites();
  const info = sites.data?.find((s) => s.id === c.site);
  const followed = useQuery({ queryKey: ["followed", c.site, c.service, c.id], queryFn: () => api.isSubscribed(r) });
  const folder = useQuery({ queryKey: ["creatorFolder", c.site, c.service, c.id], queryFn: () => api.creatorFolder(r) });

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
  const y = Math.min(state.y, window.innerHeight - 340);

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
      <hr />
      <button onClick={run(() => api.downloadCreator(r), `Queueing everything from ${c.name} that isn't downloaded yet…`)}>
        Download all (missing files)
      </button>
      {followed.data && <button onClick={run(() => api.syncSubscription(r))}>Check for new posts</button>}
      <button onClick={run(() => api.refreshCreatorPosts(r), `Refreshing ${c.name}'s post list for stats…`)}>Refresh post list</button>
      <hr />
      <button onClick={run(() => openUrl(siteUrl(info, creatorPath(c.site, c.service, c.id))))}>Open in web browser ↗</button>
      <button disabled={!folder.data} title={folder.data ?? "Nothing downloaded yet"} onClick={run(() => api.openCreatorFolder(r))}>
        Open download folder
      </button>
      <hr />
      <button
        className="danger"
        onClick={run(async () => {
          if (await ask(`Blacklist ${c.name}? They'll be hidden everywhere and unfollowed. Downloaded files are kept.`)) {
            await api.blacklistAdd(r);
            notify(`${c.name} blacklisted`);
          }
        })}
      >
        Blacklist creator
      </button>
    </div>
  );
}
