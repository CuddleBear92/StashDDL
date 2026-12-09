import { memo, useEffect, useMemo, useRef, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, type SiteId, type VersionPost, type VersionRule, type VersionSuggestion } from "../lib/api";
import { ask } from "../lib/ask";
import { formatBytes, formatDate } from "../lib/media";
import { SITE_LABELS, postPath, siteUrl, useSites } from "../lib/site";
import { PostOverlay, type OverlayPost } from "./PostOverlay";
import { Thumb } from "./Thumb";
import { notify } from "./Toasts";

const WINDOWS: [number, string][] = [
  [6, "6 hours"],
  [24, "1 day"],
  [72, "3 days"],
  [168, "1 week"],
  [720, "30 days"],
];

function useDebounced<T>(value: T, ms: number): T {
  const [v, setV] = useState(value);
  useEffect(() => {
    const t = window.setTimeout(() => setV(value), ms);
    return () => window.clearTimeout(t);
  }, [value, ms]);
  return v;
}

/** "HD › SD › plain title"; markers of one tier joined with " = ". */
export function ruleText(rule: VersionRule): string {
  return rule.markers.map((m, i) => (i === 0 ? "" : rule.joined?.[i] ? " = " : " › ") + (m || "no marker")).join("");
}

const joinedAt = (r: VersionRule, i: number) => i > 0 && !!r.joined?.[i];

const sourceLabel: Record<VersionSuggestion["source"], string> = {
  reused: "used for another of your creators",
  detected: "found in this creator's titles",
  preset: "a common pattern",
};

const sameRule = (a: VersionRule | null | undefined, b: VersionRule | null | undefined) =>
  !!a &&
  !!b &&
  a.windowHours === b.windowHours &&
  !!a.inText === !!b.inText &&
  a.markers.length === b.markers.length &&
  a.markers.every((m, i) => m === b.markers[i] && joinedAt(a, i) === joinedAt(b, i));

/** Refresh what a saved or removed rule changes. */
export function refreshVersions(qc: ReturnType<typeof useQueryClient>) {
  for (const key of ["versionRule", "versionPreview", "versionSuggestion", "versionSuggestions", "versionCandidates", "lowerVersions", "postStates", "post", "creatorLibraryPosts", "managedCreators"]) {
    qc.invalidateQueries({ queryKey: [key] });
  }
}

/**
 * The creator's versions rule: the markers that tell versions of one post
 * apart (tiers, qualities), best first, one per line and dragged into
 * order. Only the best version found is downloaded; a lower one when the
 * better one fails. Shows the versions it finds among the creator's posts
 * before it's saved.
 */
