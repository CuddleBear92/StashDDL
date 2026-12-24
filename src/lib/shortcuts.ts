import { useQuery } from "@tanstack/react-query";
import { api } from "./api";

/**
 * Keyboard and mouse-wheel shortcuts. A binding is a string such as "F",
 * "Ctrl+Shift+D", "ArrowRight", "Wheel" or "Ctrl+Wheel"; an action can have
 * several, joined by " | " ("F | F11"); "" turns an action off. Settings
 * keep only the ones changed from these defaults.
 */
export interface ShortcutDef {
  id: string;
  label: string;
  group: ShortcutGroup;
  default: string;
  /** "wheel": bound to the mouse wheel (with or without modifiers). */
  input: "key" | "wheel";
  hint?: string;
}

export const SHORTCUT_GROUPS = ["Everywhere", "Post pages", "Media viewer"] as const;
export type ShortcutGroup = (typeof SHORTCUT_GROUPS)[number];

export const SHORTCUTS: ShortcutDef[] = [
  { id: "app.back", group: "Everywhere", label: "Go back a page", default: "Backspace", input: "key" },
  { id: "app.copyPage", group: "Everywhere", label: "Copy page link (default)", default: "Ctrl+C | Meta+C", input: "key", hint: "On post and creator pages, when no text is selected" },
  { id: "app.copyOtherPage", group: "Everywhere", label: "Copy page link (alternative)", default: "Ctrl+Shift+C | Shift+Meta+C", input: "key", hint: "Copies the other kind of page link" },

  { id: "post.newer", group: "Post pages", label: "Newer post", default: "ArrowLeft", input: "key" },
  { id: "post.older", group: "Post pages", label: "Older post", default: "ArrowRight", input: "key" },

  { id: "viewer.prev", group: "Media viewer", label: "Previous file", default: "ArrowLeft", input: "key", hint: "Past the first file: the newer post" },
  { id: "viewer.next", group: "Media viewer", label: "Next file", default: "ArrowRight", input: "key", hint: "Past the last file: the older post" },
  { id: "viewer.wheelNav", group: "Media viewer", label: "Next / previous file (wheel down / up)", default: "Wheel", input: "wheel" },
  { id: "viewer.zoom", group: "Media viewer", label: "Zoom pictures (wheel up / down)", default: "Ctrl+Wheel", input: "wheel", hint: "Drag to move a zoomed picture" },
  { id: "viewer.zoomIn", group: "Media viewer", label: "Zoom in", default: "Plus", input: "key" },
  { id: "viewer.zoomOut", group: "Media viewer", label: "Zoom out", default: "Minus", input: "key" },
  { id: "viewer.zoomReset", group: "Media viewer", label: "Fit the picture again", default: "0", input: "key", hint: "Double-click does it too" },
  { id: "viewer.fullscreen", group: "Media viewer", label: "Full screen", default: "F", input: "key" },
  { id: "viewer.details", group: "Media viewer", label: "Cycle file details (Off / Pinned / Auto)", default: "I", input: "key" },
  { id: "viewer.version", group: "Media viewer", label: "Other version of the file", default: "V", input: "key" },
  { id: "viewer.delete", group: "Media viewer", label: "Delete and blacklist", default: "Delete", input: "key", hint: "For a file that isn't downloaded, just blacklist it" },
  { id: "viewer.deleteLocal", group: "Media viewer", label: "Delete the saved copy only", default: "Ctrl+Delete", input: "key", hint: "Does not blacklist the file; it can be downloaded again" },
  { id: "viewer.download", group: "Media viewer", label: "Download this file", default: "Enter", input: "key" },
  { id: "viewer.close", group: "Media viewer", label: "Close (leaves full screen first)", default: "Escape", input: "key" },
  { id: "viewer.close2", group: "Media viewer", label: "Close", default: "Backspace", input: "key" },
];

export type Bindings = Record<string, string>;

export function resolve(changed: Record<string, string> | undefined): Bindings {
  const out: Bindings = {};
  for (const s of SHORTCUTS) out[s.id] = changed && s.id in changed ? changed[s.id] : s.default;
  return out;
}

/** The app's shortcuts, as saved (defaults until settings have loaded). */
export function useShortcutSettings() {
  const { data } = useQuery({ queryKey: ["settings"], queryFn: api.settings, staleTime: Infinity });
  return {
    keys: resolve(data?.shortcuts),
    reverseWheelNav: data?.viewerReverseWheelNav ?? false,
    reverseWheelZoom: data?.viewerReverseWheelZoom ?? false,
  };
}

