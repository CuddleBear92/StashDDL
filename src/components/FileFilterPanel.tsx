import { memo, useEffect, useMemo, useRef, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, type CreatorPrefs, type FileRule, type RuleFile, type RulePost, type SiteId } from "../lib/api";
import { ask } from "../lib/ask";
import { formatBytes, formatDate, localSrc } from "../lib/media";
import { SITE_LABELS } from "../lib/site";
import { FileIcon } from "./FileIcon";
import { Thumb } from "./Thumb";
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

const blank = (keep = false): FileRule => ({ keep, text: "", regex: false, twin: true, merge: true });
const usable = (rules: FileRule[]) => rules.filter((r) => r.text.trim());
type Built = { gifs: boolean; redgifs: boolean };

/**
 * The creator's file rules: ranked lines that skip or keep files by a word
 * in their name, first match wins, plus the built-in skips (preview GIFs,
 * RedGifs copies). A "twin" line only applies when the post also has the
 * same file without the word, so one version of a pair is kept. Shows what
 * the lines do to every post of the creator before they're saved.
 */
export function FileFilterPanel({
  site,
  service,
  creatorId,
  onClose,
}: {
  site: SiteId;
  service: string;
  creatorId: string;
  onClose?: () => void;
}) {
  const r = { siteId: site, service, creatorId };
  const qc = useQueryClient();
  const saved = useQuery({ queryKey: ["creatorFilter", site, service, creatorId], queryFn: () => api.creatorFilter(r) });
  const prefs = useQuery({ queryKey: ["creatorPrefs", site, service, creatorId], queryFn: () => api.creatorPrefs(r) });
  const [draft, setDraft] = useState<FileRule[] | null>(null);
  const [builtDraft, setBuiltDraft] = useState<Built | null>(null);
  const rules = draft ?? saved.data ?? [];
  const built: Built = builtDraft ?? { gifs: prefs.data?.skipPreviewGifs ?? false, redgifs: prefs.data?.skipRedgifsCopies ?? false };
  const [adding, setAdding] = useState(blank());
  const [spot, setSpot] = useState<number | null>(null);
  const [show, setShow] = useState<"all" | "skip" | "keep">("all");
  const [opened, setOpened] = useState<OverlayPost | null>(null);
  const listRef = useRef<HTMLDivElement>(null);

  const key = JSON.stringify([usable(rules), built]);
  const debounced = useDebounced(key, 400);
  const [dRules, dBuilt] = JSON.parse(debounced) as [FileRule[], Built];
  const active = dRules.length > 0 || dBuilt.gifs || dBuilt.redgifs;
  const preview = useQuery({
    queryKey: ["filterPreview", site, service, creatorId, debounced],
    queryFn: () => api.filterPreview(r, dRules, dBuilt.gifs, dBuilt.redgifs),
    enabled: active,
    retry: false,
    placeholderData: (prev) => prev,
  });

  const set = (i: number, patch: Partial<FileRule>) => setDraft(rules.map((x, k) => (k === i ? { ...x, ...patch } : x)));
  const move = (i: number, j: number) => {
    const list = [...rules];
    const [x] = list.splice(i, 1);
    list.splice(j, 0, x);
    setDraft(list);
    setSpot(null);
  };
  const refresh = () => {
    for (const k of ["creatorFilter", "creatorPrefs", "filterPreview", "postStates", "post", "libraryPosts", "creatorLibraryPosts"]) {
      qc.invalidateQueries({ queryKey: [k] });
    }
  };
  const persist = async () => {
    const res = await api.setCreatorFilter(r, usable(rules));
    if (builtDraft) {
      const p: CreatorPrefs = { skipPreviewGifs: built.gifs, skipRedgifsCopies: built.redgifs };
      await api.setCreatorPrefs(r, p);
    }
    return res;
  };
  const save = useMutation({
    mutationFn: persist,
    onSuccess: (res) => {
      setDraft(null);
      setBuiltDraft(null);
      const bl = [res.blocked ? `${res.blocked} blacklisted` : "", res.unblocked ? `${res.unblocked} off the blacklist` : ""].filter(Boolean).join(", ");
      notify(`File rules saved${res.files ? `; ${res.files} queued download${res.files === 1 ? "" : "s"} removed` : ""}${bl ? `; files ${bl}` : ""}`);
      refresh();
    },
    onError: (e) => notify(String(e), "err"),
  });
  const del = useMutation({
    mutationFn: async () => {
      await persist();
      return api.deleteFilteredFiles(r, usable(rules), built.gifs, built.redgifs);
    },
    onSuccess: (res) => {
      setDraft(null);
      setBuiltDraft(null);
      notify(`Deleted ${res.files} file${res.files === 1 ? "" : "s"} (${formatBytes(res.bytes)}); the rules are saved`);
      refresh();
    },
    onError: (e) => notify(String(e), "err"),
  });

  const p = preview.data;
  const changed = JSON.stringify(usable(rules)) !== JSON.stringify(saved.data ?? []) || builtDraft != null;
  const stale = debounced !== key;
  const incomplete = p && p.postsOnSite != null && p.postsScanned < p.postsOnSite;
  const add = () => {
    if (!adding.text.trim()) return;
    setDraft([...rules, { ...adding, text: adding.text.trim() }]);
    setAdding(blank(adding.keep));
  };
  const spotOn = (i: number) => {
    const next = spot === i ? null : i;
    setSpot(next);
    if (next == null) return;
    requestAnimationFrame(() => listRef.current?.querySelector(".rule-post.spot")?.scrollIntoView({ block: "center", behavior: "smooth" }));
  };

  return (
    <section className="card filter-panel">
      <div className="row between gap wrap">
        <h3>File rules</h3>
        <span className="muted small">
          Skip or keep files by a word in their name. The first line that matches a file decides
          {p && p.sites.length > 1 ? ` (on ${p.sites.map((s) => SITE_LABELS[s]).join(", ")})` : ""}.
        </span>
        {onClose && (
          <button className="icon-btn" title="Close" onClick={onClose}>
            ✕
          </button>
        )}
      </div>
      <div className="versions-list">
        {rules.map((x, i) => (
          <div key={i} className={`version-line rule-line${x.pair ? " pair" : x.keep ? " keep" : " skip"}`}>
            <span className="version-rank">{i + 1}</span>
            <select
              value={x.pair ? "pair" : x.keep ? "keep" : "skip"}
              title="Skip: leave the files out. Keep: download them whatever the built-in skips say. Pair: download both versions, known as versions of each other."
              onChange={(e) => set(i, { keep: e.target.value === "keep", pair: e.target.value === "pair" })}
            >
              <option value="skip">Skip</option>
              <option value="keep">Keep</option>
              <option value="pair">Pair</option>
            </select>
            <input
              className={`version-input${x.regex ? " regex-input" : ""}`}
              value={x.text}
              spellCheck={false}
              onChange={(e) => set(i, { text: e.target.value })}
            />
            <RuleFlags rule={x} onChange={(patch) => set(i, patch)} />
            {p && !stale && <span className="muted small" title="Files this line decides">{p.ruleCounts[usable(rules).indexOf(x)] ?? 0}</span>}
            <button
              className={`icon-btn small${spot === i ? " active" : ""}`}
              title="Show the posts this line decides in the preview below"
              disabled={!p || stale}
              onClick={() => spotOn(i)}
            >
              👁
            </button>
            <button className="icon-btn small" title="Move up" disabled={i === 0} onClick={() => move(i, i - 1)}>
              ↑
            </button>
            <button className="icon-btn small" title="Move down" disabled={i === rules.length - 1} onClick={() => move(i, i + 1)}>
              ↓
            </button>
            <button className="icon-btn small" title="Remove" onClick={() => setDraft(rules.filter((_, k) => k !== i))}>
              ✕
            </button>
          </div>
        ))}
        <form
          className="version-line add rule-line"
          onSubmit={(e) => {
            e.preventDefault();
            add();
          }}
        >
          <select
            value={adding.pair ? "pair" : adding.keep ? "keep" : "skip"}
            onChange={(e) => setAdding({ ...adding, keep: e.target.value === "keep", pair: e.target.value === "pair" })}
          >
            <option value="skip">Skip</option>
            <option value="keep">Keep</option>
            <option value="pair">Pair</option>
          </select>
          <input
            className={`version-input${adding.regex ? " regex-input" : ""}`}
            placeholder={adding.regex ? String.raw`Regular expression, e.g. \bAlt\b` : "A word in the name, e.g. Dark, Alt, (1080)"}
            value={adding.text}
            spellCheck={false}
            autoFocus
            onChange={(e) => setAdding({ ...adding, text: e.target.value })}
          />
          <RuleFlags rule={adding} onChange={(patch) => setAdding({ ...adding, ...patch })} />
          <button className="btn small" type="submit" disabled={!adding.text.trim()}>
            Add
          </button>
        </form>
        <div className="muted small">Built in (after your lines; a Keep line wins over them):</div>
        <label className="version-line rule-line builtin check" title="GIFs uploaded to the site when the post also has a video. Downloaded anyway, as a lower-quality stand-in, if the video fails.">
          <input type="checkbox" checked={built.gifs} onChange={(e) => setBuiltDraft({ ...built, gifs: e.target.checked })} />
          <span className="grow">Skip preview GIFs next to a video (downloaded if the video fails)</span>
          {p && !stale && built.gifs && <span className="muted small">{p.gifCount}</span>}
        </label>
        <label className="version-line rule-line builtin check" title="RedGifs videos when the post also has the video elsewhere. Downloaded anyway if that other copy fails.">
          <input type="checkbox" checked={built.redgifs} onChange={(e) => setBuiltDraft({ ...built, redgifs: e.target.checked })} />
          <span className="grow">Skip RedGifs copies of a video the post has elsewhere</span>
          {p && !stale && built.redgifs && <span className="muted small">{p.redgifsCount}</span>}
        </label>
      </div>
      <div className="row gap wrap">
        <button className="btn primary" disabled={!changed || save.isPending || preview.isError} onClick={() => save.mutate()}>
          Save rules
        </button>
        {changed && (
          <button className="btn ghost" onClick={() => (setDraft(null), setBuiltDraft(null))}>
            Revert
          </button>
        )}
        {!changed && (saved.data?.length ?? 0) > 0 && (
          <button className="btn ghost" disabled={save.isPending} onClick={() => setDraft([])}>
            Clear lines
          </button>
        )}
      </div>
      {preview.isError && <div className="err small">{String(preview.error)}</div>}
      {p && active && !preview.isError && (
        <>
          <div className={`row between gap wrap small${stale || preview.isFetching ? " dim" : ""}`}>
            <span>
              <b>{p.skipCount.toLocaleString()}</b> skipped and <b>{p.keepCount.toLocaleString()}</b> kept{p.pairCount ? <> and <b>{p.pairCount.toLocaleString()}</b> paired</> : null} by a line, of{" "}
              {p.filesScanned.toLocaleString()} files in {p.matchPosts.toLocaleString()} of {p.postsScanned.toLocaleString()} posts
              {p.onDisk > 0 && (
                <>
                  {" "}
                  · <b>{p.onDisk}</b> skipped on disk ({formatBytes(p.onDiskBytes)})
                </>
              )}
              {(p.blockAdd > 0 || p.blockRemove > 0) && (
                <span
                  className={p.blockRemove > 0 ? "warn-text" : undefined}
                  title={
                    "Skipped files whose hash is known go on the blacklist, so copies of them on other sites and boorus aren't downloaded either.\n" +
                    (p.blockAdd > 0 ? `\nSaving adds ${p.blockAdd.toLocaleString()} file${p.blockAdd === 1 ? "" : "s"} to the blacklist.` : "") +
                    (p.blockRemove > 0
                      ? `\nSaving takes ${p.blockRemove.toLocaleString()} file${p.blockRemove === 1 ? "" : "s"} off the blacklist (these rules no longer skip them), so copies elsewhere can download again.`
                      : "")
                  }
                >
                  {" "}
                  · Blacklist{p.blockAdd > 0 ? ` +${p.blockAdd.toLocaleString()}` : ""}
                  {p.blockRemove > 0 ? ` −${p.blockRemove.toLocaleString()}` : ""}
                </span>
              )}
            </span>
            {p.onDisk > 0 && (
              <button
                className="btn small danger"
                disabled={del.isPending || stale}
                onClick={async () => {
                  if (
                    await ask(
                      `Delete the ${p.onDisk} downloaded file${p.onDisk === 1 ? "" : "s"} (${formatBytes(p.onDiskBytes)}) these rules skip from disk?\n\nThe rules are saved too, so they won't be downloaded again. Changing the rules later allows them again.`,
                    )
                  )
                    del.mutate();
                }}
              >
                Delete {p.onDisk} skipped file{p.onDisk === 1 ? "" : "s"} on disk
              </button>
            )}
          </div>
          {incomplete && (
            <div className="notice small">
              Only {p.postsScanned.toLocaleString()} of {p.postsOnSite!.toLocaleString()} posts are stored locally, so some
              files aren't in this preview (the rules still apply to them).{" "}
              <button className="link" onClick={() => api.refreshCreatorPosts(r).then(() => notify("Reading the full post list…"))}>
                Read all posts
              </button>
              , then change a line to refresh this list. Files linked on MEGA and other hosts show once their post has been
              opened or downloaded.
            </div>
          )}
          <div className="row gap small">
            {(["all", "skip", "keep"] as const).map((v) => (
              <button key={v} className={`chip${show === v ? " on" : ""}`} onClick={() => setShow(v)}>
                {v === "all" ? "All" : v === "skip" ? "With skipped files" : "With kept files"}
              </button>
            ))}
          </div>
          <div ref={listRef} className={`version-groups${stale ? " dim" : ""}`}>
            <RulePosts posts={p.posts} show={show} spot={stale || spot == null ? null : usable(rules).indexOf(rules[spot])} multiSite={p.sites.length > 1} onOpen={setOpened} />
          </div>
          {p.matchPosts > p.posts.length && (
            <div className="muted small">
              Showing the newest {p.posts.length} of {p.matchPosts.toLocaleString()} posts.
            </div>
          )}
        </>
      )}
      {!active && (
        <div className="muted small">
          Add a line to see which of this creator's files it catches. A word matches whole words in any case (
          <code>alt</code> catches “Scene Alt.mp4” but not “Alternative.mp4”); tick <b>.*</b> for a regular expression.
          With <b>twin</b> ticked, a line only applies when the post also has the same file without that word, e.g.{" "}
          <code>Dark</code> skips “Elf_Dark.png” only next to “Elf.png”, and posts with only one version keep it. For catbox
          links, whose names are made up, the text of the post's link is matched too.
        </div>
      )}
      {opened && <PostOverlay post={opened} onClose={() => setOpened(null)} />}
    </section>
  );
}

