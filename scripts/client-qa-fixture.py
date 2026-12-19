#!/usr/bin/env python3
"""Disposable Linux Testing client data for #163/#183 (no accounts needed)."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import tempfile
import time

PREFIX = "stashddl-client-qa-"
MEDIA = {
    "initial": [("qa-blue.png", "blue", "kemono", "patreon", "1001")],
    "late": [
        ("qa-yellow.png", "yellow", "pawchive", "patreon", "1002"),
        ("qa-purple.mp4", "purple", "pawchive", "patreon", "1003"),
    ],
    "booru": [
        ("qa-green.png", "green", "kemono", "booru", "booru-danbooru-901"),
        ("qa-orange.png", "orange", "kemono", "booru", "booru-danbooru-902"),
    ],
}


def database(root):
    old = root / "StashDDL-data" / "stashddl.db"
    new = root / "Argonaut-data" / "argonaut.db"
    if old.exists() and new.exists():
        raise SystemExit("The fixture has two databases; neither can safely be chosen.")
    return new if new.exists() else old


def setup(package, layout):
    root = Path(tempfile.mkdtemp(prefix=PREFIX))
    db_path = root / ("Argonaut-data/argonaut.db" if layout == "argonaut" else "StashDDL-data/stashddl.db")
    for folder in (db_path.parent, "source", "home", "cache", "config", "data", "tmp"):
        (root / folder).mkdir()
    app = root / "StashDDL.AppImage"
    shutil.copyfile(package, app)
    app.chmod(0o700)
    (root / "portable").touch()
    for batch in MEDIA.values():
        for name, color, *_ in batch:
            frames = ["-frames:v", "1"] if name.endswith(".png") else ["-c:v", "libx264"]
            subprocess.run(
                ["ffmpeg", "-nostdin", "-loglevel", "error", "-f", "lavfi", "-i",
                 f"color={color}:s=320x180:d=1", *frames, "-threads", "1", root / "source" / name],
                check=True,
            )
    with sqlite3.connect(db_path) as db:
        # The installed client creates and migrates the rest of the schema.
        db.execute("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)")
        db.execute("INSERT INTO settings VALUES ('app', ?)", (json.dumps({
            "downloadRoot": "Downloads", "writeMetadata": False,
            "autoCheckUpdates": False, "mapLinkedAccounts": False,
            "scanCreatorLinks": False, "shareDownloadLoad": False, "updateChannel": "testing",
        }),))
    (root / ".client-qa-fixture").write_text(str(root))
    print(root)


def fixture(path):
    root = Path(path).resolve()
    marker = root / ".client-qa-fixture"
    if not (root.parent == Path(tempfile.gettempdir()).resolve()
            and root.name.startswith(PREFIX) and marker.is_file()
            and marker.read_text() == str(root) and database(root).resolve() == database(root)):
        raise SystemExit("Pass the disposable fixture path printed by setup.")
    return root


def launch(root):
    env = dict(os.environ)
    # Reject non-loopback HTTP; keep inherited session's virtual DISPLAY/DBus.
    for proxy in ("http_proxy", "https_proxy", "all_proxy"):
        env[proxy] = env[proxy.upper()] = "http://127.0.0.1:1"
    env.update(HOME=str(root / "home"), XDG_CACHE_HOME=str(root / "cache"),
               XDG_CONFIG_HOME=str(root / "config"), XDG_DATA_HOME=str(root / "data"),
               TMPDIR=str(root / "tmp"), NO_PROXY="localhost,127.0.0.1,::1",
               no_proxy="localhost,127.0.0.1,::1", APPIMAGE_EXTRACT_AND_RUN="1")
    app = root / "StashDDL.AppImage"
    os.execve(app, [str(app)], env)


def enqueue(root, batch, port):
    if not 1024 <= port <= 65535:
        raise SystemExit("Use an unprivileged localhost port.")
    with sqlite3.connect(database(root).as_uri() + "?mode=rw", uri=True, timeout=10) as db:
        if not db.execute("PRAGMA user_version").fetchone()[0]:
            raise SystemExit("Start the fixture client and wait for Home before queueing.")
        for name, _, site, service, post in MEDIA[batch]:
            url = f"http://127.0.0.1:{port}/{name}"
            if db.execute("SELECT 1 FROM downloads WHERE post_id = ? AND url = ?", (post, url)).fetchone():
                continue
            media = (root / "source" / name).read_bytes()
            digest = hashlib.sha256(media).hexdigest()
            dest = root / "Downloads" / name
            now = int(time.time())
            db.execute(
                """INSERT OR IGNORE INTO downloads
                (site, service, creator_id, creator_name, post_id, post_title, url,
                 dest, name, sha256, total_bytes, status, created_at, updated_at)
                VALUES (?, ?, 'client-qa', 'Client QA', ?, 'Synthetic QA fixture',
                        ?, ?, ?, ?, ?, 'queued', ?, ?)""",
                (site, service, post, url, str(dest),
                 name, digest, len(media), now, now),
            )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    setup_parser = sub.add_parser("setup")
    setup_parser.add_argument("appimage")
    setup_parser.add_argument("--layout", choices=("legacy", "argonaut"), default="legacy",
                              help="Use argonaut only for packages known to support the new data layout.")
    sub.add_parser("launch").add_argument("root")
    queue = sub.add_parser("enqueue")
    queue.add_argument("root")
    queue.add_argument("batch", choices=MEDIA)
    queue.add_argument("--port", type=int, default=8765)
    args = parser.parse_args()
    if args.command == "setup":
        setup(args.appimage, args.layout)
    elif args.command == "launch":
        launch(fixture(args.root))
    else:
        enqueue(fixture(args.root), args.batch, args.port)


if __name__ == "__main__":
    main()