export function VersionsPanel({
  site,
  service,
  creatorId,
  initial,
  onClose,
}: {
  site: SiteId;
  service: string;
  creatorId: string;
  /** A suggested rule to start from (when none is saved). */
  initial?: VersionRule | null;
  onClose?: () => void;
}) {
  const r = { siteId: site, service, creatorId };
  const qc = useQueryClient();
  const saved = useQuery({ queryKey: ["versionRule", site, service, creatorId], queryFn: () => api.versionRule(r) });
  const candidates = useQuery({
    queryKey: ["versionCandidates", site, service, creatorId],
    queryFn: () => api.versionCandidates(r),
    staleTime: 60_000,
  });
  const [draft, setDraft] = useState<VersionRule | null>(null);
  // Start from the saved rule, else the suggestion, else the best candidate.
  const start: VersionRule | null = saved.data ?? initial ?? candidates.data?.[0]?.rule ?? null;
  const rule: VersionRule = draft ?? start ?? { markers: [], windowHours: 168 };
  const set = (p: Partial<VersionRule>) => setDraft({ ...rule, ...p });
  const valid = rule.markers.filter((m) => m.trim() || m === "").length >= 2;
  // The preview is worked out again a second after the last change, so
  // typing a marker isn't held up.
  const debounced = useDebounced(rule, 1000);
  const preview = useQuery({
    queryKey: ["versionPreview", site, service, creatorId, debounced],
    queryFn: () => api.versionPreview(r, debounced),
    enabled: debounced.markers.length >= 2,
    retry: false,
    placeholderData: (prev) => prev,
  });
  const save = useMutation({
    mutationFn: (rule: VersionRule | null) => api.setVersionRule(r, rule),
    onSuccess: (res, rule) => {
      setDraft(null);
      notify(
        rule
          ? `Versions rule saved${res.files ? `; ${res.files} queued download${res.files === 1 ? "" : "s"} of lower versions removed` : ""}`
          : "Versions rule removed: every version is downloaded again",
      );
      refreshVersions(qc);
    },
    onError: (e) => notify(String(e), "err"),
  });
  const del = useMutation({
    mutationFn: () => api.deleteLowerVersions(r),
    onSuccess: (res) => {
      notify(`Deleted ${res.files} file${res.files === 1 ? "" : "s"} (${formatBytes(res.bytes)}) of ${res.posts} lower version${res.posts === 1 ? "" : "s"}`);
      refreshVersions(qc);
    },
    onError: (e) => notify(String(e), "err"),
  });

  // Dragging (and ↑ ↓) to reorder.
  const [dragging, setDragging] = useState<number | null>(null);
  const [over, setOver] = useState<number | null>(null);
  const move = (from: number, to: number) => {
    if (from === to || to < 0 || to >= rule.markers.length) return;
    const m = [...rule.markers];
    const j = m.map((_, i) => joinedAt(rule, i));
    const [x] = m.splice(from, 1);
    const [y] = j.splice(from, 1);
    m.splice(to, 0, x);
    j.splice(to, 0, y);
    j[0] = false;
    set({ markers: m, joined: j });
  };
  const joinFlags = () => rule.markers.map((_, i) => joinedAt(rule, i));
  const [adding, setAdding] = useState("");
  const addInput = useRef<HTMLInputElement>(null);
  const add = () => {
    const t = adding.trim();
    if (!t) return;
    if (rule.markers.some((m) => m.toLowerCase() === t.toLowerCase())) {
      notify("That marker is already in the list", "err");
      return;
    }
    set({ markers: [...rule.markers, t] });
    setAdding("");
    addInput.current?.focus();
  };
  const hasPlain = rule.markers.includes("");
  // A rule line whose posts are highlighted below, a title filter for the
  // preview, and the post shown over the page.
  const [spot, setSpot] = useState<string | null>(null);
  const [titleQ, setTitleQ] = useState("");
  const [opened, setOpened] = useState<OverlayPost | null>(null);
  const groupsRef = useRef<HTMLDivElement>(null);

  const p = preview.data;
  const changed = !sameRule(rule, saved.data) && rule.markers.length > 0;
  const stale = JSON.stringify(debounced) !== JSON.stringify(rule);
  const savedNow = !!saved.data && !changed;
  const incomplete = p && p.postsOnSite != null && p.postsScanned < p.postsOnSite;
  const others = (candidates.data ?? []).filter((c) => !sameRule(c.rule, rule));

  return (
    <section className="card filter-panel versions-panel">
      <div className="row between gap wrap">
        <h3>Versions</h3>
        <span className="muted small">
          When the creator posts one thing several times (per tier or quality), only the best version is downloaded
          {p && p.sites.length > 1 ? ` (on ${p.sites.map((s) => SITE_LABELS[s]).join(", ")})` : ""}.
        </span>
        {onClose && (
          <button className="icon-btn" title="Close" onClick={onClose}>
            ✕
          </button>
        )}
      </div>

      <div className="versions-editor">
        <div className="versions-list">
          <div className="muted small">Best first. Drag to reorder.</div>
          {rule.markers.map((m, i) => (
            <div
              key={i}
              data-version-line={i}
              className={`version-line${dragging === i ? " dragging" : ""}${over === i && dragging !== null && dragging !== i ? " drop-target" : ""}`}
              // Pointer dragging (HTML5 drag and drop is off in the Windows
              // app window). Typing in the box or the buttons don't drag.
              onPointerDown={(e) => {
                const t = e.target as HTMLElement;
                if (e.button !== 0 || t.closest("input, button")) return;
                e.preventDefault();
                e.currentTarget.setPointerCapture(e.pointerId);
                setDragging(i);
                setOver(i);
              }}
              onPointerMove={(e) => {
                if (dragging === null) return;
                const el = document.elementFromPoint(e.clientX, e.clientY)?.closest("[data-version-line]");
                if (el) setOver(Number(el.getAttribute("data-version-line")));
              }}
              onPointerUp={() => {
                if (dragging !== null && over !== null) move(dragging, over);
                setDragging(null);
                setOver(null);
              }}
              onPointerCancel={() => {
                setDragging(null);
                setOver(null);
              }}
            >
              <span className="drag-handle" title="Drag to reorder">
                ⋮⋮
              </span>
              <span className="version-rank" title={joinedAt(rule, i) ? "Same tier as the line above" : undefined}>
                {joinedAt(rule, i) ? "=" : rule.markers.slice(0, i + 1).filter((_, k) => !joinedAt(rule, k)).length}
              </span>
              {m === "" ? (
                <span className="version-plain" title="Titles with none of the other markers">
                  Title with no marker
                </span>
              ) : (
                <input
                  className="version-input"
                  value={m}
                  spellCheck={false}
                  onChange={(e) => {
                    const list = [...rule.markers];
                    list[i] = e.target.value;
                    set({ markers: list });
                  }}
                />
              )}
              {i > 0 && (
                <label className="version-join small" title="Same tier as the line above: both versions are downloaded">
                  <input
                    type="checkbox"
                    checked={joinedAt(rule, i)}
                    onChange={(e) => {
                      const j = joinFlags();
                      j[i] = e.target.checked;
                      set({ joined: j });
                    }}
                  />
                  same tier
                </label>
              )}
              <button
                className={`icon-btn small${spot === m ? " active" : ""}`}
                title="Show the posts this line matches in the preview below"
                disabled={!p || stale}
                onClick={() => {
                  const next = spot === m ? null : m;
                  setSpot(next);
                  if (next == null) return;
                  // After the highlight is drawn: to the first post it matches.
                  requestAnimationFrame(() =>
                    groupsRef.current?.querySelector(".version-post.spot")?.scrollIntoView({ block: "center", behavior: "smooth" }),
                  );
                }}
              >
                👁
              </button>
              <button className="icon-btn small" title="Move up" disabled={i === 0} onClick={() => move(i, i - 1)}>
                ↑
              </button>
              <button className="icon-btn small" title="Move down" disabled={i === rule.markers.length - 1} onClick={() => move(i, i + 1)}>
                ↓
              </button>
              <button className="icon-btn small" title="Remove" onClick={() => {
                  const j = joinFlags().filter((_, k) => k !== i);
                  if (j.length) j[0] = false;
                  set({ markers: rule.markers.filter((_, k) => k !== i), joined: j });
                }}>
                ✕
              </button>
            </div>
          ))}
          <form
            className="version-line add"
            onSubmit={(e) => {
              e.preventDefault();
              add();
            }}
          >
            <input
              ref={addInput}
              className="version-input"
              placeholder="Add a marker, e.g. HD, 4K, MAX, without watermark"
              value={adding}
              onChange={(e) => setAdding(e.target.value)}
            />
            <button className="btn small" type="submit" disabled={!adding.trim()}>
              Add
            </button>
          </form>
          {!hasPlain && (
            <button
              className="link small"
              title="For creators who post e.g. 'Comic MAX' and plain 'Comic'"
              onClick={() => set({ markers: [...rule.markers, ""] })}
            >
              + Title with no marker as a version
            </button>
          )}
        </div>

        <div className="versions-side">
          <label className="small">
            Versions are posted within{" "}
            <select value={rule.windowHours} onChange={(e) => set({ windowHours: Number(e.target.value) })}>
              {WINDOWS.map(([h, label]) => (
                <option key={h} value={h}>
                  {label}
                </option>
              ))}
              {!WINDOWS.some(([h]) => h === rule.windowHours) && <option value={rule.windowHours}>{rule.windowHours} hours</option>}
            </select>{" "}
            of each other
          </label>
          <label className="small row gap" title="For creators who write the tier in the post (“Tier 2 Release”) instead of the title">
            <input type="checkbox" checked={!!rule.inText} onChange={(e) => set({ inText: e.target.checked })} />
            Also look for the markers in the description
          </label>
          <div className="muted small">
            Titles are compared word by word, ignoring case, brackets and punctuation: “Scene (HD)” and “Scene [SD]” are
            versions of “Scene”. A lower version is still downloaded when the better one has nothing to download or one
            of its files fails.
            {rule.inText &&
              " With the description: a title without a marker takes the first marker near the top of its description, and the titles are compared as they are (“Remedy for G8F” is a version of “Remedy & Toxin for G8F”). Each post's full text is read once, in the background."}
          </div>
          {others.length > 0 && (
            <div className="versions-candidates">
              <div className="muted small">{saved.data || draft ? "Other rules that fit:" : "Suggestions:"}</div>
              {others.slice(0, 5).map((c) => (
                <button
                  key={ruleText(c.rule)}
                  className="chip"
                  title={`${sourceLabel[c.source]}: skips ${c.skips} lower version${c.skips === 1 ? "" : "s"} in ${c.groups} group${c.groups === 1 ? "" : "s"}`}
                  onClick={() => setDraft(c.rule)}
                >
                  {ruleText(c.rule)} · {c.skips}
                  {c.source === "reused" && " ↺"}
                </button>
              ))}
            </div>
          )}
          <div className="row gap wrap">
            <button className="btn primary" disabled={!changed || !valid || save.isPending || preview.isError} onClick={() => save.mutate(rule)}>
              {saved.data ? "Save changes" : "Save rule"}
            </button>
            {changed && saved.data && (
              <button className="btn ghost" onClick={() => setDraft(null)}>
                Undo changes
              </button>
            )}
            {saved.data && (
              <button className="btn ghost" disabled={save.isPending} onClick={() => save.mutate(null)}>
                Remove rule
              </button>
            )}
          </div>
        </div>
      </div>

      {preview.isError && valid && <div className="err small">{String(preview.error)}</div>}
      {rule.markers.length < 2 && (
        <div className="muted small">
          Add at least two markers, best first. {candidates.isLoading ? "Looking for versions among this creator's posts…" : candidates.data?.length === 0 ? "No versions were found among this creator's stored posts." : ""}
        </div>
      )}
      {p && rule.markers.length >= 2 && !preview.isError && (
        <>
          <div className={`row between gap wrap small${stale || preview.isFetching ? " dim" : ""}`}>
            <span>
              <b>{p.groupCount.toLocaleString()}</b> post{p.groupCount === 1 ? "" : "s"} with several versions ·{" "}
              <b>{p.skipPosts.toLocaleString()}</b> lower version{p.skipPosts === 1 ? "" : "s"} skipped ({p.skipFiles.toLocaleString()} files) ·{" "}
              {p.postsScanned.toLocaleString()} posts looked at
            </span>
            {savedNow && p.onDisk > 0 && (
              <button
                className="btn small danger"
                disabled={del.isPending || stale}
                onClick={async () => {
                  if (
                    await ask(
                      `Delete the ${p.onDisk} downloaded file${p.onDisk === 1 ? "" : "s"} (${formatBytes(p.onDiskBytes)}) of lower versions whose better version is on disk too?\n\nTheir folders go too when nothing else is in them.`,
                    )
                  )
                    del.mutate();
                }}
              >
                Delete {p.onDisk} lower-version file{p.onDisk === 1 ? "" : "s"} on disk ({formatBytes(p.onDiskBytes)})
              </button>
            )}
            {!savedNow && p.onDisk > 0 && (
              <span className="muted">
                {p.onDisk} lower-version file{p.onDisk === 1 ? "" : "s"} on disk ({formatBytes(p.onDiskBytes)}): save to delete them
              </span>
            )}
          </div>
          {rule.inText && p.withoutText > 0 && (
            <div className="notice small">
              {p.withoutText.toLocaleString()} post{p.withoutText === 1 ? "'s" : "s'"} descriptions aren't read yet, so
              they're left alone for now (downloaded as usual).{" "}
              {savedNow ? "They're being read in the background, a few seconds apart." : "Once the rule is saved they're read in the background, a few seconds apart."}
            </div>
          )}
          {incomplete && (
            <div className="notice small">
              Only {p.postsScanned.toLocaleString()} of {p.postsOnSite!.toLocaleString()} posts are stored locally, so some
              versions aren't in this preview (the rule still applies to them).{" "}
              <button className="link" onClick={() => api.refreshCreatorPosts(r).then(() => notify("Reading the full post list…"))}>
                Read all posts
              </button>
            </div>
          )}
          <div className="row gap">
            <input
              className="grow"
              placeholder="Filter the preview by title"
              value={titleQ}
              onChange={(e) => setTitleQ(e.target.value)}
              spellCheck={false}
            />
            {titleQ && (
              <button className="btn ghost small" onClick={() => setTitleQ("")}>
                Clear
              </button>
            )}
          </div>
          <div ref={groupsRef} className={`version-groups${stale ? " dim" : ""}`}>
            <VersionGroups groups={p.groups} multiSite={p.sites.length > 1} titleQ={titleQ} spot={spot} onOpen={setOpened} />
          </div>
          {opened && <PostOverlay post={opened} onClose={() => setOpened(null)} />}
          {p.groupCount > p.groups.length && <div className="muted small">Showing the newest {p.groups.length} of {p.groupCount.toLocaleString()}.</div>}
          {p.groupCount === 0 && <div className="muted small">No versions found with these markers.</div>}
        </>
      )}
    </section>
  );
}

