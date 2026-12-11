import { useEffect, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { api, type TagSuggestion } from "../lib/api";

/**
 * Booru search box with tag suggestions for the word being typed: tags of
 * posts seen here at once, and the booru's own tag list (by post count)
 * after a short pause.
 */
export function TagInput({
  value,
  onChange,
  booru,
  placeholder,
  title,
  autoFocus,
}: {
  value: string;
  onChange: (v: string) => void;
  /** The booru searched (its tag list), or "" for all. */
  booru: string;
  placeholder?: string;
  title?: string;
  autoFocus?: boolean;
}) {
  const [open, setOpen] = useState(false);
  const [pick, setPick] = useState(0);
  const word = /(?:^|\s)(\S*)$/.exec(value)?.[1] ?? "";
  const [asked, setAsked] = useState("");
  // Ask after a short pause in typing (fewer requests to the booru).
  useEffect(() => {
    const t = setTimeout(() => setAsked(word), 300);
    return () => clearTimeout(t);
  }, [word]);
  const enabled = open && asked.replace(/^[-~]/, "").length >= 2 && !asked.endsWith(":");
  const tags = useQuery({
    queryKey: ["booruTags", asked.toLowerCase(), booru],
    queryFn: () => api.booruTagSuggestions(asked, booru || null),
    enabled,
    staleTime: 3_600_000,
  });
  const list: TagSuggestion[] = enabled && asked === word ? tags.data ?? [] : [];
  useEffect(() => setPick(0), [asked]);
  const choose = (t: TagSuggestion) => {
    onChange(value.slice(0, value.length - word.length) + t.name + " ");
    setOpen(false);
  };
  return (
    <span className="search-wrap tag-input">
      <input
        className={`search${value ? " has-value" : ""}`}
        placeholder={placeholder}
        title={title}
        value={value}
        autoFocus={autoFocus}
        autoComplete="off"
        spellCheck={false}
        onChange={(e) => {
          onChange(e.target.value);
          setOpen(true);
        }}
        onFocus={() => setOpen(true)}
        onBlur={() => setTimeout(() => setOpen(false), 150)}
        onKeyDown={(e) => {
          if (!list.length) return;
          if (e.key === "ArrowDown" || e.key === "ArrowUp") {
            e.preventDefault();
            const d = e.key === "ArrowDown" ? 1 : -1;
            setPick((p) => (p + d + list.length) % list.length);
          } else if (e.key === "Tab" || (e.key === "Enter" && pick >= 0 && open && list[pick] && list[pick].name !== word)) {
            // Enter on a word that's already whole searches instead.
            e.preventDefault();
            choose(list[pick]);
          } else if (e.key === "Escape") {
            setOpen(false);
          }
        }}
      />
      {list.length > 0 && (
        <div className="tag-suggest" onMouseDown={(e) => e.preventDefault()}>
          {list.map((t, i) => (
            <button
              type="button"
              key={t.name}
              className={`row gap${i === pick ? " on" : ""}`}
              onMouseEnter={() => setPick(i)}
              onClick={() => choose(t)}
              title={t.remote ? "From the booru's tag list" : "Seen on posts here"}
            >
              <span className={`ellipsis tag-kind-${t.kind || "general"}`}>{t.name}</span>
              {t.kind && <span className="muted small">{t.kind}</span>}
              <span className="muted small tag-count">{formatCount(t.count)}</span>
            </button>
          ))}
        </div>
      )}
    </span>
  );
}

function formatCount(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  if (n >= 10_000) return `${Math.round(n / 1000)}k`;
  return String(n);
}
