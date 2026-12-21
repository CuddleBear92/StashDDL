/** A tiny decoded preview: don't confuse dark detail or bars with a blank frame. */
export function isFlatVideoFrame(rgba: Uint8ClampedArray): boolean {
  const pixels = rgba.length / 4;
  if (!pixels) return false;
  let r = 0, g = 0, b = 0, black = 0;
  for (let i = 0; i < rgba.length; i += 4) {
    r += rgba[i];
    g += rgba[i + 1];
    b += rgba[i + 2];
    if (Math.max(rgba[i], rgba[i + 1], rgba[i + 2]) <= 16) black++;
  }
  if (black >= pixels * 0.98) return true;
  r /= pixels; g /= pixels; b /= pixels;
  let close = 0;
  for (let i = 0; i < rgba.length; i += 4) {
    if (Math.max(Math.abs(rgba[i] - r), Math.abs(rgba[i + 1] - g), Math.abs(rgba[i + 2] - b)) <= 8) close++;
  }
  return close >= pixels * 0.98;
}
