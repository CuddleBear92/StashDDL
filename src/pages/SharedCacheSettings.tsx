import { useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, type Settings } from "../lib/api";
import { BooruShare, CacheRepositoryLink } from "../components/BooruShare";
import { BooruCacheFillCard, useBoorus } from "../components/Boorus";
import { SavedCredentialField } from "../components/SavedCredential";
import { notify } from "../components/Toasts";
import { CreatorProfilesSettings } from "./CreatorProfilesSettings";

// GitHub documents owner, lifetime and permissions, not repository selection.
const CACHE_TOKEN_URL = "https://github.com/settings/personal-access-tokens/new?name=Argonaut%20Cache%20Contributor&description=Submit%20verified%20Argonaut%20cache%20contributions&target_name=The-Nautilus-Society&expires_in=365&contents=write&pull_requests=write";

export function SharedCacheSettings({ s, set }: {
  s: Settings; set: <K extends keyof Settings>(k: K, v: Settings[K]) => void;
}) {
  const { label } = useBoorus();
  return <>
    <section className="card">
      <div className="row between gap wrap"><h2>Shared repository</h2><CacheRepositoryLink /></div>
      <p className="muted small">Shared Booru metadata and creator profiles are downloaded independently. One contributor credential works for both.</p>
      <CacheSubmissionTokenCard />
    </section>
    <CreatorProfilesSettings autoSync={s.syncSharedCreatorLinks ?? true} onAutoSync={(v) => set("syncSharedCreatorLinks", v)} />
    <BooruShare label={label} contributorAccess={null}
      backgroundFill={<BooruCacheFillCard s={s} set={set} />} />
  </>;
}

function CacheSubmissionTokenCard() {
  const qc = useQueryClient();
  const key = ["cacheSubmissionTokenSaved"];
  const saved = useQuery({ queryKey: key, queryFn: api.cacheSubmissionTokenSaved });
  const [token, setToken] = useState("");
  const [expanded, setExpanded] = useState(false);
  const [pending, setPending] = useState(false);
  const change = async (value: string | null) => {
    setPending(true);
    setToken("");
    try {
      qc.setQueryData(key, await api.setCacheSubmissionToken(value));
      if (value) setExpanded(false);
    } catch (e) {
      notify(String(e), "err");
    } finally {
      setPending(false);
    }
  };
  return <details className="cache-contributor" open={expanded} onToggle={(e) => setExpanded(e.currentTarget.open)}>
    <summary>
      <span>Contributor access</span>
      <span className={saved.data ? "ok-text" : "muted"}>
        {saved.isError ? "Credential store unavailable" : saved.isPending ? "Checking…" : saved.data ? "✓ Token saved" : "Set up access"}
      </span>
    </summary>
    <p className="muted small">
      Only approved contributors need a GitHub token. Downloads and cache syncing are public and do not require one.
      The separate write token is kept in your system credential store and is never used for updates or downloads.
    </p>
    <div className="row gap wrap">
      <button type="button" className="btn small" onClick={() =>
        void openUrl(CACHE_TOKEN_URL).catch(() => notify("Could not open GitHub's token creation page.", "err"))}>
        Create GitHub token
      </button>
      <CacheRepositoryLink />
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
  </details>;
}
