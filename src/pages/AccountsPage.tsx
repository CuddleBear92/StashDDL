import { Fragment, useState } from "react";
import { ask } from "../lib/ask";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, NEEDS_2FA, type AccountInfo, type BooruAccount, type BooruKey, type HostAccountInfo, type Settings, type SiteInfo } from "../lib/api";
import { fileHostIcon } from "../lib/favicons";
import { SiteDot } from "../components/CreatorSites";
import { AccountIcon } from "../components/AccountIcon";
import { useSites } from "../lib/site";
import { formatBytes, formatRelative } from "../lib/media";
import { RememberBox, useSavedLogin } from "../components/SavedLogin";
import { CredentialSaved, SavedCredentialField } from "../components/SavedCredential";
import { notify } from "../components/Toasts";
import { loginBoorus, loginHosts, loginSites, useHostAccounts } from "../components/LoginStatus";
import { BooruLoginCard, useBoorus } from "../components/Boorus";

export function AccountsSettings({ draft, saved, focusBooru, setBooru }: {
  draft: Settings;
  saved?: Settings;
  focusBooru: BooruKey | null;
  setBooru: (key: BooruKey, change: Partial<BooruAccount>) => void;
}) {
  const sites = useSites();
  const accounts = useQuery({ queryKey: ["accounts"], queryFn: api.accounts });
  const hosts = useHostAccounts(draft);
  const { sites: boorus } = useBoorus();
  const mirrors = loginSites(sites.data ?? [], draft);
  const fileHosts = loginHosts(hosts.data ?? [], draft);
  const booruSites = loginBoorus(boorus, draft);
  const qc = useQueryClient();
  const legacyKey = ["legacyCredentialCopies"];
  const legacy = useQuery({ queryKey: legacyKey, queryFn: api.legacyCredentialCopies });
  const remove = useMutation({
    mutationFn: api.removeLegacyCredentialCopies,
    onSuccess: (result) => {
      qc.setQueryData(legacyKey, result);
      notify(result.kept
        ? `Removed ${result.removed}; kept ${result.kept} because migration or vault access could not be verified.`
        : `Removed ${result.removed} old database ${result.removed === 1 ? "copy" : "copies"}.`, result.kept ? "err" : "ok");
    },
    onError: (error) => notify(String(error), "err"),
  });
  const copies = legacy.data?.copies ?? {};
  const total = Object.values(copies).reduce((n, count) => n + count, 0);
  const visible = new Set([
    ...mirrors.map((s) => `site:${s.id}`),
    ...booruSites.map((s) => `booru:${s.key}`),
    ...fileHosts.map((h) => `host:${h.host}`),
  ]);
  const label = (id: string) => {
    if (id === "proxy") return "Proxy";
    if (id === "hydrus") return "Hydrus";
    const [kind, ...parts] = id.split(":");
    const target = parts.join(":");
    return (kind === "booru" ? boorus.find((s) => s.key === target)?.label
      : kind === "site" ? sites.data?.find((s) => s.id === target)?.label
      : hosts.data?.find((h) => h.host === target)?.label) ?? target;
  };
  const clear = async (id: string | null) => {
    const n = id === null ? total : copies[id];
    if (!n || !await ask(`Remove ${n} old database ${n === 1 ? "copy" : "copies"}${id === null ? "" : ` for ${label(id)}`}? This does not change your vault, sign you out, or modify existing backups. Copies still needed for migration are kept.`)) return;
    remove.mutate(id);
  };
  const oldCopy = (id: string) => !!copies[id] && (
    <div className="row gap wrap muted small">
      <span>{label(id)}: {copies[id]} old database {copies[id] === 1 ? "copy" : "copies"}</span>
      <button className="btn ghost small" type="button" disabled={remove.isPending}
        aria-label={`Remove old database copies for ${label(id)}`}
        onClick={() => void clear(id)}>Remove old DB {copies[id] === 1 ? "copy" : "copies"}</button>
    </div>
  );
  return (
    <>
      <header className="accounts-intro">
        <h2>Accounts</h2>
        <p className="muted small">Enabled sites and file hosts. Argonaut saves remembered passwords and API keys in your system credential store.</p>
      </header>
      {legacy.isError && <p className="warn-text">Couldn’t check for old database credentials.</p>}
      {total > 0 && <section className="card account-group">
        <div className="row gap wrap">
          <h3>Old database credentials ({total})</h3>
          <button className="btn ghost small" type="button" disabled={remove.isPending}
            onClick={() => void clear(null)}>Remove all old DB copies</button>
        </div>
        <p className="muted small">These are old copies, separate from your system credential store. Existing backups aren’t changed.</p>
        {Object.keys(copies).filter((id) => !visible.has(id)).map((id) =>
          <Fragment key={id}>{oldCopy(id)}</Fragment>)}
      </section>}
      {!!mirrors.length && (
        <div className="account-group">
          <div className="row gap wrap account-group-title">
            <h3>Mirror sites</h3>
            <span className="muted small">Favorites appear under My Creator → ★ Site favorites.</span>
          </div>
          <div className="cards">
            {mirrors.map((site) => <Fragment key={site.id}>
              <AccountCard site={site} account={accounts.data?.find((a) => a.site === site.id)} />
              {oldCopy(`site:${site.id}`)}
            </Fragment>)}
          </div>
        </div>
      )}
      {!!booruSites.length && (
        <div className="account-group">
          <div className="row gap wrap account-group-title">
            <h3>Boorus</h3>
            <span className="muted small">Use Save to apply Booru credential changes.</span>
          </div>
          <div className="cards">
            {booruSites.map((site) => <Fragment key={site.key}>
              <BooruLoginCard site={site} account={draft.boorus.sites[site.key]!}
                saved={saved?.boorus.sites[site.key]} highlighted={focusBooru === site.key} set={(change) => setBooru(site.key, change)} />
              {oldCopy(`booru:${site.key}`)}
            </Fragment>)}
          </div>
        </div>
      )}
      {!!fileHosts.length && (
        <div className="account-group">
          <h3 className="account-group-title">File hosts</h3>
          <div className="cards">
            {fileHosts.map((account) => <Fragment key={account.host}>
              <HostAccountCard account={account} />
              {oldCopy(`host:${account.host}`)}
            </Fragment>)}
          </div>
        </div>
      )}
      {draft.downloadExternalLinks && hosts.isLoading && <div className="muted">Loading file-host accounts…</div>}
      {draft.downloadExternalLinks && hosts.isError && <div className="warn-text">Couldn’t load file-host accounts.</div>}
      <div className="account-group">
        <h3 className="account-group-title">GitHub</h3>
        <GithubTokenCard />
        <CacheSubmissionTokenCard />
      </div>
    </>
  );
}

