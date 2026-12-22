import { useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api } from "../lib/api";
import { BooruShare } from "../components/BooruShare";
import { useBoorus } from "../components/Boorus";
import { SavedCredentialField } from "../components/SavedCredential";
import { notify } from "../components/Toasts";

// GitHub documents owner, lifetime and permissions, not repository selection.
const CACHE_TOKEN_URL = "https://github.com/settings/personal-access-tokens/new?name=Argonaut%20Cache%20Contributor&description=Submit%20verified%20Booru%20cache%20contributions&target_name=The-Nautilus-Society&expires_in=365&contents=write&pull_requests=write";

export function SharedCacheSettings() {
  const { label } = useBoorus();
  return <>
    <CacheSubmissionTokenCard />
    <section className="card">
      <h2>Shared Booru cache</h2>
      <BooruShare label={label} />
    </section>
  </>;
}

function CacheSubmissionTokenCard() {
  const qc = useQueryClient();
  const key = ["cacheSubmissionTokenSaved"];
  const saved = useQuery({ queryKey: key, queryFn: api.cacheSubmissionTokenSaved });
  const [token, setToken] = useState("");
  const [pending, setPending] = useState(false);
  const change = async (value: string | null) => {
    setPending(true);
    setToken("");
    try {
      qc.setQueryData(key, await api.setCacheSubmissionToken(value));
    } catch (e) {
      notify(String(e), "err");
    } finally {
      setPending(false);
    }
  };
  return <section className="card">
    <h2>Contributor access</h2>
    <p className="muted small">
      Only approved contributors need a GitHub token. Downloads and cache syncing are public and do not require one.
      The separate write token is kept in your system credential store and is never used for updates or downloads.
    </p>
    <div className="row gap wrap">
      <button type="button" className="btn small" onClick={() =>
        void openUrl(CACHE_TOKEN_URL).catch(() => notify("Could not open GitHub's token creation page.", "err"))}>
        Create GitHub token
      </button>
      <span className="small muted">Opens GitHub with permissions and a 365-day expiration prefilled, subject to organization policy.</span>
    </div>
    <p className="small">
      On GitHub, choose <strong>Only select repositories</strong> and select <strong>Argonaut-Cache</strong> only, under
      The-Nautilus-Society. Confirm that Contents and Pull requests are set to Read and write.
      Generate the token, wait for organization approval if needed, then paste it here (not in chat).
    </p>
    <form className="row gap wrap" onSubmit={(e) => {
      e.preventDefault();
      if (token.trim() && !pending) void change(token.trim());
    }}>
      <SavedCredentialField saved={!!saved.data && !token} label="Cache submission token">
        <input type="password" aria-label="Argonaut-Cache submission token" placeholder="Fine-grained GitHub token"
          autoComplete="off" spellCheck={false} value={token} onChange={(e) => setToken(e.target.value)} maxLength={512} />
        <button className="btn small" type="submit" disabled={!token.trim() || pending}>Save submission token</button>
      </SavedCredentialField>
      {saved.data && <button className="btn ghost small" type="button" disabled={pending}
        onClick={() => void change(null)}>Clear submission token</button>}
      <span className="muted small" role="status">{saved.isError ? "System credential store unavailable"
        : saved.isSuccess ? (saved.data ? "Submission token saved" : "No submission token saved") : ""}</span>
    </form>
  </section>;
}
