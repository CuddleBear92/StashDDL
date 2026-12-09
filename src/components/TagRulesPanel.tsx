import { useEffect, useRef, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, type SiteId, type TagLine } from "../lib/api";
import { formatDate } from "../lib/media";
import { SITE_LABELS } from "../lib/site";
import { notify } from "./Toasts";
import { PostOverlay, type OverlayPost } from "./PostOverlay";

function useDebounced<T>(value: T, ms: number): T {
  const [v, setV] = useState(value);
  useEffect(() => {
    const t = window.setTimeout(() => setV(value), ms);
    return () => window.clearTimeout(t);
  }, [value, ms]);
  return v;
}

const usable = (lines: TagLine[]) => lines.filter((l) => l.text.trim());
const PLACES = [
  ["title", "title", "The post's title"],
  ["filename", "file names", "File names: a match tags that file only"],
  ["description", "description", "The post's text"],
  ["tags", "post tags", "The post's own tags: a matched one is replaced by your tag (in Hydrus too)"],
] as const;

/**
 * Tag rules: lines that tag posts and files by a word (or regular
 * expression) in their title, file names, description or own tags. A
 * creator's lines (on every linked site), or with no creator the global
 * lines for everyone. Shows what they tag among the stored posts before
 * they're saved; nothing is fetched.
 */
