export type RingTone = "ok" | "warn" | "err";

/**
 * Activity-ring style progress: an outer ring (posts downloaded) and an
 * optional inner ring (bytes downloaded, when sizes are known).
 */
export function Ring({
  outer = 0,
  segments,
  inner,
  size = 46,
  label,
  title,
}: {
  outer?: number;
  segments?: RingTone[];
  inner?: number | null;
  size?: number;
  label?: string;
  title?: string;
}) {
  const stroke = size * 0.12;
  const ring = (frac: number, r: number, cls: string) => {
    const c = 2 * Math.PI * r;
    const f = Math.max(0, Math.min(1, frac));
    return (
      <g className={cls}>
        <circle className="ring-track" cx={size / 2} cy={size / 2} r={r} strokeWidth={stroke} fill="none" />
        {f > 0 && <circle
          className="ring-fill"
          cx={size / 2}
          cy={size / 2}
          r={r}
          strokeWidth={stroke}
          fill="none"
          strokeLinecap="round"
          strokeDasharray={`${c * f} ${c}`}
          transform={`rotate(-90 ${size / 2} ${size / 2})`}
        />}
      </g>
    );
  };
  const r1 = size / 2 - stroke / 2;
  const r2 = r1 - stroke * 1.25;
  const arc = (2 * Math.PI * r1) / (segments?.length || 1);
  const gap = segments && segments.length > 1 ? Math.min(arc * 0.22, stroke * 1.4) : 0;
  return (
    <div className="ring" style={{ width: size, height: size }} title={title}>
      <svg width={size} height={size} viewBox={`0 0 ${size} ${size}`} aria-hidden={segments ? true : undefined}>
        {segments ? segments.map((tone, i) => (
          <circle key={i} cx={size / 2} cy={size / 2} r={r1} fill="none" stroke={`var(--${tone})`} strokeWidth={stroke}
            strokeDasharray={gap ? `${arc - gap} ${arc * (segments.length - 1) + gap}` : undefined}
            strokeDashoffset={-i * arc} transform={`rotate(-90 ${size / 2} ${size / 2})`} />
        )) : ring(outer, r1, "ring-outer")}
        {inner != null && ring(inner, r2, "ring-inner")}
      </svg>
      {label && <span className="ring-label">{label}</span>}
    </div>
  );
}
