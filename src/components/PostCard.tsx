import { Link } from "react-router-dom";
import type { Post, PostDownloadState } from "../lib/api";
import { formatDate, formatDuration } from "../lib/media";
import { Thumb } from "./Thumb";

interface Props {
  post: Post;
  state?: PostDownloadState;
  showCreator?: boolean;
  onDownload?: (p: Post) => void;
}

export function PostCard({ post, state, showCreator, onDownload }: Props) {
  const cover = post.files.find((f) => f.thumbUrl || f.thumbhash) ?? post.files[0];
  const images = post.files.filter((f) => f.kind === "image").length;
  const videos = post.files.filter((f) => f.kind === "video");
  const longest = videos.reduce((m, v) => Math.max(m, v.durationMs ?? 0), 0);
  const title = post.title || post.text.split("\n")[0] || `Post ${post.id}`;
  const link = `/p/${post.site}/${post.service}/${encodeURIComponent(post.creatorId)}/${encodeURIComponent(post.id)}`;
  return (
    <div className="post-card">
      <Link to={link} className="post-cover">
        <Thumb
          url={cover?.thumbUrl}
          thumbhash={cover?.thumbhash}
          fallback={<span className="muted">{post.files.length ? cover?.kind : "text"}</span>}
        />
        <div className="post-badges">
          {images > 0 && <span className="badge">🖼 {images}</span>}
          {videos.length > 0 && (
            <span className="badge">▶ {videos.length}{longest ? ` · ${formatDuration(longest)}` : ""}</span>
          )}
          {state && (
            <span className={`badge ${state.done === state.total ? "ok" : state.failed ? "err" : "accent"}`}>
              {state.done === state.total ? "✓ saved" : `${state.done}/${state.total}`}
            </span>
          )}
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
        <Link to={link} className="post-title" title={title}>
          {title}
        </Link>
        <div className="muted small">
          {showCreator && post.creatorName && (
            <>
              <Link to={`/c/${post.site}/${post.service}/${encodeURIComponent(post.creatorId)}`}>{post.creatorName}</Link>
              {" · "}
            </>
          )}
          {formatDate(post.published)}
        </div>
      </div>
    </div>
  );
}
