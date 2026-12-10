# gallery-dl sync

StashDDL takes facts from [gallery-dl](https://github.com/mikf/gallery-dl)
for the sites and hosts it shares with it: hosts, API endpoints, query
parameters, User-Agent and Referer rules, request pacing, URL patterns.
gallery-dl is GPL-2.0 and StashDDL is MIT, so **never copy or translate its
code**: read what changed and write our own.

## What runs

`.github/workflows/gallery-dl-sync.yml`, on the 3rd of each month (or by hand
from the Actions tab, optionally with a version):

1. Reads `version` from `config.json` (the gallery-dl version last reviewed)
   and the newest version on PyPI. Same version, or a pull request branch
   `gallery-dl-sync/<version>` already exists: stops.
2. Downloads both versions and runs `snapshot.py` on each. It writes the
   facts of each extractor in `config.json`'s `modules` as JSON. A subclass
   lists only what differs from its parent, and version numbers inside
   User-Agents read `{version}`, so a new release alone changes nothing.
3. `report.py` compares the two snapshots and diffs the extractors' files
   (plus `alsoDiff`, the base class). Nothing StashDDL follows changed: stops.
4. Otherwise it opens a pull request: the facts that changed as tables, a
   checklist of the files to check on our side, and the upstream diff (the
   whole diff is also kept as the run's `gallery-dl-diff` artifact). The pull
   request only updates `config.json`'s version and `snapshot.json`.

Port what matters by hand on that branch or another, then merge it: that
records the version as reviewed. Close it unmerged and the next run compares
from the same old version again (with a new branch name once there's a newer
release).

## Changing what's followed

Add or remove a gallery-dl module name under `modules` in `config.json`, with
the StashDDL files it maps to (shown in the checklist), then refresh the
snapshot for the reviewed version:

```bash
pip download --no-deps --only-binary :all: -d /tmp/gdl-wheel "gallery-dl==$(python -c 'import json; print(json.load(open("tools/gallery-dl-sync/config.json"))["version"])')"
python -m zipfile -e /tmp/gdl-wheel/gallery_dl-*.whl /tmp/gdl-pkg
python -I tools/gallery-dl-sync/snapshot.py /tmp/gdl-pkg tools/gallery-dl-sync/config.json tools/gallery-dl-sync/snapshot.json
```

## Repository setting

Opening the pull request needs Settings → Actions → General → Workflow
permissions → "Allow GitHub Actions to create and approve pull requests".
Pull requests opened by the workflow's token don't start the CI workflow
themselves; push a commit to the branch (or close and reopen it) to run CI.
