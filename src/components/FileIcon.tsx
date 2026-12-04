import { kindFromName } from "../lib/media";

const ARCHIVES = new Set(["zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz", "zst", "cbz", "cbr"]);

export function isArchive(name: string): boolean {
  return ARCHIVES.has(extOf(name));
}

function extOf(name: string): string {
  const i = name.lastIndexOf(".");
  return i > 0 ? name.slice(i + 1).toLowerCase() : "";
}

/** A box with a zipper down the middle: any archive (zip, rar, 7z, …). */
export function ArchiveGlyph({ size = 18 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6" aria-hidden>
      <rect x="4" y="3" width="16" height="18" rx="2.5" />
      <path d="M12 3v2m0 2v2m0 2v2" strokeLinecap="round" />
      <rect x="10" y="13" width="4" height="5" rx="1" />
      <path d="M12 15.5v1" strokeLinecap="round" />
    </svg>
  );
}

/** A folder: an archive that was extracted. */
export function FolderGlyph({ size = 18 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6" aria-hidden>
      <path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z" strokeLinejoin="round" />
    </svg>
  );
}

function DocGlyph({ size }: { size: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6" aria-hidden>
      <path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z" strokeLinejoin="round" />
      <path d="M14 3v5h5" strokeLinejoin="round" />
    </svg>
  );
}

/** The big icon on a gallery tile for a file with no picture. */
export function FileIcon({ name, kind = kindFromName(name) }: { name: string; kind?: string }) {
  if (kind === "video") return <span className="file-icon">▶</span>;
  if (kind === "audio") return <span className="file-icon">♪</span>;
  const ext = extOf(name);
  const archive = ARCHIVES.has(ext);
  return (
    <span className={`file-icon file-glyph${archive ? " archive" : ""}`}>
      {archive ? <ArchiveGlyph size={60} /> : <DocGlyph size={60} />}
      {ext && ext.length <= 5 && <span className="file-ext">{ext.toUpperCase()}</span>}
    </span>
  );
}