export function useShortcuts(): Bindings {
  return useShortcutSettings().keys;
}

function mods(e: KeyboardEvent | MouseEvent | React.KeyboardEvent | React.WheelEvent, skipShift = false): string[] {
  const m: string[] = [];
  if (e.ctrlKey) m.push("Ctrl");
  if (e.altKey) m.push("Alt");
  if (e.shiftKey && !skipShift) m.push("Shift");
  if (e.metaKey) m.push("Meta");
  return m;
}

/** "a" → "A", " " → "Space"; modifier keys alone give null. */
function keyName(key: string): string | null {
  if (["Control", "Alt", "Shift", "Meta", "AltGraph", "Dead", "Unidentified"].includes(key)) return null;
  if (key === " ") return "Space";
  // The +/- keys (main row or number pad), with or without Shift.
  if (key === "+" || key === "=") return "Plus";
  if (key === "-" || key === "_") return "Minus";
  if (key.length === 1) return key.toUpperCase();
  return key;
}

/** The binding a key press makes, e.g. "Ctrl+Shift+D". Shift is left out
 *  for symbols (it's how some keyboards type "+"). */
export function keyBinding(e: KeyboardEvent | React.KeyboardEvent): string | null {
  const k = keyName(e.key);
  if (!k) return null;
  const symbol = k === "Plus" || k === "Minus" || (k.length === 1 && !/[A-Z0-9]/.test(k));
  return [...mods(e, symbol), k].join("+");
}

/** Mouse buttons a key binding can be (left and right stay for clicking
 *  and menus): middle, and the side buttons (back, forward). */
const MOUSE_BUTTONS: Record<number, string> = { 1: "MiddleClick", 3: "MouseBack", 4: "MouseForward" };

/** The binding a mouse button press makes ("MiddleClick", "Ctrl+MouseBack"), or null. */
export function mouseBinding(e: MouseEvent): string | null {
  const b = MOUSE_BUTTONS[e.button];
  return b ? [...mods(e), b].join("+") : null;
}

/** Every binding in use, for telling whether a mouse button is bound. */
export function boundAnywhere(bindings: Bindings, b: string): boolean {
  return Object.values(bindings).some((v) => bindingList(v).includes(b));
}

/** The binding a wheel turn makes: "Wheel", "Ctrl+Wheel", … */
export function wheelBinding(e: WheelEvent | React.WheelEvent): string {
  return [...mods(e), "Wheel"].join("+");
}

/** Between an action's bindings (keys never contain spaces). */
export const ALT_SEP = " | ";
/** An action's bindings, one each. */
export function bindingList(binding: string | undefined): string[] {
  return (binding ?? "").split(ALT_SEP).filter(Boolean);
}
/** An action's bindings joined into what settings keep. */
export function joinBindings(list: string[]): string {
  return [...new Set(list.filter(Boolean))].join(ALT_SEP);
}

/** Whether a key press is one of the action's bindings. */
export function isKey(e: KeyboardEvent, binding: string | undefined): boolean {
  const b = keyBinding(e);
  return !!b && bindingList(binding).includes(b);
}

/** Whether a wheel binding ("Ctrl+Wheel") is one of the action's. */
export function isWheel(wheel: string, binding: string | undefined): boolean {
  return bindingList(binding).includes(wheel);
}

/** Whether a key press happened in a text field (shortcuts leave those alone). */
export function inTextField(e: Event): boolean {
  const t = e.target as HTMLElement | null;
  return !!t && (t.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(t.tagName));
}

/** "ArrowRight" → "→", "Ctrl+Wheel" → "Ctrl + Wheel"; several: "F or F11". */
export function showBinding(b: string): string {
  const list = bindingList(b);
  if (!list.length) return "Off";
  return list.map(showOne).join(" or ");
}

function showOne(b: string): string {
  const pretty: Record<string, string> = { ArrowLeft: "←", ArrowRight: "→", ArrowUp: "↑", ArrowDown: "↓", Escape: "Esc", Delete: "Del", Plus: "+", Minus: "−", MiddleClick: "Middle click", MouseBack: "Mouse back", MouseForward: "Mouse forward" };
  return b
    .split("+")
    .map((p) => pretty[p] ?? p)
    .join(" + ");
}

