import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { test } from "node:test";

test("release filenames and signed updater links agree", () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "argonaut-release-"));
  try {
    const bundle = path.join(root, "bundle");
    const dist = path.join(root, "dist");
    fs.mkdirSync(dist);
    const fixtures = [
      ["msi", "StashDDL_0.2.999_x64_en-US.msi", true],
      ["nsis", "StashDDL_0.2.999_x64-setup.exe", true],
      ["appimage", "StashDDL_0.2.999_amd64.AppImage", true],
      ["deb", "StashDDL_0.2.999_amd64.deb", false],
      ["rpm", "StashDDL-0.2.999-1.x86_64.rpm", false],
      ["dmg", "StashDDL_0.2.999_universal.dmg", false],
    ];
    for (const [kind, name, signed] of fixtures) {
      const dir = path.join(bundle, kind);
      fs.mkdirSync(dir, { recursive: true });
      fs.writeFileSync(path.join(dir, name), "binary");
      if (signed) fs.writeFileSync(path.join(dir, name + ".sig"), "signature");
    }
    execFileSync(process.execPath, ["scripts/release-names.mjs", bundle, path.join(root, "missing")]);
    for (const [kind, name, signed] of fixtures) {
      for (const suffix of signed ? ["", ".sig"] : [""]) {
        const renamed = name.replace(/^StashDDL/, "Argonaut") + suffix;
        assert.equal(fs.existsSync(path.join(bundle, kind, name + suffix)), false);
        assert.equal(fs.readFileSync(path.join(bundle, kind, renamed), "utf8"), suffix ? "signature" : "binary");
        fs.copyFileSync(path.join(bundle, kind, renamed), path.join(dist, renamed));
      }
    }
    fs.writeFileSync(path.join(dist, "Argonaut_0.2.999_universal.app.tar.gz"), "binary");
    fs.writeFileSync(path.join(dist, "Argonaut_0.2.999_universal.app.tar.gz.sig"), "signature");
    execFileSync(process.execPath, ["scripts/latest-json.mjs", dist, "0.2.999", "The-Nautilus-Society/Argonaut"]);
    const manifest = JSON.parse(fs.readFileSync(path.join(dist, "latest.json"), "utf8"));
    assert.equal(Object.keys(manifest.platforms).length, 8);
    for (const { url, signature } of Object.values(manifest.platforms)) {
      const name = decodeURIComponent(new URL(url).pathname.split("/").pop());
      assert.match(name, /^Argonaut_/);
      assert.equal(fs.readFileSync(path.join(dist, name + ".sig"), "utf8"), signature);
    }
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});
