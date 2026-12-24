import { useEffect } from "react";
import { createPortal } from "react-dom";
import { useNavigate } from "react-router-dom";
import { useQueryClient } from "@tanstack/react-query";
import { openUrl } from "@tauri-apps/plugin-opener";
import { appPageLink, copyText } from "../lib/clipboard";
import { api, postDisplayTitle, type Post, type PostDownloadState } from "../lib/api";
import { postPath, siteUrl, useSites } from "../lib/site";
import { formatBytes } from "../lib/media";
import { ask } from "../lib/ask";
import { notify } from "./Toasts";
import { refreshCreatorState, refreshLibrary } from "./CreatorMenu";

export interface PostMenuState {
  x: number;
  y: number;
}

/** Right-click menu for a post card. */
export function PostMenu({
  post,
  state,
  link,
  linkState,
  onDownload,
  at,
  onClose,
}: {
  post: Post;
  state?: PostDownloadState;
  link: string;
  linkState: unknown;
  onDownload?: (p: Post) => void;
  at: PostMenuState;
  onClose: () => void;
}) {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const sites = useSites();
  const info = sites.data?.find((s) => s.id === post.site);

  useEffect(() => {
    const close = () => onClose();
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("click", close);
    window.addEventListener("blur", close);
    window.addEventListener("resize", close);
    window.addEventListener("keydown", onKey);
    document.addEventListener("scroll", close, true);
    document.addEventListener("contextmenu", close, true);
    return () => {
      window.removeEventListener("click", close);
      window.removeEventListener("blur", close);
      window.removeEventListener("resize", close);
      window.removeEventListener("keydown", onKey);
      document.removeEventListener("scroll", close, true);
      document.removeEventListener("contextmenu", close, true);
    };
  }, [onClose]);

  const run = (f: () => Promise<unknown>) => async () => {
    onClose();
    try {
      await f();
    } catch (e) {
      notify(String(e), "err");
    }
  };

  const title = postDisplayTitle(post);
  const onDisk = (state?.done ?? 0) > 0;
  const x = Math.min(at.x, window.innerWidth - 250);
  const y = Math.max(0, Math.min(at.y, window.innerHeight - 270));

  return createPortal(
    <div className="context-menu" style={{ left: x, top: y }} onClick={(e) => e.stopPropagation()} onContextMenu={(e) => e.preventDefault()}>
      <div className="context-title ellipsis">{title}</div>
      <button onClick={run(async () => navigate(link, { state: linkState }))}>Open post</button>
      <button onClick={run(() => openUrl(siteUrl(info, postPath(post.site, post.service, post.creatorId, post.id))))}>
        Open in web browser ↗
      </button>
      <button onClick={run(async () => { await copyText(appPageLink(post.site, post.service, post.creatorId, post.id)); notify("Argonaut link copied"); })}>Copy Argonaut link</button>
      <button disabled={!info} onClick={run(async () => { await copyText(siteUrl(info, postPath(post.site, post.service, post.creatorId, post.id))); notify("Site link copied"); })}>Copy site link</button>
      {onDownload && post.files.length > 0 && <button onClick={run(async () => onDownload(post))}>Download post</button>}
      <hr />
      <button
        className="danger"
        disabled={!onDisk}
        title={onDisk ? "Deletes this post's files and folder from disk. The post stays in the app." : "Nothing downloaded"}
        onClick={run(async () => {
          if (!(await deletePostFiles(post, title))) return;
          refreshLibrary(qc);
        })}
      >
        Delete downloaded files…
      </button>
      <button
        className="danger"
        title="Never download this post, on any mirror site (Blacklist page undoes it)"
        onClick={run(async () => {
          if (!(await blockPost(post, title))) return;
          refreshLibrary(qc);
        })}
      >
        Never download this post…
      </button>
      <button
        className="danger"
        title="Hide this creator everywhere (search, feeds) and unfollow them. Files on disk are kept; the Blacklist page undoes it."
        onClick={run(async () => {
          const name = post.creatorName || post.creatorId;
          if (!(await ask(`Blacklist ${name}?\n\nThey're hidden everywhere (search, feeds) and unfollowed. Files on disk are kept. The Blacklist page undoes it.`)))
            return;
          await api.blacklistAdd({ siteId: post.site, service: post.service, creatorId: post.creatorId });
          refreshCreatorState(qc);
          qc.invalidateQueries({ queryKey: ["allFeed"] });
          notify(`${name} blacklisted`);
        })}
      >
        Blacklist creator…
      </button>
    </div>,
    document.body,
  );
}

/** Ask, then delete a post's downloaded files. Returns whether anything was deleted. */
export async function deletePostFiles(post: Pick<Post, "site" | "service" | "creatorId" | "id">, title: string): Promise<boolean> {
  if (!(await ask(`Delete the downloaded files of “${title}”?\n\nThe files and post folder are removed from disk. The post stays in the app, and these files won't be downloaded again until you allow them.`)))
    return false;
  const d = await api.deletePostsContent(post.site, post.service, post.creatorId, [post.id]);
  notify(`Deleted ${d.files} files (${formatBytes(d.bytes)})`);
  return true;
}

/** Ask, then block a post on every mirror site. Returns whether it was blocked. */
export async function blockPost(post: Pick<Post, "site" | "service" | "creatorId" | "id">, title: string): Promise<boolean> {
  if (!(await ask(`Never download “${title}”?\n\nIts files won't be downloaded by post or bulk downloads, on any mirror site. Files already downloaded are kept. The Blacklist page lists it, where you can remove it.`)))
    return false;
  await api.blockPost(post.site, post.service, post.creatorId, post.id, title);
  notify(`“${title}” won't be downloaded`);
  return true;
}
