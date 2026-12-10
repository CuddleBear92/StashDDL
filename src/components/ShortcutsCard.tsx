import { useEffect, useState } from "react";
import type { Settings } from "../lib/api";
import { SHORTCUT_GROUPS, SHORTCUTS, keyBinding, resolve, showBinding, wheelBinding, type ShortcutDef } from "../lib/shortcuts";

type Set = <K extends keyof Settings>(k: K, v: Settings[K]) => void;

/** Settings → Shortcuts: every keyboard and wheel shortcut, grouped by where
 *  it works, each changeable, turned off or reset. */
export function ShortcutsCard({ s, set }: { s: Settings; set: Set }) {
  const bound = resolve(s.shortcuts);
  const [recording, setRecording] = useState<string | null>(null);

  const put = (id: string, binding: string) => {
    const def = SHORTCUTS.find((d) => d.id === id)!;
    const next = { ...(s.shortcuts ?? {}) };
    if (binding === def.default) delete next[id];
    else next[id] = binding;
    set("shortcuts", next);
  };

  // While recording: the next key press (or wheel turn) is the new binding.
  useEffect(() => {
    if (!recording) return;
    const def = SHORTCUTS.find((d) => d.id === recording)!;
    const onKey = (e: KeyboardEvent) => {
      if (def.input !== "key") return;
      const b = keyBinding(e);
      e.preventDefault();
      e.stopImmediatePropagation();
      if (!b) return; // a modifier on its own: wait for the key
      put(recording, b);
      setRecording(null);
    };
    const onWheel = (e: WheelEvent) => {
      if (def.input !== "wheel") return;
      e.preventDefault();
      put(recording, wheelBinding(e));
      setRecording(null);
    };
    window.addEventListener("keydown", onKey, { capture: true });
    window.addEventListener("wheel", onWheel, { capture: true, passive: false });
    return () => {
      window.removeEventListener("keydown", onKey, { capture: true });
      window.removeEventListener("wheel", onWheel, { capture: true });
    };
  });

  // The same binding twice where both work (a group, or a group and Everywhere).
  const clash = (d: ShortcutDef): ShortcutDef | undefined => {
    const b = bound[d.id];
    if (!b) return undefined;
    return SHORTCUTS.find((o) => {
      if (o.id === d.id || bound[o.id] !== b) return false;
      // Two keys for closing the viewer are meant.
      if (d.id.startsWith("viewer.close") && o.id.startsWith("viewer.close")) return false;
      if (o.group === d.group) return true;
      // The viewer takes its keys before the page under it.
      return (o.group === "Everywhere" || d.group === "Everywhere") && o.group !== "Media viewer" && d.group !== "Media viewer";
    });
  };

  return (
    <section className="card">
      <h2>Shortcuts</h2>
      <p className="muted small">
        Click a shortcut and press the new key (with Ctrl, Alt or Shift if you like), or turn the mouse wheel for a
        wheel action. Keys don't work while typing in a text field. Save to keep the changes.
      </p>
      {SHORTCUT_GROUPS.map((g) => (
        <div key={g} className="shortcut-group">
          <h3>{g}</h3>
          <table className="shortcut-table">
            <tbody>
              {SHORTCUTS.filter((d) => d.group === g).map((d) => {
                const b = bound[d.id];
                const changed = b !== d.default;
                const other = clash(d);
                return (
                  <tr key={d.id}>
                    <td>
                      {d.label}
                      {d.hint && <div className="muted small">{d.hint}</div>}
                      {other && <div className="err small">Also: {other.label} ({other.group})</div>}
                    </td>
                    <td className="shortcut-cell">
                      <button
                        className={`shortcut-key${recording === d.id ? " recording" : ""}${b ? "" : " off"}`}
                        onClick={() => setRecording(recording === d.id ? null : d.id)}
                        title={d.input === "wheel" ? "Click, then turn the wheel (holding Ctrl, Alt or Shift if you like)" : "Click, then press the new key"}
                      >
                        {recording === d.id ? (d.input === "wheel" ? "Turn the wheel…" : "Press a key…") : showBinding(b)}
                      </button>
                    </td>
                    <td className="shortcut-actions">
                      {recording === d.id ? (
                        <button className="link small" onClick={() => setRecording(null)}>
                          Cancel
                        </button>
                      ) : (
                        <>
                          {b && (
                            <button className="link small" onClick={() => put(d.id, "")} title="Turn this shortcut off">
                              Off
                            </button>
                          )}
                          {changed && (
                            <button className="link small" onClick={() => put(d.id, d.default)} title={`Back to ${showBinding(d.default)}`}>
                              Reset
                            </button>
                          )}
                        </>
                      )}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      ))}
      {Object.keys(s.shortcuts ?? {}).length > 0 && (
        <div>
          <button className="btn small" onClick={() => set("shortcuts", {})}>
            Reset all shortcuts
          </button>
        </div>
      )}
    </section>
  );
}
