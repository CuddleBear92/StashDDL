/** A bar of parts of a whole (used space, free space...), with a legend. */
export interface UsagePart {
  label: string;
  bytes: number;
  /** CSS class for the segment's colour. */
  tone: "accent" | "other" | "free" | "warn";
}

export function UsageBar({ parts, total, title }: { parts: UsagePart[]; total: number; title?: string }) {
  const pct = (b: number) => (total > 0 ? Math.min(100, Math.max(0, (b / total) * 100)) : 0);
  return (
    <div className="usage" title={title}>
      <div className="usage-bar">
        {parts
          .filter((p) => p.tone !== "free" && p.bytes > 0)
          .map((p) => (
            <span key={p.label} className={`usage-seg tone-${p.tone}`} style={{ width: `${pct(p.bytes)}%` }} />
          ))}
      </div>
    </div>
  );
}
