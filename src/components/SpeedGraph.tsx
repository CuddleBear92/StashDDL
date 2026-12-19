import { useContext, useEffect, useRef } from "react";
import { MotionPaused, useReducedMotion } from "../lib/uiMotion";

/**
 * A live network graph: the last couple of minutes of speed, one sample a
 * second, scrolling smoothly to the left as new samples come in, with the
 * scale easing to fit. Drawn in the accent colour behind whatever sits on
 * top of it.
 */
export function SpeedGraph({ history, className, faint }: { history: number[]; className?: string; faint?: boolean }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const paused = useContext(MotionPaused);
  const reduced = useReducedMotion();
  const data = useRef<{ values: number[]; at: number }>({ values: [], at: 0 });
  const wake = useRef<() => void>(() => {});

  // A full history can shift even when its newest value stays the same.
  useEffect(() => {
    data.current = { values: history.slice(), at: performance.now() };
    wake.current();
  }, [history]);

  useEffect(() => {
    const c = canvas.current;
    // Leave the current canvas bitmap alone, even while samples arrive.
    if (!c || paused) return;
    const ctx = c.getContext("2d");
    if (!ctx) return;
    const accent = getComputedStyle(c).getPropertyValue("--accent").trim() || "#ec4899";
    let w = 0;
    let h = 0;
    const fit = () => {
      const r = c.getBoundingClientRect();
      const dpr = window.devicePixelRatio || 1;
      w = r.width;
      h = r.height;
      c.width = Math.max(1, Math.round(w * dpr));
      c.height = Math.max(1, Math.round(h * dpr));
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      start();
    };
    let scale = 0;
    let frame = 0;
    let idle = false;
    const draw = (now: number) => {
      frame = 0;
      const { values, at } = data.current;
      // Samples shown: one more than fits, so the left edge stays filled
      // while it scrolls.
      const slots = 60;
      const step = w / (slots - 1);
      // Averaged over a few seconds: downloads come in bursts, and the
      // raw second-by-second readings make a comb of spikes.
      const shown = smooth(values).slice(-(slots + 1));
      const top = Math.max(1, ...shown) * 1.2;
      scale = reduced || scale === 0 ? top : scale + (top - scale) * 0.08;
      const p = reduced ? 1 : Math.min(1, (now - at) / 1000);
      ctx.clearRect(0, 0, w, h);
      // Grid.
      ctx.strokeStyle = "rgba(255,255,255,0.05)";
      ctx.lineWidth = 1;
      for (let i = 1; i < 4; i++) {
        const y = Math.round((h * i) / 4) + 0.5;
        ctx.beginPath();
        ctx.moveTo(0, y);
        ctx.lineTo(w, y);
        ctx.stroke();
      }
      if (shown.length >= 2) {
        const pts = shown.map((v, i) => [w - (shown.length - 1 - i) * step + (1 - p) * step, h - (v / scale) * (h - 4)] as const);
        const path = new Path2D();
        path.moveTo(pts[0][0], pts[0][1]);
        for (let i = 1; i < pts.length; i++) {
          const [x0, y0] = pts[i - 1];
          const [x1, y1] = pts[i];
          const mx = (x0 + x1) / 2;
          path.bezierCurveTo(mx, y0, mx, y1, x1, y1);
        }
        const area = new Path2D(path);
        area.lineTo(pts[pts.length - 1][0], h);
        area.lineTo(pts[0][0], h);
        area.closePath();
        const g = ctx.createLinearGradient(0, 0, 0, h);
        g.addColorStop(0, hexA(accent, faint ? 0.28 : 0.55));
        g.addColorStop(1, hexA(accent, 0.02));
        ctx.fillStyle = g;
        ctx.fill(area);
        ctx.save();
        ctx.strokeStyle = hexA(accent, faint ? 0.6 : 1);
        ctx.lineWidth = faint ? 1.2 : 2;
        ctx.shadowColor = accent;
        ctx.shadowBlur = faint ? 0 : 8;
        ctx.stroke(path);
        ctx.restore();
      }
      // Still while nothing moves: all quiet and the scale settled.
      const still = p >= 1 && Math.abs(top - scale) < top * 0.01;
      idle = still;
      if (!still) frame = requestAnimationFrame(draw);
    };
    const start = () => {
      if (!frame) frame = requestAnimationFrame(draw);
    };
    wake.current = () => {
      if (idle || !frame) start();
    };
    const ro = new ResizeObserver(fit);
    ro.observe(c);
    fit();
    return () => {
      ro.disconnect();
      if (frame) cancelAnimationFrame(frame);
      wake.current = () => {};
    };
  }, [faint, paused, reduced]);

  return <canvas ref={canvas} className={`speed-graph${className ? ` ${className}` : ""}`} aria-hidden />;
}

/** Each sample averaged with the ones around it (weighted to itself). */
function smooth(v: number[]): number[] {
  const w = [1, 2, 3, 2, 1];
  return v.map((_, i) => {
    let sum = 0;
    let n = 0;
    for (let k = -2; k <= 2; k++) {
      const x = v[i + k];
      if (x == null) continue;
      sum += x * w[k + 2];
      n += w[k + 2];
    }
    return sum / n;
  });
}

/** A CSS colour (hex) with an alpha. */
function hexA(color: string, a: number): string {
  const m = /^#([0-9a-f]{6})$/i.exec(color);
  if (!m) return color;
  const n = parseInt(m[1], 16);
  return `rgba(${n >> 16},${(n >> 8) & 255},${n & 255},${a})`;
}