function RuleFlags({ rule, onChange }: { rule: FileRule; onChange: (p: Partial<FileRule>) => void }) {
  return (
    <>
      <label className="version-join small" title="A regular expression (Rust syntax) instead of a word">
        <input type="checkbox" checked={rule.regex} onChange={(e) => onChange({ regex: e.target.checked })} />
        .*
      </label>
      <label
        className="version-join small"
        title="Only when the post also has the same file without this word (the other version), so posts with one version keep it"
      >
        <input type="checkbox" checked={rule.twin || !!rule.pair} disabled={!!rule.pair} onChange={(e) => onChange({ twin: e.target.checked })} />
        twin
      </label>
      {rule.twin && !rule.keep && !rule.pair && (
        <label
          className="version-join small"
          title="Skipped files whose twins are one file (the same file on two hosts, e.g. MEGA and Drive) are shown and counted as one file too"
        >
          <input type="checkbox" checked={rule.merge ?? true} onChange={(e) => onChange({ merge: e.target.checked })} />
          merge
        </label>
      )}
    </>
  );
}

const RulePosts = memo(function RulePosts({
  posts,
  show,
  spot,
  multiSite,
  onOpen,
}: {
  posts: RulePost[];
  show: "all" | "skip" | "keep";
  spot: number | null;
  multiSite: boolean;
  onOpen: (p: OverlayPost) => void;
}) {
  const shown = useMemo(() => (show === "all" ? posts : posts.filter((p) => p.files.some((f) => f.verdict === show))), [posts, show]);
  return (
    <>
      {shown.map((p) => (
        <div
          key={`${p.site}/${p.postId}`}
          className={`version-group rule-post${spot != null && p.files.some((f) => f.rule === spot) ? " spot" : ""}`}
        >
          <button type="button" className="version-post rule-post-head" onClick={() => onOpen(p)} title="Click to preview the post">
            <span className="ellipsis grow version-title">{p.postTitle}</span>
            {multiSite && <span className="muted small">{SITE_LABELS[p.site]}</span>}
            <span className="muted small">{formatDate(p.published)}</span>
          </button>
          <div className="rule-files">
            {p.files.map((f) => (
              <RuleFileRow key={f.url} f={f} spot={spot != null && f.rule === spot} />
            ))}
          </div>
        </div>
      ))}
      {shown.length === 0 && <div className="muted small">No posts here.</div>}
    </>
  );
});

