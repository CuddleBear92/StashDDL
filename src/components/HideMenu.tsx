import { useDismissiblePopover } from "../lib/useDismissiblePopover";
import { Switch } from "./Switch";

export interface HideOption {
  label: string;
  hint: string;
  checked: boolean;
  onChange: (v: boolean) => void;
}

/** "Hide posts ▾": which posts the creator page leaves out, one toggle per line. */
export function HideMenu({ options }: { options: HideOption[] }) {
  const { open, setOpen, box } = useDismissiblePopover();
  if (!options.length) return null;
  const count = options.filter((o) => o.checked).length;
  return (
    <div className="popover-anchor" ref={box}>
      <button
        className={`btn ghost${count ? " active-filter" : ""}`}
        title={open ? undefined : "Posts to leave out of this list"}
        onClick={() => setOpen((o) => !o)}
      >
        Hide posts{count ? ` (${count})` : ""} ▾
      </button>
      {open && (
        <div className="popover hide-menu">
          {options.map((o) => (
            <div key={o.label} className="hide-option" title={o.hint}>
              <Switch checked={o.checked} onChange={o.onChange} label={o.label} />
              <span className="muted small">{o.hint}</span>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
