import { useEffect, useState, type ReactNode } from "react";

export function CredentialSaved({ label }: { label: string }) {
  return <span className="ok-text small"><span aria-hidden="true">✓ </span>{label} saved</span>;
}

/** The saved secret is never placed in an input. Only show an input to replace it. */
export function SavedCredentialField({ saved, label, children }: {
  saved: boolean;
  label: string;
  children: ReactNode;
}) {
  const [replacing, setReplacing] = useState(false);
  useEffect(() => {
    if (saved) setReplacing(false);
  }, [saved]);
  if (!saved || replacing) return children;
  return <span className="row gap wrap">
    <CredentialSaved label={label} />
    <button className="btn ghost small" type="button" onClick={() => setReplacing(true)}>Replace {label.toLowerCase()}</button>
  </span>;
}