function Highlight({ text, hit }: { text: string; hit: [number, number] | null }) {
  if (!hit) return <>{text}</>;
  const chars = Array.from(text);
  return (
    <>
      {chars.slice(0, hit[0]).join("")}
      <mark>{chars.slice(hit[0], hit[1]).join("")}</mark>
      {chars.slice(hit[1]).join("")}
    </>
  );
}

function RuleFileRow({ f, spot }: { f: RuleFile; spot: boolean }) {
  const local = f.libraryId != null ? localSrc(f.libraryId) : null;
  const icon = <FileIcon name={f.name} kind={f.kind} />;
  const thumb = f.thumbUrl ? (
    <Thumb url={f.thumbUrl} thumbhash={f.thumbhash} className="version-thumb" fallback={icon} />
  ) : local && f.kind === "image" ? (
    <Thumb url={local} direct thumbhash={f.thumbhash} className="version-thumb" fallback={icon} />
  ) : (
    <Thumb url={null} thumbhash={f.thumbhash} className="version-thumb" fallback={icon} />
  );
  const why =
    f.verdict === "" ? "Downloaded (no line matches)" : f.builtin ? `Skipped: ${f.builtin}` : `${f.verdict === "keep" ? "Kept" : f.verdict === "pair" ? "Paired" : "Skipped"} by line ${(f.rule ?? 0) + 1}${f.twin ? ` (the other version: ${f.twin})` : ""}`;
  return (
    <div className={`rule-file ${f.verdict || "none"}${spot ? " spot" : ""}`} title={why}>
      {thumb}
      <span className="ellipsis grow">
        {f.label ? f.name : <Highlight text={f.name} hit={f.hit} />}
        {f.label && (
          <span className="muted small">
            {" "}
            · link: <Highlight text={f.label} hit={f.hit} />
          </span>
        )}
      </span>
      {f.twin && <span className="muted small ellipsis rule-twin">↔ {f.twin}</span>}
      {f.libraryId != null && <span className="badge ok">on disk</span>}
      {f.verdict === "skip" ? (
        <span className="badge">{f.builtin ?? "skip"}</span>
      ) : f.verdict === "keep" ? (
        <span className="badge ok">keep</span>
      ) : f.verdict === "pair" ? (
        <span className="badge" title="Downloaded, paired with its other version">pair</span>
      ) : (
        <span className="muted small">download</span>
      )}
    </div>
  );
}
