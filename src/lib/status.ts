import { queryOptions, useQuery } from "@tanstack/react-query";
import { api } from "./api";

export const hydrusStatusQuery = queryOptions({
  queryKey: ["hydrusStatus"], queryFn: api.hydrusStatus, refetchInterval: 60_000,
});

/** Whether the status panel is showing the app's CPU and memory (read by
 *  the shared poll, so the panel and the download graph share one). */
let wantSystem = false;
export function setWantSystem(on: boolean) {
  wantSystem = on;
}

/** What the app is doing, read once a second while something shows it. */
export function useStatusSnapshot(enabled = true) {
  return useQuery({
    queryKey: ["statusSnapshot"],
    queryFn: () => api.statusSnapshot(wantSystem),
    enabled,
    refetchInterval: 1000,
    refetchIntervalInBackground: false,
    retry: false,
  });
}

/** A speed in bytes per second, as MB/s or (bits) Mb/s. */
export function formatRate(bytesPerSec: number, bits: boolean): string {
  if (bits) {
    const units = ["b/s", "kb/s", "Mb/s", "Gb/s"];
    let v = bytesPerSec * 8;
    let i = 0;
    while (v >= 1000 && i < units.length - 1) {
      v /= 1000;
      i++;
    }
    return `${v.toFixed(v >= 100 || i === 0 ? 0 : 1)} ${units[i]}`;
  }
  const units = ["B/s", "KB/s", "MB/s", "GB/s"];
  let v = bytesPerSec;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v.toFixed(v >= 100 || i === 0 ? 0 : 1)} ${units[i]}`;
}
