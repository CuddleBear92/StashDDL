import assert from "node:assert/strict";
import { isFlatVideoFrame } from "../src/lib/videoStill.ts";

function check(frame) {
  const rgba = [];
  for (let i = 0; i < 256; i++) rgba.push(...frame(i), 255);
  return isFlatVideoFrame(new Uint8ClampedArray(rgba));
}
assert.equal(check(() => [0, 0, 0]), true);
assert.equal(check(i => [i % 12, i % 10, i % 16]), true);
assert.equal(check(i => i < 4 ? [255, 255, 255] : [40, 95, 125]), true);
assert.equal(check(i => i % 2 ? [13, 25, 34] : [34, 39, 5]), false);
assert.equal(check(i => i < 64 || i >= 192 ? [0, 0, 0] : [i, 200, 255 - i]), false);
assert.equal(check(i => [i, (i * 2) % 256, 255 - i]), false);
