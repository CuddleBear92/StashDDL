// Rename only published installer files, not the Tauri product/installer identity.
// Signatures remain byte-identical and follow the matching binary filename.
import fs from "node:fs";
import path from "node:path";

for (const root of process.argv.slice(2)) {
  for (const kind of ["msi", "nsis", "dmg", "deb", "rpm", "appimage"]) {
    const dir = path.join(root, kind);
    if (!fs.existsSync(dir)) continue;
    for (const file of fs.readdirSync(dir, { withFileTypes: true })) {
      if (!file.isFile() || !/^StashDDL[_-]/.test(file.name)) continue;
      const target = path.join(dir, file.name.replace(/^StashDDL/, "Argonaut"));
      if (fs.existsSync(target)) throw new Error(`release asset already exists: ${target}`);
      fs.renameSync(path.join(dir, file.name), target);
    }
  }
}
