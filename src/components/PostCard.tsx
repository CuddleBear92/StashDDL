import { useState } from "react";
import { Link, useNavigate } from "react-router-dom";
import { PostMenu, type PostMenuState } from "./PostMenu";
import { SITE_LABELS } from "../lib/site";
import { useLinkState } from "../lib/nav";
import { ShareCard } from "./ShareDrag";
import { api, isDm, ref, postDisplayTitle, type LowerVersion, type Post, type PostDownloadState, type PostNav, type SiteId } from "../lib/api";
import { SiteDots } from "./CreatorSites";
import { useQuery } from "@tanstack/react-query";
import { cached, formatDate, formatDuration, localSrc } from "../lib/media";
import { LoopVideo } from "./LoopVideo";
import { Thumb } from "./Thumb";
import { ArchiveGlyph, FileIcon, isArchive } from "./FileIcon";

interface Props {
  post: Post;
  state?: PostDownloadState;
  showCreator?: boolean;
  onDownload?: (p: Post) => void;
  /** Passed to the post page: how its Newer/Older buttons move. */
  postNav?: PostNav;
  /** The sites the post is on (merged feeds), the shown copy's first. */
  sites?: SiteId[];
  /** Set when a better version of this post is downloaded instead. */
  lower?: LowerVersion;
}

export function PostCard({ post, state, showCreator, onDownload, postNav, sites, lower }: Props) {
  const navigate = useNavigate();
  const linkState = useLinkState({ ...(postNav ? { postNav } : {}), ...(sites ? { merged: true } : {}) });
  const cover = post.files.find((f) => f.thumbUrl || f.thumbhash) ?? post.files[0];
  const images = post.files.filter((f) => f.kind === "image").length;
  const videos = post.files.filter((f) => f.kind === "video");
  const archives = post.files.filter((f) => isArchive(f.name)).length;
  const longest = videos.reduce((m, v) => Math.max(m, v.durationMs ?? 0), 0);
  const title = postDisplayTitle(post);
  // Opt-in (Settings → Display): the post's downloaded video plays muted
  // in place of the thumbnail.
  const settings = useQuery({ queryKey: ["settings"], queryFn: api.settings, staleTime: Infinity });
  const playVideo = settings.data?.cardVideos && state?.coverVideo != null ? localSrc(state.coverVideo) : null;
  const [menu, setMenu] = useState<PostMenuState | null>(null);
  const link = `/p/${post.site}/${post.service}/${encodeURIComponent(post.creatorId)}/${encodeURIComponent(post.id)}`;
  return (
    <ShareCard
      key={link}
      items={isDm(post.id) ? [] : post.files.map((f) => ({ url: f.url }))}
      lookup={!isDm(post.id) && state?.done ? async () => {
        const local = (await api.localFiles(ref(post.site, post.service, post.creatorId), post.id))
          .filter((f) => !f.hydrusOnly && !f.unreachable && !f.revision);
        const byUrl = new Map(local.map((f) => [f.url, f]));
        const shown = new Set(post.files.map((f) => f.url));
        return [
          ...post.files.map((f) => ({ id: byUrl.get(f.url)?.id, size: byUrl.get(f.url)?.size, url: f.url })),
          ...local.filter((f) => !shown.has(f.url)).map((f) => ({ id: f.id, size: f.size, url: f.url })),
        ];
      } : undefined}
      onClick={(e) => {
        // Cover and title links handle their own navigation and modifiers.
        if (!(e.target as Element).closest("a")) void navigate(link, { state: linkState });
      }}
      className={`post-card${lower && !state?.done && !state?.queued ? " lower-version" : ""}`}
      title={lower ? `Skipped: a better version of this post is downloaded instead (“${lower.betterTitle}”)` : undefined}
      onContextMenu={(e) => {
        e.preventDefault();
        e.stopPropagation();
        setMenu({ x: e.clientX, y: e.clientY });
      }}
    >
      {menu && (
        <PostMenu post={post} state={state} link={link} linkState={linkState} onDownload={onDownload} at={menu} onClose={() => setMenu(null)} />
      )}
      <Link to={link} state={linkState} className="post-cover">
        {playVideo ? (
          <div className="thumb">
            <LoopVideo src={playVideo} poster={cached(cover?.thumbUrl ?? post.coverUrl)} />
          </div>
        ) : (
          <Thumb
            url={cover?.thumbUrl ?? post.coverUrl}
            thumbhash={cover?.thumbhash}
            fallback={cover ? <FileIcon name={cover.name} kind={cover.kind} /> : <span className="muted">text</span>}
          />
        )}
        <div className="post-badges">
          {isDm(post.id) && <span className="badge accent">DM</span>}
          {images > 0 && <span className="badge">🖼 {images}</span>}
          {archives > 0 && (
            <span className="badge archive-count" title={`${archives} archive${archives === 1 ? "" : "s"}`}>
              <ArchiveGlyph size={12} /> {archives}
            </span>
          )}
          {videos.length > 0 && (
            <span className="badge">▶ {videos.length}{longest ? ` · ${formatDuration(longest)}` : ""}</span>
          )}
          {state && <SavedBadge state={sites ? { ...state, via: undefined } : state} />}
          {lower && <span className="badge skipped-badge">skipped · lower version</span>}
        </div>
        {onDownload && post.files.length > 0 && (
          <button
            className="post-dl icon-btn"
            title="Download post"
            onClick={(e) => {
              e.preventDefault();
              onDownload(post);
            }}
          >
            ⤓
          </button>
        )}
      </Link>
      <div className="post-meta">
        <Link to={link} state={linkState} className="post-title" title={title}>
          {title}
        </Link>
        <div className="muted small">
          {showCreator && post.creatorName && (
            <>
              <Link to={`/c/${post.site}/${post.service}/${encodeURIComponent(post.creatorId)}`} state={{ from: linkState.from }}>{post.creatorName}</Link>
              {" · "}
            </>
          )}
          {formatDate(post.published)}
          {sites && <SiteDots sites={sites} />}
        </div>
      </div>
    </ShareCard>
  );
}

/** Downloaded / partially downloaded / queued badge for a post. */
export function SavedBadge({ state }: { state: PostDownloadState }) {
  const badge = savedBadge(state);
  if (!badge || !state.via) return badge;
  // Downloaded from the same post on another site.
  const via = SITE_LABELS[state.via];
  return (
    <span title={`The same post, downloaded from ${via}`} className="via-badge">
      {badge}
      <span className="badge">via {via}</span>
    </span>
  );
}

function savedBadge(state: PostDownloadState) {
  switch (state.state) {
    case "complete":
      return <span className="badge ok" title="All files downloaded">✓ saved</span>;
    case "lowq":
      return (
        <span
          className="badge warn"
          title={`All files saved, but ${state.lowq} only in lower quality (the original couldn't be downloaded). "Download" tries the originals again.`}
        >
          ✓ saved · LQ
        </span>
      );
    case "partial":
      return (
        <span
          className={`badge ${state.queued ? "accent" : "warn"}`}
          title={`${state.done} of ${state.total} files downloaded${state.queued ? `, ${state.queued} in the queue` : ""}${state.failed ? `, ${state.failed} failed` : ""}. "Download" retries the missing ones.`}
        >
          ◐ {state.done}/{state.total}
        </span>
      );
    case "queued":
      return <span className="badge accent" title="In the download queue">⏳ queued</span>;
    default:
      return state.failed ? <span className="badge err" title="Download failed">✕ failed</span> : null;
  }
}
