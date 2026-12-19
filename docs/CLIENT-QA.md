# Native Linux client QA without personal data

For #163 and #183 use a released Testing AppImage, Python 3, FFmpeg,
and a private X display (Xvfb works). Verify the AppImage against the GitHub
release's SHA-256 digest before running it. From the repository root:

```sh
qa="$PWD/scripts/client-qa-fixture.py"
root="$(python3 "$qa" setup /absolute/path/to/verified.AppImage)"
python3 -m http.server --bind 127.0.0.1 --directory "$root/source" 8765 &
server=$!
export root qa
xvfb-run -a dbus-run-session -- bash
```

Inside that private display shell (export `root` and `qa` first, or set them
again here):

```sh
python3 "$qa" launch "$root" &
# Wait for the client to show Home before enqueueing.
python3 "$qa" enqueue "$root" initial
# After the blue tile appears, enqueue more without leaving Home.
python3 "$qa" enqueue "$root" late
# For Downloaded → Boorus and wheel navigation checks:
python3 "$qa" enqueue "$root" booru
```

The script only inserts queued input into a fresh app-migrated database.
The Argonaut downloads the synthetic images/video over loopback and writes the
library itself. No site accounts or live posts are needed. Wait up to the
worker's 10-second polling interval before treating a queue test as stalled.
The fixture redirects external HTTP(S) to a dead local proxy; run in the
isolated QA environment with no user accounts or personal files mounted.

- #163: After blue, the new yellow image and purple video should enter Home
  without manual refresh. Switch between Kemono and Pawchive, then compare
  existing tiles, covers, and the Off/On setting. Test reduced motion separately.
- #183: Use the green/orange files in Downloaded → Boorus and the mirror
  files under Downloaded → Files. Verify Cancel, Delete, and Ctrl+Delete with
  separate fixture files. Check database/disk results as well as the UI. The
  Booru destination moves to a hash path; read it from `library_files.dest`.
  Run the wheel setting checks before deleting the fixtures.
- Finish by quitting the test app, exiting the Xvfb shell, and stopping its
  server (`kill "$server"`). Use a new setup directory for each test run.

Do not count a SQL insert, Home launch, or current code inspection alone as a
native pass. Record which actions were actually exercised.
