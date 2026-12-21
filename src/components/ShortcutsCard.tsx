import { useEffect, useState } from "react";
import type { Settings } from "../lib/api";
import { SHORTCUT_GROUPS, SHORTCUTS, bindingList, joinBindings, keyBinding, mouseBinding, resolve, showBinding, wheelBinding, type ShortcutDef } from "../lib/shortcuts";

/** Keys one action can have. */
const MAX_KEYS = 4;

type Set = <K extends keyof Settings>(k: K, v: Settings[K]) => void;

/** Settings → Shortcuts: every keyboard and wheel shortcut, grouped by where
 *  it works, each changeable, turned off or reset. */
export function ShortcutsCard({ s, set }: { s: Settings; set: Set }) {
  const bound = resolve(s.shortcuts);
  // The action being given a key: which of its keys ("new": one more).
  const [rec, setRec] = useState<{ id: string; slot: number | "new" } | null>(null);
  const recording = rec?.id ?? null;
  const setRecording = (id: string | null) => setRec(id ? { id, slot: "new" } : null);

  const put = (id: string, binding: string) => {
    const def = SHORTCUTS.find((d) => d.id === id)!;
    const next = { ...(s.shortcuts ?? {}) };
    binding = joinBindings(bindingList(binding));
    if (binding === def.default) delete next[id];
    else next[id] = binding;
    set("shortcuts", next);
  };

  // While recording: the next key press (or wheel turn) is the new binding.
  useEffect(() => {
    if (!recording) return;
    const def = SHORTCUTS.find((d) => d.id === recording)!;
    // The key goes in its slot (or after the others).
    const record = (b: string) => {
      const list = bindingList(bound[recording]);
      if (rec?.slot === "new") list.push(b);
      else if (rec) list[rec.slot] = b;
      put(recording, joinBindings(list));
    };
    const onKey = (e: KeyboardEvent) => {
      if (def.input !== "key") return;
      const b = keyBinding(e);
      e.preventDefault();
      e.stopImmediatePropagation();
      if (!b) return; // a modifier on its own: wait for the key
      record(b);
      setRecording(null);
    };
    const onWheel = (e: WheelEvent) => {
      if (def.input !== "wheel") return;
      e.preventDefault();
      record(wheelBinding(e));
      setRecording(null);
    };
    // Middle click and the side buttons work as keys.
    const onMouse = (e: MouseEvent) => {
      if (def.input !== "key") return;
      const b = mouseBinding(e);
      if (!b) return;
      e.preventDefault();
      e.stopImmediatePropagation();
      if (e.type !== "mousedown") return;
      record(b);
      setRecording(null);
    };
    window.addEventListener("keydown", onKey, { capture: true });
    window.addEventListener("wheel", onWheel, { capture: true, passive: false });
    for (const t of ["mousedown", "mouseup", "auxclick"]) window.addEventListener(t, onMouse as EventListener, { capture: true });
    return () => {
      window.removeEventListener("keydown", onKey, { capture: true });
      window.removeEventListener("wheel", onWheel, { capture: true });
      for (const t of ["mousedown", "mouseup", "auxclick"]) window.removeEventListener(t, onMouse as EventListener, { capture: true });
    };
  });

  // The same binding twice where both work (a group, or a group and Everywhere).
  const clash = (d: ShortcutDef): ShortcutDef | undefined => {
    const mine = bindingList(bound[d.id]);
    if (!mine.length) return undefined;
    return SHORTCUTS.find((o) => {
      if (o.id === d.id || !bindingList(bound[o.id]).some((x) => mine.includes(x))) return false;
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
        Click a shortcut and press the new key (with Ctrl, Alt or Shift if you like) or click the middle or a side mouse
        button, or turn the mouse wheel for a wheel action. + gives an action another key (up to {MAX_KEYS}); × takes one away. Keys don't work while typing in a
        text field. Save to keep the changes.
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
                const direction = d.id === "viewer.wheelNav" ? "viewerReverseWheelNav"
                  : d.id === "viewer.zoom" ? "viewerReverseWheelZoom" : undefined;
                const reversed = direction != null && s[direction];
                const label = !reversed ? d.label : direction === "viewerReverseWheelNav"
                  ? "Next / previous file (wheel up / down)" : "Zoom pictures (wheel down / up)";
                return (
                  <tr key={d.id}>
                    <td>
                      {label}
                      {direction && (
                        <label className="check small">
                          <input type="checkbox" checked={!!reversed}
                            aria-label={direction === "viewerReverseWheelNav" ? "Reverse wheel file navigation" : "Reverse wheel zoom"}
                            onChange={(e) => set(direction, e.target.checked)} />
                          Reverse wheel direction
                        </label>
                      )}
                      {d.hint && <div className="muted small">{d.hint}</div>}
                      {other && <div className="err small">Also: {other.label} ({other.group})</div>}
                    </td>
                    <td className="shortcut-cell">
                      <div className="shortcut-keys">
                        {bindingList(b).map((one, i) => {
                          const on = rec?.id === d.id && rec.slot === i;
                          return (
                            <span key={i} className="shortcut-chip">
                              <button
                                className={`shortcut-key${on ? " recording" : ""}`}
                                onClick={() => setRec(on ? null : { id: d.id, slot: i })}
                                title={d.input === "wheel" ? "Click, then turn the wheel (holding Ctrl, Alt or Shift if you like)" : "Click, then press the new key"}
                              >
                                {on ? (d.input === "wheel" ? "Turn the wheel…" : "Press a key…") : showBinding(one)}
                              </button>
                              <button
                                className="shortcut-remove"
                                title="Take this key away"
                                onClick={() => put(d.id, joinBindings(bindingList(b).filter((_, j) => j !== i)))}
                              >
                                ×
                              </button>
                            </span>
                          );
                        })}
                        {!b && rec?.id !== d.id && <span className="shortcut-key off">Off</span>}
                        {rec?.id === d.id && rec.slot === "new" ? (
                          <button className="shortcut-key recording" onClick={() => setRec(null)}>
                            {d.input === "wheel" ? "Turn the wheel…" : "Press a key…"}
                          </button>
                        ) : (
                          bindingList(b).length < MAX_KEYS && (
                            <button
                              className="shortcut-add"
                              title={bindingList(b).length ? "Add another key for this" : "Give this a key"}
                              onClick={() => setRec({ id: d.id, slot: "new" })}
                            >
                              +
                            </button>
                          )
                        )}
                      </div>
                    </td>
                    <td className="shortcut-actions">
                      {rec?.id === d.id ? (
                        <button className="link small" onClick={() => setRec(null)}>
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
            Reset all shortcut bindings
          </button>
        </div>
      )}
    </section>
  );
}
