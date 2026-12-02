// Stamp a version into tauri.conf.json, package.json and Cargo.toml.
// Used by CI: node scripts/set-version.mjs 0.1.42 [repo-root]
import fs from "node:fs";
import path from "node:path";

const v = process.argv[2];
const root = process.argv[3] ?? ".";
if (!/^\d+\.\d+\.\d+$/.test(v ?? "")) {
  console.error(`usage: set-version.mjs <major.minor.patch> [root], got "${v}"`);
  process.exit(1);
}
for (const file of ["src-tauri/tauri.conf.json", "package.json"]) {
  const p = path.join(root, file);
  const j = JSON.parse(fs.readFileSync(p, "utf8"));
  j.version = v;
  fs.writeFileSync(p, JSON.stringify(j, null, 2) + "\n");
}
const cargo = path.join(root, "src-tauri/Cargo.toml");
const toml = fs.readFileSync(cargo, "utf8").replace(/^version = ".*"$/m, `version = "${v}"`);
fs.writeFileSync(cargo, toml);
console.log(`version set to ${v}`);
