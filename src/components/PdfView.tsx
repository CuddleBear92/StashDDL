import { useEffect, useMemo, useRef, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { extractPdfImages } from "../lib/pdfImages";
import { notify } from "./Toasts";
import type { PDFDocumentLoadingTask, PDFDocumentProxy, RenderTask } from "pdfjs-dist";

/** pdf.js, loaded the first time a PDF is shown (it's large). */
let lib: Promise<typeof import("pdfjs-dist")> | null = null;
function pdfjs() {
  lib ??= Promise.all([import("pdfjs-dist"), import("pdfjs-dist/build/pdf.worker.min.mjs?url")]).then(([m, w]) => {
    m.GlobalWorkerOptions.workerSrc = w.default;
    return m;
  });
  return lib;
}

export type PdfMode = "page" | "scroll";

/** A PDF in the media viewer: one page at a time, fitted to the window
 *  like a picture ("page"), or every page under each other at the window's
 *  width ("scroll"). `page` is 1-based; scrolling reports the page in view. */
export function PdfView({
  url,
  exportId,
  mode,
  page,
  onPage,
  onPages,
  onError,
}: {
  url: string;
  exportId?: number;
  mode: PdfMode;
  page: number;
  onPage: (n: number) => void;
  onPages: (n: number) => void;
  onError: () => void;
}) {
  const [doc, setDoc] = useState<PDFDocumentProxy | null>(null);
  useEffect(() => {
    let gone = false;
    let task: PDFDocumentLoadingTask | null = null;
    setDoc(null);
    void pdfjs()
      .then((m) => {
        if (gone) return null;
        task = m.getDocument({ url });
        return task.promise;
      })
      .then((d) => {
        if (!d || gone) return;
        setDoc(d);
        onPages(d.numPages);
      })
      .catch(() => !gone && onError());
    return () => {
      gone = true;
      void task?.destroy();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [url]);
  const running = useRef<AbortController | null>(null);
  const [progress, setProgress] = useState<string | null>(null);
  useEffect(() => () => running.current?.abort(), []);
  const extract = async () => {
    if (exportId == null || running.current) return;
    const controller = new AbortController();
    running.current = controller;
    const { signal } = controller;
    setProgress("Choose an output folder…");
    try {
      const folder = await open({ multiple: false, directory: true, title: "Choose PDF image output folder" });
      if (typeof folder !== "string" || signal.aborted) return;
      setProgress("Preparing image extraction…");
      const result = await extractPdfImages(await pdfjs(), url, exportId, folder, signal, (current, pages, saved) => {
        if (!signal.aborted) setProgress(`Page ${current} of ${pages} · ${saved} saved`);
      });
      const skipped = result.skipped ? ` ${result.skipped} unsupported or unreadable image${result.skipped === 1 ? " was" : "s were"} skipped.` : "";
      if (result.saved) notify(`${result.canceled ? "Stopped after exporting" : "Exported"} ${result.saved} image${result.saved === 1 ? "" : "s"} to ${folder}.${skipped}`);
      else if (!result.canceled) notify(result.skipped ? `No supported embedded images found.${skipped}` : "This PDF contains no embedded raster images.");
    } catch (err) {
      if (!signal.aborted) notify(String(err), "err");
    } finally {
      running.current = null;
      setProgress(null);
    }
  };
  const body = !doc ? <div className="muted pdf-loading">Loading the PDF…</div>
    : mode === "page" ? <OnePage doc={doc} page={page} /> : <AllPages doc={doc} page={page} onPage={onPage} />;
  if (exportId == null) return body;
  return (
    <div className="pdf-with-tools">
      <div className="pdf-image-tools" onClick={(event) => event.stopPropagation()}>
        <button type="button" className="btn" disabled={progress !== null} onClick={() => void extract()}>Extract images…</button>
        {progress && <><span className="muted small" role="status">{progress}</span>
          <button type="button" className="btn" onClick={() => running.current?.abort()}>Cancel</button></>}
      </div>
      {body}
    </div>
  );
}

/** Cancel a pending page lookup or active canvas render on cleanup. */
function renderPage(
  doc: PDFDocumentProxy,
  n: number,
  canvas: HTMLCanvasElement,
  fit: (w: number, h: number) => number,
  onDone?: () => void,
) {
  let task: RenderTask | null = null;
  let gone = false;
  void doc.getPage(n).then((p) => {
    if (gone) return;
    const base = p.getViewport({ scale: 1 });
    const scale = fit(base.width, base.height);
    const dpr = window.devicePixelRatio || 1;
    const vp = p.getViewport({ scale: scale * dpr });
    canvas.width = Math.floor(vp.width);
    canvas.height = Math.floor(vp.height);
    canvas.style.width = `${Math.floor(vp.width / dpr)}px`;
    canvas.style.height = `${Math.floor(vp.height / dpr)}px`;
    task = p.render({ canvas, viewport: vp });
    return task.promise.then(() => { if (!gone) onDone?.(); });
  }).catch(() => {});
  return () => {
    gone = true;
    task?.cancel();
  };
}

/** The size of an element, followed as the window changes. */
function useSize(ref: React.RefObject<HTMLElement | null>) {
  const [size, setSize] = useState({ w: 0, h: 0 });
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const ro = new ResizeObserver(() => setSize({ w: el.clientWidth, h: el.clientHeight }));
    ro.observe(el);
    return () => ro.disconnect();
  }, [ref]);
  return size;
}

/** Cache only nearby pages, with a separate limit for large HiDPI canvases. */
const MAX_PAGE_STILLS = 5;
const MAX_CACHED_PIXELS = 12_000_000; // ~48 MB of pixel data

function rememberPage(cache: Map<number, HTMLCanvasElement>, n: number, still: HTMLCanvasElement) {
  const pixels = (c: HTMLCanvasElement) => c.width * c.height;
  if (pixels(still) > MAX_CACHED_PIXELS) return;
  cache.delete(n);
  cache.set(n, still);
  while (cache.size > MAX_PAGE_STILLS || [...cache.values()].reduce((sum, c) => sum + pixels(c), 0) > MAX_CACHED_PIXELS) {
    const oldest = cache.keys().next().value;
    if (oldest === undefined) break;
    cache.delete(oldest);
  }
}

function OnePage({ doc, page }: { doc: PDFDocumentProxy; page: number }) {
  const box = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const { w, h } = useSize(box);
  const dpr = window.devicePixelRatio || 1;
  const cache = useMemo(() => new Map<number, HTMLCanvasElement>(), [doc, w, h, dpr]);
  const previous = useRef(page);
  useEffect(() => {
    const c = canvas.current;
    if (!c || !w || !h) return;
    const n = Math.min(Math.max(1, page), doc.numPages);
    const direction = n >= previous.current ? 1 : -1;
    previous.current = n;
    const fit = (pw: number, ph: number) => Math.min(w / pw, h / ph);
    let cancel = () => {};
    let timer: ReturnType<typeof setTimeout> | undefined;
    let gone = false;
    const neighbors = [n + direction, n - direction].filter((p) => p >= 1 && p <= doc.numPages && !cache.has(p));
    const preload = () => {
      const p = neighbors.shift();
      if (gone || p === undefined) return;
      const still = document.createElement("canvas");
      cancel = renderPage(doc, p, still, fit, () => {
        rememberPage(cache, p, still);
        preload();
      });
    };
    const show = (still: HTMLCanvasElement) => {
      // Leave the previous image visible until the requested draw is ready.
      c.width = still.width;
      c.height = still.height;
      c.style.width = still.style.width;
      c.style.height = still.style.height;
      c.getContext("2d")?.drawImage(still, 0, 0);
      rememberPage(cache, n, still);
      timer = setTimeout(preload, 80);
    };
    const ready = cache.get(n);
    if (ready) show(ready);
    else {
      const still = document.createElement("canvas");
      cancel = renderPage(doc, n, still, fit, () => show(still));
    }
    return () => {
      gone = true;
      clearTimeout(timer);
      cancel();
    };
  }, [doc, page, w, h, cache]);
  return (
    <div className="pdf-page-box" ref={box}>
      <canvas ref={canvas} className="pdf-page" />
    </div>
  );
}

function AllPages({ doc, page, onPage }: { doc: PDFDocumentProxy; page: number; onPage: (n: number) => void }) {
  const box = useRef<HTMLDivElement>(null);
  const { w } = useSize(box);
  const width = Math.min(w - 24, 1400);
  // The page in view (the one crossing the middle) is reported; a page
  // asked for from outside (keys) is scrolled to.
  const shown = useRef(page);
  useEffect(() => {
    const el = box.current;
    if (!el) return;
    const onScroll = () => {
      const mid = el.scrollTop + el.clientHeight / 2;
      const kids = Array.from(el.children) as HTMLElement[];
      const i = kids.findIndex((k) => k.offsetTop + k.offsetHeight > mid);
      const n = (i < 0 ? kids.length - 1 : i) + 1;
      if (n !== shown.current) {
        shown.current = n;
        onPage(n);
      }
    };
    el.addEventListener("scroll", onScroll, { passive: true });
    return () => el.removeEventListener("scroll", onScroll);
  }, [onPage]);
  useEffect(() => {
    if (page === shown.current) return;
    shown.current = page;
    (box.current?.children[page - 1] as HTMLElement | undefined)?.scrollIntoView({ block: "start" });
  }, [page]);
  return (
    <div className="pdf-scroll" ref={box} onClick={(e) => e.stopPropagation()}>
      {width > 0 && Array.from({ length: doc.numPages }, (_, i) => <LazyPage key={i} doc={doc} n={i + 1} width={width} root={box} />)}
    </div>
  );
}

/** A page drawn once it comes near the view (long PDFs stay light). */
function LazyPage({ doc, n, width, root }: { doc: PDFDocumentProxy; n: number; width: number; root: React.RefObject<HTMLDivElement | null> }) {
  const holder = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const [near, setNear] = useState(false);
  const [ratio, setRatio] = useState(1.414);
  useEffect(() => {
    void doc.getPage(n).then((p) => {
      const v = p.getViewport({ scale: 1 });
      setRatio(v.height / v.width);
    });
  }, [doc, n]);
  useEffect(() => {
    const el = holder.current;
    if (!el) return;
    const io = new IntersectionObserver(([e]) => setNear(e.isIntersecting), { root: root.current, rootMargin: "150% 0px" });
    io.observe(el);
    return () => io.disconnect();
  }, [root]);
  useEffect(() => {
    const c = canvas.current;
    if (!near || !c) return;
    return renderPage(doc, n, c, (pw) => width / pw);
  }, [near, doc, n, width]);
  return (
    <div className="pdf-scroll-page" ref={holder} style={{ width, height: Math.round(width * ratio) }}>
      {near && <canvas ref={canvas} className="pdf-page" />}
    </div>
  );
}
