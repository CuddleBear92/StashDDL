import { useState } from "react";

/** The name next to this icon is the accessible label. */
export function AccountIcon({ src, label }: { src?: string; label: string }) {
  const [failed, setFailed] = useState<string>();
  return src && failed !== src
    ? <img className="account-icon" src={src} alt="" draggable={false} onError={() => setFailed(src)} />
    : <span className="account-icon src-icon-text" aria-hidden="true">{label.slice(0, 1).toUpperCase()}</span>;
}
