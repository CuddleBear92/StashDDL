import { choosePageLink, copyText, type PageLinks } from "../lib/clipboard";
import { useDismissiblePopover } from "../lib/useDismissiblePopover";
import { notify } from "./Toasts";

/** Primary share action plus its one alternative, without cluttering the page. */
export function PageCopyButtons({ links, preferSite, shortcut, alternativeShortcut }: {
  links: PageLinks; preferSite: boolean; shortcut: string; alternativeShortcut: string;
}) {
  const { open, setOpen, box } = useDismissiblePopover();
  const label = (site: boolean) => site ? "site link" : "Argonaut link";
  const copy = (site: boolean) => {
    const url = choosePageLink(links, site);
    if (!url) return;
    setOpen(false);
    void copyText(url).then(() => notify(`${site ? "Site" : "Argonaut"} link copied`))
      .catch(err => notify(String(err), "err"));
  };
  return (
    <div className="popover-anchor row gap" ref={box}>
      <button className="btn ghost" disabled={!choosePageLink(links, preferSite)}
        title={`Copy ${label(preferSite)} (${shortcut})`} onClick={() => copy(preferSite)}>
        ⧉ Copy link
      </button>
      <button className="btn ghost" aria-label="Other copy link options" aria-expanded={open}
        title="Other copy link options" onClick={() => setOpen(o => !o)}>⋯</button>
      {open && <div className="popover">
        <button className="btn ghost" disabled={!choosePageLink(links, !preferSite)}
          onClick={() => copy(!preferSite)} title={alternativeShortcut}>Copy {label(!preferSite)}</button>
        <p className="small muted">{alternativeShortcut}</p>
      </div>}
    </div>
  );
}