export function TagRulesPanel({
  site,
  service,
  creatorId,
  onClose,
}: {
  site?: SiteId;
  service?: string;
  creatorId?: string;
  onClose?: () => void;
}) {
  const r = site && service && creatorId ? { siteId: site, service, creatorId } : null;
  const global = r == null;
  const blank = (): TagLine => ({ text: "", regex: false, title: true, filename: true, description: false, tags: false, tag: "" });
  const qc = useQueryClient();
  const saved = useQuery({ queryKey: ["tagLines", site ?? "", service ?? "", creatorId ?? ""], queryFn: () => api.tagLines(r) });
  const [draft, setDraft] = useState<TagLine[] | null>(null);
  const lines = draft ?? saved.data ?? [];
  const [adding, setAdding] = useState(blank());
  const [opened, setOpened] = useState<OverlayPost | null>(null);
  // A line (index among the usable lines) whose posts alone are listed.
  const [only, setOnly] = useState<number | null>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const previewRef = useRef<HTMLDivElement>(null);

  const key = JSON.stringify(usable(lines));
  const debounced = useDebounced(key, 400);
  const dLines = JSON.parse(debounced) as TagLine[];
  const onlyLine = only != null && only < dLines.length ? only : null;
  const preview = useQuery({
    queryKey: ["tagPreview", site ?? "", service ?? "", creatorId ?? "", debounced, onlyLine],
    queryFn: () => api.tagPreview(r, dLines, onlyLine),
    enabled: dLines.length > 0,
    retry: false,
    placeholderData: (prev) => prev,
  });
  const set = (i: number, patch: Partial<TagLine>) => setDraft(lines.map((x, k) => (k === i ? { ...x, ...patch } : x)));
  const move = (i: number, j: number) => {
    setOnly(null);
    const list = [...lines];
    const [x] = list.splice(i, 1);
    list.splice(j, 0, x);
    setDraft(list);
  };
  const save = useMutation({
    mutationFn: () => api.setTagLines(r, usable(lines)),
    onSuccess: (n) => {
      setDraft(null);
      setOnly(null);
      notify(`Tag rules saved${n ? `; ${n} post${n === 1 ? "'s" : "s'"} tags changed` : ""}`);
      for (const k of ["tagLines", "tagPreview", "post", "mergedPost"]) qc.invalidateQueries({ queryKey: [k] });
    },
    onError: (e) => notify(String(e), "err"),
  });
  const changed = JSON.stringify(usable(lines)) !== JSON.stringify(saved.data ?? []);
  const stale = debounced !== key;
  const p = preview.data;
  const add = () => {
    if (!adding.text.trim()) return;
    setDraft([...lines, { ...adding, text: adding.text.trim(), tag: adding.tag.trim() || adding.text.trim() }]);
    window.setTimeout(() => listRef.current?.scrollTo({ top: listRef.current.scrollHeight }), 0);
    setAdding({ ...blank(), title: adding.title, filename: adding.filename, description: adding.description, tags: adding.tags });
  };

  return (
    <section className="card filter-panel">
      <div className="row between gap wrap">
        <h3>{global ? "Tag rules for every creator" : "Tag rules"}</h3>
        <span className="muted small">
          {global
            ? "Tag posts and files of every creator by a word in their title, file names, description or tags. A creator's own lines come first."
            : "Tag this creator's posts and files by a word in their title, file names, description or tags (on every linked site). The global lines in Settings apply too."}
        </span>
        {onClose && (
          <button className="icon-btn" title="Close" onClick={onClose}>
            ✕
          </button>
        )}
      </div>
      <div className="versions-list">
        <div className="versions-list tag-lines-scroll" ref={listRef}>
        {lines.map((x, i) => (
          <div key={i} className="version-line rule-line tag-line">
            <span className="version-rank">{i + 1}</span>
            <input
              className={`version-input${x.regex ? " regex-input" : ""}`}
              value={x.text}
              spellCheck={false}
              title="What to look for"
              onChange={(e) => set(i, { text: e.target.value })}
            />
            <TagFlags line={x} onChange={(patch) => set(i, patch)} />
            <span className="muted">→</span>
            <input className="version-input tag-input" value={x.tag} spellCheck={false} title="The tag it gives" onChange={(e) => set(i, { tag: e.target.value })} />
            {p && !stale && (() => {
              const u = usable(lines).indexOf(x);
              const on = u >= 0 && onlyLine === u;
              return (
                <button
                  type="button"
                  className={`icon-btn small line-count${on ? " on" : ""}`}
                  title={on ? "Showing only this line's posts below; click to show all" : "Files this line tags; click to list only its posts below"}
                  disabled={u < 0}
                  onClick={() => {
                    setOnly(on ? null : u);
                    if (!on) previewRef.current?.scrollIntoView({ behavior: "smooth", block: "start" });
                  }}
                >
                  👁 {p.lineCounts[u] ?? 0}
                </button>
              );
            })()}
            <button className="icon-btn small" title="Move up" disabled={i === 0} onClick={() => move(i, i - 1)}>
              ↑
            </button>
            <button className="icon-btn small" title="Move down" disabled={i === lines.length - 1} onClick={() => move(i, i + 1)}>
              ↓
            </button>
            <button className="icon-btn small" title="Remove (its tag is taken off the posts, and off files in Hydrus)" onClick={() => {
                setOnly(null);
                setDraft(lines.filter((_, k) => k !== i));
              }}>
              ✕
            </button>
          </div>
        ))}
        </div>
        <form
          className="version-line add rule-line tag-line"
          onSubmit={(e) => {
            e.preventDefault();
            add();
          }}
        >
          <input
            className={`version-input${adding.regex ? " regex-input" : ""}`}
            placeholder={adding.regex ? String.raw`Regular expression, e.g. \bD\.?Va\b` : "A word or name, e.g. Nami, D.Va"}
            value={adding.text}
            spellCheck={false}
            onChange={(e) => setAdding({ ...adding, text: e.target.value })}
          />
          <TagFlags line={adding} onChange={(patch) => setAdding({ ...adding, ...patch })} />
          <span className="muted">→</span>
          <input
            className="version-input tag-input"
            placeholder={adding.text.trim() ? adding.text.trim() : "Tag, e.g. character:nami"}
            value={adding.tag}
            spellCheck={false}
            onChange={(e) => setAdding({ ...adding, tag: e.target.value })}
          />
          <button className="btn small" type="submit" disabled={!adding.text.trim()}>
            Add
          </button>
        </form>
      </div>
      <div className="row gap wrap">
        <button className="btn primary" disabled={!changed || save.isPending || preview.isError} onClick={() => save.mutate()}>
          {save.isPending ? "Saving…" : "Save rules"}
        </button>
        {changed && (
          <button className="btn ghost" onClick={() => setDraft(null)}>
            Revert
          </button>
        )}
      </div>
      {preview.isError && <div className="err small">{String(preview.error)}</div>}
      {p && dLines.length > 0 && !preview.isError && (
        <>
          <div ref={previewRef} className={`row gap wrap small${stale || preview.isFetching ? " dim" : ""}`}>
            {onlyLine != null ? (
              <>
                <span>
                  <b>{p.taggedPosts.toLocaleString()}</b> of {p.postsScanned.toLocaleString()} stored posts get a tag from line{" "}
                  {(() => {
                    let c = -1;
                    return lines.findIndex((l) => l.text.trim() && ++c === onlyLine) + 1;
                  })()} (<b>{dLines[onlyLine]?.tag}</b>).
                </span>
                <button className="btn ghost small" onClick={() => setOnly(null)}>
                  Show all lines
                </button>
              </>
            ) : (
              <span>
                <b>{p.taggedPosts.toLocaleString()}</b> of {p.postsScanned.toLocaleString()} stored posts get a tag
                {global ? "" : " (the global lines included)"}.
              </span>
            )}
          </div>
          <div className={`version-groups${stale ? " dim" : ""}`}>
            {p.posts.map((x) => (
              <div key={`${x.site}/${x.creatorId}/${x.postId}`} className="version-group rule-post">
                <button type="button" className="version-post rule-post-head" onClick={() => setOpened(x)} title="Click to preview the post">
                  <span className="ellipsis grow version-title">{x.postTitle}</span>
                  <span className="muted small">{SITE_LABELS[x.site]}</span>
                  <span className="muted small">{formatDate(x.published)}</span>
                </button>
                <div className="tags">
                  {x.tags.post.map((t) => (
                    <span key={t} className="badge auto-tag">
                      {t}
                    </span>
                  ))}
                  {Object.entries(x.tags.files).map(([url, ts]) =>
                    ts.map((t) => (
                      <span key={url + t} className="badge auto-tag file" title={`Only ${x.fileNames[url] ?? "one file"}`}>
                        {t} · {x.fileNames[url] ?? "file"}
                      </span>
                    )),
                  )}
                  {x.tags.replaced.map((t) => (
                    <span key={"r" + t} className="badge muted" title="The post's own tag, replaced by a line's tag">
                      <s>#{t}</s>
                    </span>
                  ))}
                </div>
              </div>
            ))}
          </div>
          {p.taggedPosts > p.posts.length && <div className="muted small">Showing the first {p.posts.length} tagged posts.</div>}
        </>
      )}
      {dLines.length === 0 && (
        <div className="muted small">
          Add a line to see what it tags. A word matches whole words in any case (<code>nami</code> catches “Nami_bikini.png”
          but not “Namibia”); tick <b>.*</b> for a regular expression. A match in the title, description or post tags tags
          every file of the post; one in a file name tags that file. With <b>post tags</b> ticked, a post tag the line matches
          is replaced by your tag, so a creator's tags can be cleaned up. Write a namespace in the tag (
          <code>character:nami</code>, <code>series:cherry mouse street</code>) as Hydrus has them. Renaming or removing a tag
          changes it on the posts, and on files already sent to Hydrus (on your own tag services).
        </div>
      )}
      {opened && <PostOverlay post={opened} onClose={() => setOpened(null)} />}
    </section>
  );
}

function TagFlags({ line, onChange }: { line: TagLine; onChange: (p: Partial<TagLine>) => void }) {
  return (
    <>
      <label className="version-join small" title="A regular expression (Rust syntax) instead of a word">
        <input type="checkbox" checked={line.regex} onChange={(e) => onChange({ regex: e.target.checked })} />
        .*
      </label>
      {PLACES.map(([k, label, title]) => (
        <label key={k} className="version-join small" title={title}>
          <input type="checkbox" checked={line[k]} onChange={(e) => onChange({ [k]: e.target.checked })} />
          {label}
        </label>
      ))}
    </>
  );
}