/**
 * The preview's groups, filtered by title, with the posts of one rule line
 * highlighted. Drawn again only when those change, not on every key press.
 */
const VersionGroups = memo(function VersionGroups({
  groups,
  multiSite,
  titleQ,
  spot,
  onOpen,
}: {
  groups: VersionPost[][];
  multiSite: boolean;
  titleQ: string;
  spot: string | null;
  onOpen: (p: OverlayPost) => void;
}) {
  const sites = useSites();
  const shown = useMemo(() => {
    const words = splitWords(titleQ);
    return words.length ? groups.filter((g) => g.some((v) => words.every((w) => v.title.toLowerCase().includes(w)))) : groups;
  }, [groups, titleQ]);
  const onSite = (v: VersionPost) => {
    const info = sites.data?.find((s) => s.id === v.site);
    void openUrl(siteUrl(info, postPath(v.site, v.service, v.creatorId, v.postId)));
  };
  return (
    <>
      {shown.map((g) => (
        <div key={g.map((x) => x.postId).join(",")} className={`version-group${spot != null && g.some((v) => v.marker === spot) ? " spot" : ""}`}>
          {g.map((v) => (
            <VersionRow key={v.postId} v={v} multiSite={multiSite} spot={spot != null && v.marker === spot} onOpen={onOpen} onSite={onSite} />
          ))}
        </div>
      ))}
      {shown.length === 0 && groups.length > 0 && <div className="muted small">No titles match the filter.</div>}
    </>
  );
});

