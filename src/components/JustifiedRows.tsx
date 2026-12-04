import { useLayoutEffect, useRef, useState } from "react";

/**
 * Pictures of different shapes laid out like a collage: each row has one
 * height and its pictures fill the width between them. Of the ways to split
 * the pictures into rows (in order), the one whose rows come closest to a
 * comfortable height is used, so a wide picture and two tall ones share a
 * row instead of leaving a hole.
 */
export function JustifiedRows({
  ratios,
  gap = 12,
  render,
}: {
  /** Width / height of each picture, in order. */
  ratios: number[];
  gap?: number;
  render: (index: number, width: number) => React.ReactNode;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(0);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const ro = new ResizeObserver(([e]) => setWidth(Math.floor(e.contentRect.width)));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);
  const viewH = typeof window !== "undefined" ? window.innerHeight : 900;
  const rows = width ? layout(ratios, width, gap, viewH) : [];
  return (
    <div ref={ref} className="feature justified">
      {rows.map((row, ri) => (
        <div key={ri} className="feature-row" style={{ gap }}>
          {row.items.map((i) => render(i, Math.floor(ratios[i] * row.height)))}
        </div>
      ))}
    </div>
  );
}

interface Row {
  items: number[];
  height: number;
}

/** Every way to cut 0..n into consecutive non-empty runs. */
function splits(n: number): number[][][] {
  if (n === 0) return [[]];
  const out: number[][][] = [];
  for (let k = 1; k <= n; k++) {
    const head = Array.from({ length: k }, (_, i) => i);
    for (const rest of splits(n - k)) out.push([head, ...rest.map((r) => r.map((i) => i + k))]);
  }
  return out;
}

/** Pictures average at most this wide, as the large previews always were. */
const MAX_ITEM_W = 720;

export function layout(ratios: number[], width: number, gap: number, viewH: number): Row[] {
  const maxH = viewH * 0.75;
  const target = Math.min(maxH, Math.max(320, viewH * 0.6));
  let best: { rows: Row[]; score: number } | null = null;
  for (const cut of splits(ratios.length)) {
    let score = 0;
    const rows = cut.map((items) => {
      const sum = items.reduce((s, i) => s + ratios[i], 0);
      const fill = (width - gap * (items.length - 1)) / sum;
      const cap = Math.min(maxH, (MAX_ITEM_W * items.length) / sum);
      const height = Math.min(fill, cap);
      // Rows far from the target height cost (more the further off); a row
      // that stops short of the width (capped) costs a little for the
      // empty space.
      score += Math.log(height / target) ** 2 + (fill > cap ? 0.5 * Math.log(fill / cap) : 0);
      return { items, height };
    });
    if (!best || score < best.score - 1e-9) best = { rows, score };
  }
  return best?.rows ?? [];
}
