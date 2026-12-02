// Build the Tauri updater manifest (latest.json) from the signed release files
// in a folder. Usage: node scripts/latest-json.mjs <dir> <version> <repo> [notes-file]
// Exits with code 2 (and writes nothing) when no signed files are present.
import fs from "node:fs";
import path from "node:path";

const [dir, version, repo, notesFile] = process.argv.slice(2);
const files = fs.readdirSync(dir);
const url = (name) => `https://github.com/${repo}/releases/download/v${version}/${encodeURIComponent(name)}`;
const signed = (pred) => {
  const name = files.find((f) => pred(f) && files.includes(`${f}.sig`));
  return name && { url: url(name), signature: fs.readFileSync(path.join(dir, `${name}.sig`), "utf8").trim() };
};

const nsis = signed((f) => f.endsWith("-setup.exe"));
const msi = signed((f) => f.endsWith(".msi"));
const mac = signed((f) => f.endsWith(".app.tar.gz"));
const appimage = signed((f) => f.endsWith(".AppImage"));

const platforms = {};
if (nsis) Object.assign(platforms, { "windows-x86_64": nsis, "windows-x86_64-nsis": nsis });
if (msi) Object.assign(platforms, { "windows-x86_64-msi": msi });
if (mac) Object.assign(platforms, { "darwin-aarch64": mac, "darwin-x86_64": mac, "darwin-universal": mac });
if (appimage) Object.assign(platforms, { "linux-x86_64": appimage, "linux-x86_64-appimage": appimage });

if (!Object.keys(platforms).length) {
  console.error("no signed update files found; skipping latest.json");
  process.exit(2);
}
const manifest = {
  version,
  notes: notesFile ? fs.readFileSync(notesFile, "utf8") : "",
  pub_date: new Date().toISOString(),
  platforms,
};
fs.writeFileSync(path.join(dir, "latest.json"), JSON.stringify(manifest, null, 2));
console.log(`latest.json: ${Object.keys(platforms).join(", ")}`);
