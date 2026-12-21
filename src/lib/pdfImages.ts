import { invoke } from "@tauri-apps/api/core";
import type { PDFPageProxy } from "pdfjs-dist";

type PdfJs = typeof import("pdfjs-dist");
type Raster = { width: number; height: number; kind: number; data?: Uint8Array; ref?: string };
type Box = { x: number; y: number; w: number; h: number };
const MAX_PIXELS = 24_000_000;

function getRaster(page: PDFPageProxy, id: string, signal: AbortSignal): Promise<Raster | null> {
  const objects = id.startsWith("g_") ? page.commonObjs : page.objs;
  return abortable(new Promise<Raster | null>((resolve) => objects.get(id, resolve)), signal);
}

function abortable<T>(work: Promise<T>, signal: AbortSignal): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const abort = () => reject(signal.reason);
    const cleanup = () => signal.removeEventListener("abort", abort);
    if (signal.aborted) abort();
    else signal.addEventListener("abort", abort, { once: true });
    void work.then((value) => { cleanup(); resolve(value); }, (error) => { cleanup(); reject(error); });
  });
}

function encode(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result).split(",", 2)[1]);
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(blob);
  });
}

export async function extractPdfImages(lib: PdfJs, url: string, id: number, folder: string, signal: AbortSignal,
  report: (page: number, pages: number, saved: number) => void,
) {
  let load: ReturnType<PdfJs["getDocument"]> | undefined;
  let ticket: number | undefined;
  let saved = 0, skipped = 0;
  const seen = new Set<string>();
  try {
    ticket = await invoke<number>("begin_pdf_image_export", { id, folder });
    signal.throwIfAborted();
    load = lib.getDocument({ url, isOffscreenCanvasSupported: false, isImageDecoderSupported: false,
      stopAtErrors: true });
    const doc = await abortable(load.promise, signal);
    for (let n = 1; n <= doc.numPages; n++) {
      signal.throwIfAborted();
      report(n, doc.numPages, saved);
      const page = await abortable(doc.getPage(n), signal);
      try {
        const { fnArray, argsArray } = await abortable(page.getOperatorList({ annotationMode: lib.AnnotationMode.DISABLE }), signal);
        let number = 0;
        const write = async (raster: Raster | null, region?: Box, fallbackId?: string) => {
          signal.throwIfAborted();
          if (!raster) { skipped++; return; }
          const key = raster.ref ?? fallbackId;
          if (key && !region && seen.has(key)) return;
          const width = region?.w ?? raster.width, height = region?.h ?? raster.height;
          number++;
          const image = { page: n, number, width, height, sourceRef: region ? undefined : raster.ref };
          if (!image.sourceRef || !(await invoke<boolean>("save_pdf_image", { ticket, image }))) {
            if (width * height > MAX_PIXELS) { skipped++; return; }
            const raw = raster.data;
            if (!raw || ![lib.ImageKind.GRAYSCALE_1BPP, lib.ImageKind.RGB_24BPP, lib.ImageKind.RGBA_32BPP].includes(raster.kind)
              || raw.byteLength > 96 * 1024 * 1024) { skipped++; return; }
            const data = await abortable(encode(new Blob([new Uint8Array(raw)])), signal);
            signal.throwIfAborted();
            const written = await invoke<boolean>("save_pdf_image", { ticket, image: { ...image,
              raster: { width: raster.width, height: raster.height, x: region?.x ?? 0, y: region?.y ?? 0, kind: raster.kind, data },
            } });
            if (!written) { skipped++; return; }
          }
          if (key && !region) seen.add(key);
          saved++;
          report(n, doc.numPages, saved);
        };
        for (let i = 0; i < fnArray.length; i++) {
          signal.throwIfAborted();
          const op = fnArray[i], args = argsArray[i];
          if (op === lib.OPS.paintImageXObject || op === lib.OPS.paintImageXObjectRepeat) {
            const obj = args[0] as string;
            if (seen.has(obj)) continue;
            const raster = await getRaster(page, obj, signal).catch((error) => {
              if (signal.aborted) throw error;
              return null;
            });
            await write(raster, undefined, obj);
            if (raster) seen.add(obj);
          } else if (op === lib.OPS.paintInlineImageXObject) {
            await write(args[0]);
          } else if (op === lib.OPS.paintInlineImageXObjectGroup) {
            for (const box of args[1] as Box[]) await write(args[0], box);
          } else if ([lib.OPS.paintImageMaskXObject, lib.OPS.paintImageMaskXObjectGroup,
            lib.OPS.paintImageMaskXObjectRepeat].includes(op)) {
            skipped++; // Stencil masks alone aren't standalone pictures.
          }
        }
      } finally {
        page.cleanup();
      }
    }
    return { saved, skipped, canceled: false };
  } catch (error) {
    if (signal.aborted) return { saved, skipped, canceled: true };
    if (error instanceof lib.PasswordException) throw new Error("This PDF is encrypted; images were not extracted");
    throw new Error(saved ? `Stopped after exporting ${saved} image${saved === 1 ? "" : "s"}: ${String(error)}` : String(error));
  } finally {
    if (ticket !== undefined) await invoke("end_pdf_image_export", { ticket }).catch(() => {});
    await load?.destroy().catch(() => {});
  }
}
