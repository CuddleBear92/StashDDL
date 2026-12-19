import { PROJECT_REPO_URL } from "../lib/projectLinks";
import { useState, type RefObject } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import license from "../../LICENSE?raw";

const links = [
  ["Source on GitHub", PROJECT_REPO_URL],
  ["Issues", `${PROJECT_REPO_URL}/issues`],
  ["Release notes", `${PROJECT_REPO_URL}/releases`],
  ["Support on Ko-fi", "https://ko-fi.com/cuddlebear92"],
] as const;

export function AboutDialog({ dialogRef, version, channel }: {
  dialogRef: RefObject<HTMLDialogElement | null>;
  version?: string;
  channel?: string | null;
}) {
  const [linkError, setLinkError] = useState(false);

  return (
    <dialog ref={dialogRef} className="about-dialog" aria-labelledby="about-title" onClick={(e) => {
      if (e.target !== e.currentTarget) return;
      const { left, top, right, bottom } = e.currentTarget.getBoundingClientRect();
      if (e.clientX < left || e.clientX >= right || e.clientY < top || e.clientY >= bottom) {
        e.currentTarget.close();
      }
    }} onClose={() => setLinkError(false)}>
      <div className="dialog-head">
        <h2 id="about-title">About The Argonaut</h2>
        <form method="dialog">
          <button className="btn small">Close</button>
        </form>
      </div>
      <p className="small muted">{version ? `Version ${version}` : "Version unavailable"}{channel && ` · ${channel}`}</p>
      <p>The Argonaut, formerly StashDDL, is a desktop download manager for browsing, following, and syncing creators.</p>
      <p>Created by CuddleBear92. Vibe-coded with Claude Code and OpenAI Codex.</p>

      <section aria-labelledby="about-stack">
        <h3 id="about-stack">Built with</h3>
        <ul>
          <li><b>Tauri 2 and Rust</b> for the desktop app and backend.</li>
          <li><b>React and TypeScript</b> for the interface, built with Vite.</li>
          <li><b>SQLite</b> for the local library and cache.</li>
        </ul>
      </section>

      <section aria-labelledby="about-license">
        <h3 id="about-license">MIT License</h3>
        <details>
          <summary>Read the license</summary>
          <pre>{license}</pre>
        </details>
      </section>

      <nav className="row gap wrap" aria-label="Project links">
        {links.map(([label, url]) => (
          <a key={url} className="btn small" href={url} target="_blank" rel="noreferrer" onClick={(e) => {
            e.preventDefault();
            setLinkError(false);
            void openUrl(url).catch(() => setLinkError(true));
          }}>{label} ↗</a>
        ))}
      </nav>
      {linkError && <p role="status" className="err small">Couldn’t open the browser. You can copy the link and open it manually.</p>}
    </dialog>
  );
}
