"""Compare two gallery-dl versions for the extractors StashDDL follows.

Writes a Markdown report (the pull request's body) and the full upstream
diff of the followed files, and prints changed=true|false for
$GITHUB_OUTPUT.

    python report.py <config.json> <old snapshot> <new snapshot>
                     <old package dir> <new package dir> <report.md> <full.diff>
"""
import difflib
import json
import os
import sys

BODY_LIMIT = 60000  # GitHub allows 65536 characters in a pull request body


def flat(v, path=""):
    if isinstance(v, dict):
        out = {}
        for k, x in v.items():
            out.update(flat(x, f"{path}.{k}" if path else k))
        return out
    return {path: v}


def read(path):
    try:
        with open(path, encoding="utf-8") as f:
            return f.read().splitlines(keepends=True)
    except FileNotFoundError:
        return None


def main(config_path, old_snap, new_snap, old_dir, new_dir, report_path, diff_path):
    with open(config_path, encoding="utf-8") as f:
        config = json.load(f)
    with open(old_snap, encoding="utf-8") as f:
        old = json.load(f)
    with open(new_snap, encoding="utf-8") as f:
        new = json.load(f)

    # Facts that changed, per module.
    facts = {}
    for mod in config["modules"]:
        oc = old["modules"].get(mod, {})
        nc = new["modules"].get(mod, {})
        rows = []
        # A whole extractor added or removed: one line with its site and URLs.
        for cname in sorted(set(oc) ^ set(nc)):
            c = nc.get(cname) or oc.get(cname)
            what = {"root": c.get("root"), "pattern": c.get("pattern")} if isinstance(c, dict) else c
            rows.append((cname, "∅" if cname in nc else what, what if cname in nc else "∅"))
        a = flat({k: v for k, v in oc.items() if k in nc})
        b = flat({k: v for k, v in nc.items() if k in oc})
        for k in sorted(set(a) | set(b)):
            x, y = a.get(k, "∅"), b.get(k, "∅")
            # Attributes newer gallery-dl versions define with their default.
            if x != y and not (x in ("∅", None) and y in (0, 0.0, "", False, None)):
                rows.append((k, x, y))
        if rows:
            facts[mod] = rows
    agents = [
        (k, old["userAgents"].get(k), v)
        for k, v in new["userAgents"].items()
        if old["userAgents"].get(k) != v and k != "USERAGENT_GALLERYDL"
    ]

    # The followed files' code.
    files = [f"gallery_dl/extractor/{m}.py" for m in config["modules"]] + config.get("alsoDiff", [])
    diffs = {}
    for rel in files:
        a = read(os.path.join(old_dir, rel))
        b = read(os.path.join(new_dir, rel))
        if a == b:
            continue
        d = "".join(difflib.unified_diff(
            a or [], b or [],
            f"{old['version']}/{rel}" if a is not None else "/dev/null",
            f"{new['version']}/{rel}" if b is not None else "/dev/null",
        ))
        diffs[rel] = d

    module_changed = bool(facts) or any(r not in config.get("alsoDiff", []) for r in diffs)
    with open(diff_path, "w", encoding="utf-8") as f:
        f.write("".join(diffs.values()))

    ov, nv = old["version"], new["version"]
    out = [
        f"gallery-dl {ov} → {nv} changed extractors StashDDL follows.",
        "",
        f"Release notes: https://github.com/mikf/gallery-dl/releases/tag/v{nv}",
        "",
        "> gallery-dl is GPL-2.0 and StashDDL is MIT: port the **facts** (hosts, endpoints, "
        "parameters, headers, pacing) in our own code, never its code. "
        "Merging this pull request records "
        f"{nv} as reviewed (`tools/gallery-dl-sync/config.json`, `snapshot.json`).",
        "",
    ]
    if facts or agents:
        out += ["## Facts that changed", ""]
        for mod, rows in facts.items():
            out += [f"### {mod}", "", "| Setting | Before | After |", "|---|---|---|"]
            for k, a, b in rows:
                cell = lambda v: "`" + json.dumps(v, ensure_ascii=False).replace("|", "\\|")[:300] + "`"
                out.append(f"| `{k}` | {cell(a)} | {cell(b)} |")
            out.append("")
        if agents:
            out += ["### Browser User-Agents", ""]
            for k, a, b in agents:
                out.append(f"- `{k}`: `{a}` → `{b}`")
            out.append("")
    if diffs:
        out += ["## Checklist", ""]
        for rel, d in diffs.items():
            mod = os.path.basename(rel)[:-3]
            ours = ", ".join(f"`{p}`" for p in config["modules"].get(mod, [])) or "base class: affects all"
            n = sum(1 for l in d.splitlines() if l[:1] in "+-" and l[:3] not in ("+++", "---"))
            out.append(f"- [ ] `{rel}` ({n} lines changed) → check {ours}")
        out += ["", "## Upstream changes", ""]
        used = len("\n".join(out))
        for rel, d in diffs.items():
            block = f"<details><summary><code>{rel}</code></summary>\n\n```diff\n{d}```\n\n</details>\n"
            if used + len(block) > BODY_LIMIT:
                out.append(f"- `{rel}`: too long to show here; see the workflow run's `gallery-dl-diff` artifact.")
                continue
            out.append(block)
            used += len(block)
    with open(report_path, "w", encoding="utf-8") as f:
        f.write("\n".join(out) + "\n")
    print("changed=" + ("true" if module_changed or agents else "false"))


if __name__ == "__main__":
    main(*sys.argv[1:8])