function GithubTokenCard() {
  const qc = useQueryClient();
  const [token, setToken] = useState("");
  const active = useQuery({ queryKey: ["githubTokenActive"], queryFn: api.githubTokenActive });
  const [pending, setPending] = useState(false);
  const change = async (value: string | null) => {
    setPending(true);
    setToken("");
    try {
      qc.setQueryData(["githubTokenActive"], await api.setGithubToken(value));
      void qc.invalidateQueries({ queryKey: ["buildStatus"] });
      void qc.invalidateQueries({ queryKey: ["changelog"] });
    } catch (e) {
      notify(String(e), "err");
    } finally {
      setPending(false);
    }
  };

  return (
    <section className="card">
      <h4>GitHub API token (optional)</h4>
      <p className="muted small">
        Use a read-only personal access token for release notes and build progress.
        Argonaut saves it in your system credential store. Signed updates still work without it.
      </p>
      <form className="row gap wrap" onSubmit={(e) => {
        e.preventDefault();
        if (token.trim() && !pending) void change(token.trim());
      }}>
        <SavedCredentialField saved={!!active.data && !token} label="Token">
          <input type="password" aria-label="GitHub personal access token" placeholder="GitHub personal access token"
            autoComplete="off" spellCheck={false} value={token} onChange={(e) => setToken(e.target.value)} maxLength={512} />
          <button className="btn small" type="submit" disabled={!token.trim() || pending}>Save token</button>
        </SavedCredentialField>
        {active.data && <button className="btn ghost small" type="button" disabled={pending}
          onClick={() => void change(null)}>Clear token</button>}
        <span className="muted small" role="status">
          {active.isSuccess ? (active.data ? "Using a GitHub token" : "Using anonymous GitHub access") : ""}
        </span>
      </form>
    </section>
  );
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
    <h4>Argonaut-Cache submission token (maintainer pilot)</h4>
    <p className="muted small">
      Use a separate fine-grained GitHub token limited to The-Nautilus-Society/Argonaut-Cache, with Contents and Pull requests set to Read and write.
      It is kept in your system credential store and is never used for updates or downloads. Enter it here, not in chat.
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

function AccountCard({ site, account }: { site: SiteInfo; account?: AccountInfo }) {
  const qc = useQueryClient();
  const [user, setUser] = useState("");
  const [pass, setPass] = useState("");
  const [remember, setRemember] = useState(false);
  const [adding, setAdding] = useState(false);
  const [picked, setPicked] = useState("");
  const [backfill, setBackfill] = useState(false);
  const key = ["savedSiteAccounts", site.id];
  const saved = useQuery({ queryKey: key, queryFn: () => api.savedSiteAccounts(site.id) });
  const accounts = saved.data ?? [];
  const active = account?.username;
  const selected = accounts.find((a) => a.username === picked)
    ?? accounts.find((a) => a.username === active) ?? accounts[0];
  const refresh = () => {
    void qc.invalidateQueries({ queryKey: ["accounts"] });
    void qc.invalidateQueries({ queryKey: key });
    void qc.invalidateQueries({ queryKey: ["favorites", site.id] });
  };
  const login = useMutation({
    mutationFn: ({ username, password, keep }: { username: string; password: string; keep: boolean }) =>
      api.login(site.id, username, password, keep),
    onSuccess: (_, { username }) => {
      setPass("");
      setAdding(false);
      setPicked(username);
      notify(`Logged in to ${site.label}`);
    },
    onError: (e) => notify(String(e), "err"),
    onSettled: refresh,
  });
  const logout = useMutation({
    mutationFn: () => api.logout(site.id), onSettled: refresh,
    onError: (e) => notify(String(e), "err"),
  });
  const forget = useMutation({
    mutationFn: (name: string) => api.forgetSiteAccount(site.id, name),
    onSettled: refresh,
    onError: (e) => notify(String(e), "err"),
  });
  const busy = login.isPending || logout.isPending || forget.isPending;
  const favs = useQuery({
    queryKey: ["favorites", site.id, active],
    queryFn: () => api.favorites(site.id),
    enabled: !!active && site.supportsFavorites,
  });
  const importFavs = useMutation({
    mutationFn: () => api.importFavorites(site.id, backfill),
    onSuccess: (n) => {
      notify(n ? `Now following ${n} more creators` : "All favorites are already followed");
      qc.invalidateQueries({ queryKey: ["subscriptions"] });
    },
    onError: (e) => notify(String(e), "err"),
  });

  return (
    <section className="card account-row">
      <div className="account-name">
        <div className="account-label"><SiteDot site={site.id} /><h2>{site.label}</h2></div>
        <div className="muted small" title={site.baseUrl}>{site.baseUrl.replace(/^https?:[/][/]/, "")}</div>
      </div>
      <div className="account-row-body">
        {active && (
          <>
            <div className="row gap wrap">
              <span>Logged in as <b>{active}</b> <span className="muted">({formatRelative(account?.loggedInAt ?? 0)})</span></span>
              <button className="btn ghost small" type="button" disabled={busy} onClick={() => logout.mutate()}>Log out</button>
            </div>
            {site.supportsFavorites && (
              <div className="row gap wrap">
                <div className="muted small">
                  {favs.isLoading ? "Loading favorites…" : favs.isError ? String(favs.error) : `${favs.data?.length ?? 0} favorite creator${favs.data?.length === 1 ? "" : "s"} on the site`}
                </div>
                <label className="check small">
                  <input type="checkbox" checked={backfill} onChange={(e) => setBackfill(e.target.checked)} />
                  Also download their existing posts (can be very large)
                </label>
                <button className="btn small" onClick={() => importFavs.mutate()} disabled={busy || importFavs.isPending || !favs.data?.length}>
                  Follow all favorites
                </button>
              </div>
            )}
            {site.id === "cumst" && <div className="muted small">Reading cum.st bookmarks is experimental.</div>}
          </>
        )}
        {saved.isError && <div className="warn-text small">{String(saved.error)}</div>}
        {!adding && selected && (
          <div className="row gap wrap">
            <select aria-label={`Saved ${site.label} accounts`} value={selected.username} disabled={busy}
              onChange={(e) => setPicked(e.target.value)}>
              {accounts.map((a) => <option value={a.username} key={a.username}>{a.username}</option>)}
            </select>
            <CredentialSaved label="Password" />
            {selected.username !== active && <button className="btn primary small" type="button" disabled={busy}
              onClick={() => login.mutate({ username: selected.username, password: "", keep: true })}>
              {active ? "Switch account" : "Log in"}
            </button>}
            {selected.username === active && <span className="muted small">Active</span>}
            <button className="link small" type="button" disabled={busy}
              onClick={() => forget.mutate(selected.username)}>
              {selected.username === active ? "Forget and log out" : "Forget account"}
            </button>
            {selected.failed && <span className="warn-text small">Last automatic login failed: {selected.failed}</span>}
          </div>
        )}
        {(adding || (!active && !selected && !saved.isPending)) ? (
          <form className="row gap wrap" onSubmit={(e) => {
            e.preventDefault();
            if (!busy && user.trim() && pass) login.mutate({ username: user.trim(), password: pass, keep: remember });
          }}>
            <input aria-label="Username" placeholder="Username" value={user} onChange={(e) => setUser(e.target.value)} autoComplete="username" />
            <input aria-label="Password" placeholder="Password" type="password" value={pass}
              onChange={(e) => setPass(e.target.value)} autoComplete="current-password" />
            <label className="check small">
              <input type="checkbox" checked={remember} onChange={(e) => setRemember(e.target.checked)} />
              Remember password
            </label>
            <button className="btn primary small" type="submit" disabled={busy || !user.trim() || !pass}>
              {login.isPending ? "Logging in…" : "Log in"}
            </button>
            {adding && <button className="btn ghost small" type="button" disabled={busy}
              onClick={() => { setAdding(false); setPass(""); }}>Cancel</button>}
          </form>
        ) : <button className="btn ghost small" type="button" disabled={busy || saved.isPending}
          onClick={() => { setUser(""); setPass(""); setRemember(false); setAdding(true); }}>
          Add or update account
        </button>}
      </div>
    </section>
  );
}

function HostAccountCard({ account }: { account: HostAccountInfo }) {
  const qc = useQueryClient();
  const [user, setUser] = useState("");
  const [pass, setPass] = useState("");
  const [code, setCode] = useState("");
  const [needsCode, setNeedsCode] = useState(false);
  const [replaceKey, setReplaceKey] = useState(false);
  const saved = useSavedLogin("host", account.host, setUser, setPass);
  const refresh = () => qc.invalidateQueries({ queryKey: ["hostAccounts"] });
  const login = useMutation({
    mutationFn: () => api.hostLogin(account.host, user, pass, needsCode ? code : undefined, !account.apiKey && saved.remember),
    onSuccess: () => {
      setPass("");
      saved.refresh();
      setCode("");
      setNeedsCode(false);
      setReplaceKey(false);
      notify(account.apiKey ? `${account.label} API key saved` : `Logged in to ${account.label}`);
      refresh();
    },
    onError: (e) => {
      if (String(e).includes(NEEDS_2FA)) {
        setNeedsCode(true);
        return;
      }
      setCode("");
      notify(String(e), "err");
    },
  });
  const logout = useMutation({ mutationFn: () => api.hostLogout(account.host), onSuccess: refresh, onError: (e) => notify(String(e), "err") });
  const q = account.quota;
  return (
    <section className="card account-row">
      <div className="account-name account-label">
        <AccountIcon src={fileHostIcon(account.host)} label={account.label} />
        <h2>{account.label}</h2>
      </div>
      <div className="account-row-body">
        {account.username && !replaceKey ? (
          <div className="row gap wrap">
            <span>
              {account.apiKey ? "Using the API key of" : "Logged in as"} <b>{account.username}</b> (
              {formatRelative(account.loggedInAt ?? 0)})
            </span>
            {q && (
              <div className="muted small">
                {q.plan} plan
                {q.limit != null && ` · ${formatBytes(q.used ?? 0)} of ${formatBytes(q.limit)} transfer used`}
                {q.note && ` · ${q.note}`}
              </div>
            )}
            {account.quotaError && <div className="small err">{account.quotaError}</div>}
            {account.apiKey && <CredentialSaved label="Key" />}
            {account.apiKey && <button className="btn ghost small" type="button" onClick={() => setReplaceKey(true)}>
              Replace key
            </button>}
            <button className="btn ghost small" onClick={() => logout.mutate()} disabled={logout.isPending}>
              {account.apiKey ? "Remove key" : "Log out"}
            </button>
            {!account.apiKey && saved.saved && <button className="link small" type="button" onClick={() => void saved.forget()}>
              Forget password and log out
            </button>}
          </div>
        ) : (
          <form
            className="row gap wrap"
            onSubmit={(e) => {
              e.preventDefault();
              login.mutate();
            }}
          >
            {account.apiKey ? (
              <>
                <input
                  placeholder="API key"
                  type="password"
                  value={pass}
                  onChange={(e) => setPass(e.target.value)}
                  autoComplete="off"
                />
              </>
            ) : (
              <>
                <input
                  placeholder="Email"
                  value={user}
                  onChange={(e) => setUser(e.target.value)}
                  autoComplete="username"
                  disabled={needsCode}
                />
                <SavedCredentialField saved={saved.matches(user) && !pass} label="Password">
                  <input placeholder="Password" type="password" value={pass}
                    onChange={(e) => setPass(e.target.value)} autoComplete="current-password" disabled={needsCode} />
                </SavedCredentialField>
                {needsCode && (
                  <input
                    placeholder="6-digit code from your authenticator app"
                    value={code}
                    onChange={(e) => setCode(e.target.value.replace(/\D/g, "").slice(0, 6))}
                    inputMode="numeric"
                    autoComplete="one-time-code"
                    autoFocus
                  />
                )}
                <RememberBox login={saved} />
              </>
            )}
            <button
              className="btn primary small"
              disabled={
                login.isPending || (!pass && (account.apiKey || !saved.matches(user))) || (!account.apiKey && !user) || (needsCode && code.length !== 6)
              }
            >
              {login.isPending ? "Checking…" : account.apiKey ? "Save key" : needsCode ? "Verify code" : "Log in"}
            </button>
            {replaceKey && <button className="btn ghost small" type="button" disabled={login.isPending}
              onClick={() => { setReplaceKey(false); setPass(""); }}>Cancel</button>}
            {needsCode && (
              <button
                type="button"
                className="btn ghost small"
                onClick={() => {
                  setNeedsCode(false);
                  setCode("");
                }}
              >
                Cancel
              </button>
            )}
            <span className="muted small account-hint">
              {account.host === "gofile" ? "Use the token from your Gofile Premium profile and keep it private."
                : account.apiKey ? "Create a key at pixeldrain.com → Account → API keys."
                  : "MEGA can take a few seconds to sign in. Two-step login requires a fresh code."}
            </span>
          </form>
        )}
      </div>
    </section>
  );
}
