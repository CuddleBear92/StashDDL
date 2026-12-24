/** Explicit numbered volumes, never ordinary stand-alone archives. */
export function splitPart(name: string) {
  const rar = /^(.+)\.part(\d+)\.rar$/i.exec(name);
  const numbered = /^(.+)\.(zip|7z)\.(\d+)$/i.exec(name);
  const spanned = /^(.+)\.z(\d{2})$/i.exec(name);
  const stem = rar?.[1] ?? numbered?.[1] ?? spanned?.[1];
  const ext = rar ? "rar" : numbered?.[2].toLowerCase() ?? (spanned ? "z" : undefined);
  const number = Number(rar?.[2] ?? numbered?.[3] ?? spanned?.[2]);
  if (!stem || !ext || !Number.isSafeInteger(number) || number < 1 || number > 0xffffffff) return undefined;
  return { stem, ext, key: `${stem.toLowerCase()}.${ext}`, number };
}

export function groupSplitParts<T>(items: T[], name: (item: T) => string, knownNames: string[] = items.map(name)) {
  const groups = new Map<string, { stem: string; ext: string; parts: Map<number, T[]> }>();
  const plain: T[] = [];
  const spans = new Map<string, number>();
  for (const n of knownNames) {
    const p = splitPart(n);
    if (p?.ext === "z") spans.set(p.key, Math.max(p.number, spans.get(p.key) ?? 0));
  }
  for (const item of items) {
    const n = name(item);
    let part = splitPart(n);
    const terminal = /^(.*)\.zip$/i.exec(n);
    if (!part && terminal) {
      const key = `${terminal[1].toLowerCase()}.z`;
      const last = spans.get(key);
      if (last) part = { stem: terminal[1], ext: "z", key, number: last + 1 };
    }
    if (!part) { plain.push(item); continue; }
    let group = groups.get(part.key);
    if (!group) {
      group = { stem: part.stem, ext: part.ext, parts: new Map() };
      groups.set(part.key, group);
    }
    const copies = group.parts.get(part.number) ?? [];
    copies.push(item);
    group.parts.set(part.number, copies);
  }
  return { plain, groups };
}