const splitWords = (q: string) => q.trim().toLowerCase().split(/\s+/).filter(Boolean);

function VersionRow({
  v,
  multiSite,
  spot,
  onOpen,
  onSite,
}: {
  v: VersionPost;
  multiSite: boolean;
  spot: boolean;
  onOpen: (p: OverlayPost) => void;
  onSite: (v: VersionPost) => void;
}) {
  return (
    <button
      type="button"
      className={`version-post${v.kept ? " kept" : " skipped"}${spot ? " spot" : ""}`}
      onClick={() => onOpen(v)}
      // Middle click: the post on its site, in the web browser.
      onAuxClick={(e) => {
        if (e.button !== 1) return;
        e.preventDefault();
        onSite(v);
      }}
      onMouseDown={(e) => e.button === 1 && e.preventDefault()}
      title={`${v.note ?? (v.kept ? "Downloaded" : "Skipped: a better version is downloaded")}\nClick to preview · middle-click to open on the site`}
    >
      <Thumb url={v.thumbUrl} thumbhash={v.thumbhash} className="version-thumb" fallback={<span className="muted">{v.files || "∅"}</span>} />
      <span className="chip on version-chip">{v.marker || "no marker"}</span>
      <span className="ellipsis grow version-title">{v.title}</span>
      {multiSite && <span className="muted small">{SITE_LABELS[v.site]}</span>}
      <span className="muted small">{formatDate(v.published)}</span>
      <span className="muted small">
        {v.files} file{v.files === 1 ? "" : "s"}
        {v.onDisk > 0 && ` · ${v.onDisk} on disk`}
      </span>
      {v.kept ? <span className="badge ok">{v.note ? "fallback" : "download"}</span> : <span className="badge">skip</span>}
    </button>
  );
}
