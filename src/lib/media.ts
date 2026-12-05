import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { thumbHashToDataURL } from "thumbhash";
import type { MediaKind } from "./api";

/** Route a remote image through the Rust disk cache (thumb:// protocol). */
export function cached(url: string | null | undefined): string | undefined {
  if (!url) return undefined;
  return convertFileSrc(url, "thumb");
}

let mediaBases: string[] = [""];

/** With a proxy set, remote pictures and videos the webview shows are
 * streamed through the app (the webview's own connections don't use it). */
let throughApp = false;
export function setRemoteThroughApp(on: boolean) {
  throughApp = on;
}

/** The URL to load a remote file from in the webview. */
export function remote(url: string): string;
export function remote(url: string | null | undefined): string | undefined;
export function remote(url: string | null | undefined): string | undefined {
  if (!url) return url ?? undefined;
  if (!throughApp || !/^https?:\/\//.test(url) || url.startsWith("http://127.0.0.1")) return url;
  return `${mediaBases[0]}/r/${encodeURIComponent(url)}`;
}

/** Fetch the local playback server's addresses; call once before rendering. */
export async function initMediaBase(): Promise<void> {
  try {
    const bases = await invoke<string[]>("media_base");
    mediaBases = bases.length ? bases : [""];
  } catch {
    mediaBases = [""];
  }
}

/**
 * URL that streams a finished download from disk via the local media server.
 * The server listens on several ports and files are spread across them: the
 * webview keeps only a handful of connections open per port, and each playing
 * video holds one, so one port would stall the rest.
 */
export function localSrc(downloadId: number): string {
  return `${mediaBases[downloadId % mediaBases.length]}/${downloadId}`;
}

/** A library file's thumbnail: the file itself, or Hydrus's thumbnail when only Hydrus has it. */
export function thumbSrc(downloadId: number): string {
  return `${mediaBases[downloadId % mediaBases.length]}/t/${downloadId}`;
}

/** URL that streams a file extracted from an archive (by the archive's
 * library id and the file's path inside its folder). */
export function extractedSrc(archiveId: number, relPath: string): string {
  return `${mediaBases[archiveId % mediaBases.length]}/x/${archiveId}/${encodeURIComponent(relPath)}`;
}

export function kindFromName(name: string): MediaKind {
  const ext = name.split(".").pop()?.toLowerCase() ?? "";
  if (["jpg", "jpeg", "png", "gif", "webp", "avif", "bmp", "jfif"].includes(ext)) return "image";
  if (["mp4", "m4v", "webm", "mov", "mkv"].includes(ext)) return "video";
  if (["mp3", "m4a", "wav", "flac", "ogg", "opus", "aac"].includes(ext)) return "audio";
  return "other";
}

const hashCache = new Map<string, string>();

/** Decode a base64 ThumbHash into a tiny data: URL placeholder. */
export function thumbhashUrl(hash: string | null | undefined): string | undefined {
  if (!hash) return undefined;
  const hit = hashCache.get(hash);
  if (hit) return hit;
  try {
    const bytes = Uint8Array.from(atob(hash), (c) => c.charCodeAt(0));
    const url = thumbHashToDataURL(bytes);
    hashCache.set(hash, url);
    return url;
  } catch {
    return undefined;
  }
}

export function formatBytes(n: number | null | undefined): string {
  if (n == null) return "?";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  let v = n;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v.toFixed(v >= 100 || i === 0 ? 0 : 1)} ${units[i]}`;
}

export function formatDate(ts: number): string {
  if (!ts) return "—";
  return new Date(ts * 1000).toLocaleDateString(undefined, { year: "numeric", month: "short", day: "numeric" });
}

export function formatRelative(ts: number): string {
  if (!ts) return "never";
  const diff = Date.now() / 1000 - ts;
  if (diff < 60) return "just now";
  if (diff < 3600) return `${Math.floor(diff / 60)} min ago`;
  if (diff < 86400) return `${Math.floor(diff / 3600)} h ago`;
  if (diff < 86400 * 30) return `${Math.floor(diff / 86400)} d ago`;
  return formatDate(ts);
}

export function formatDuration(ms: number | null | undefined): string | null {
  if (!ms) return null;
  const s = Math.round(ms / 1000);
  const m = Math.floor(s / 60);
  const h = Math.floor(m / 60);
  const pad = (x: number) => String(x).padStart(2, "0");
  return h > 0 ? `${h}:${pad(m % 60)}:${pad(s % 60)}` : `${m}:${pad(s % 60)}`;
}
