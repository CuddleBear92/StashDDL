import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, NEEDS_2FA, type AccountInfo, type HostAccountInfo, type SiteInfo } from "../lib/api";
import { useSites } from "../lib/site";
import { formatBytes, formatRelative } from "../lib/media";
import { RememberBox, useSavedLogin } from "../components/SavedLogin";
import { notify } from "../components/Toasts";
import { LoginStatusList, useLoginStatus } from "../components/LoginStatus";
import { Link } from "react-router-dom";

export function AccountsPage() {
  const sites = useSites();
  const accounts = useQuery({ queryKey: ["accounts"], queryFn: api.accounts });
  const hosts = useQuery({ queryKey: ["hostAccounts"], queryFn: api.hostAccounts });
  const status = useLoginStatus();
  return (
    <div className="page">
      <header className="page-head">
        <h1>Accounts</h1>
        <p className="muted">
          Log in to import your site favorites as follows. With Remember password on, the password is kept
          in the local database: the form is filled in, and when a session ends the app logs in again on its own (you're
          only told if that fails).
        </p>
      </header>
      <section className="card login-status-card">
        <h2>Login status</h2>
        <LoginStatusList rows={status} />
        <p className="muted small">
          Booru keys and logins are set in <Link to="/settings#boorus">Settings → Boorus</Link>; the mirror sites and
          file hosts below.
        </p>
      </section>
      <div className="cards">
        {sites.data
          ?.filter((s) => s.enabled && s.supportsLogin)
          .map((s) => <AccountCard key={s.id} site={s} account={accounts.data?.find((a) => a.site === s.id)} />)}
      </div>
      <header className="page-head" style={{ marginTop: 28 }}>
        <h2>File hosts</h2>
        <p className="muted">
          Links in posts to these hosts are downloaded with your account, so they use its plan and transfer quota
          instead of the much smaller anonymous limits.
        </p>
      </header>
      <div className="cards">
        {hosts.data?.map((h) => <HostAccountCard key={h.host} account={h} />)}
        {hosts.isLoading && <div className="muted">Loading…</div>}
      </div>
    </div>
  );
}

function AccountCard({ site, account }: { site: SiteInfo; account?: AccountInfo }) {
  const qc = useQueryClient();
  const [user, setUser] = useState("");
  const [pass, setPass] = useState("");
  const [backfill, setBackfill] = useState(false);
  const saved = useSavedLogin("site", site.id, setUser, setPass);
  const refresh = () => qc.invalidateQueries({ queryKey: ["accounts"] });
  const login = useMutation({
    mutationFn: () => api.login(site.id, user, pass, saved.remember),
    onSuccess: () => {
      if (!saved.remember) setPass("");
      saved.refresh();
      notify(`Logged in to ${site.label}`);
      refresh();
    },
    onError: (e) => notify(String(e), "err"),
  });
  const logout = useMutation({ mutationFn: () => api.logout(site.id), onSuccess: refresh });
  const favs = useQuery({
    queryKey: ["favorites", site.id],
    queryFn: () => api.favorites(site.id),
    enabled: !!account?.username && site.supportsFavorites,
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
    <section className="card">
      <h2>{site.label}</h2>
      <div className="muted small">{site.baseUrl}</div>
      {account?.username ? (
        <>
          <p>
            Logged in as <b>{account.username}</b> ({formatRelative(account.loggedInAt ?? 0)})
          </p>
          {site.supportsFavorites ? (
            <div className="stack">
              <div className="muted small">
                {favs.isLoading ? "Loading favorites…" : favs.isError ? String(favs.error) : `${favs.data?.length ?? 0} favorite creators on the site`}
              </div>
              <label className="check">
                <input type="checkbox" checked={backfill} onChange={(e) => setBackfill(e.target.checked)} />
                Also download their existing posts (can be very large)
              </label>
              <button className="btn primary" onClick={() => importFavs.mutate()} disabled={importFavs.isPending || !favs.data?.length}>
                Follow all favorites
              </button>
            </div>
          ) : null}
          <p className="muted small">
            All favorites, creators and posts, are listed under <b>My Creator → ★ Site favorites</b>.
            {site.id === "cumst" && " Reading cum.st bookmarks is experimental."}
          </p>
          <button className="btn ghost" onClick={() => logout.mutate()}>
            Log out
          </button>
        </>
      ) : (
        <form
          className="stack"
          onSubmit={(e) => {
            e.preventDefault();
            login.mutate();
          }}
        >
          <input placeholder="Username" value={user} onChange={(e) => setUser(e.target.value)} autoComplete="username" />
          <input
            placeholder="Password"
            type="password"
            value={pass}
            onChange={(e) => setPass(e.target.value)}
            autoComplete="current-password"
          />
          <RememberBox login={saved} />
          <button className="btn primary" disabled={!user || !pass || login.isPending}>
            {login.isPending ? "Logging in…" : "Log in"}
          </button>
        </form>
      )}
    </section>
  );
}

function HostAccountCard({ account }: { account: HostAccountInfo }) {
  const qc = useQueryClient();
  const [user, setUser] = useState("");
  const [pass, setPass] = useState("");
  const [code, setCode] = useState("");
  const [needsCode, setNeedsCode] = useState(false);
  const saved = useSavedLogin("host", account.host, setUser, setPass);
  const refresh = () => qc.invalidateQueries({ queryKey: ["hostAccounts"] });
  const login = useMutation({
    mutationFn: () => api.hostLogin(account.host, user, pass, needsCode ? code : undefined, !account.apiKey && saved.remember),
    onSuccess: () => {
      if (account.apiKey || !saved.remember) setPass("");
      saved.refresh();
      setCode("");
      setNeedsCode(false);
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
  const logout = useMutation({ mutationFn: () => api.hostLogout(account.host), onSuccess: refresh });
  const q = account.quota;
  return (
    <section className="card">
      <h2>{account.label}</h2>
      {account.username ? (
        <>
          <p>
            {account.apiKey ? "Using the API key of" : "Logged in as"} <b>{account.username}</b> (
            {formatRelative(account.loggedInAt ?? 0)})
          </p>
          {q && (
            <div className="muted small">
              {q.plan} plan
              {q.limit != null && ` · ${formatBytes(q.used ?? 0)} of ${formatBytes(q.limit)} transfer used`}
              {q.note && ` · ${q.note}`}
            </div>
          )}
          {account.quotaError && <div className="small err">{account.quotaError}</div>}
          <button className="btn ghost" onClick={() => logout.mutate()} disabled={logout.isPending}>
            {account.apiKey ? "Remove key" : "Log out"}
          </button>
        </>
      ) : (
        <form
          className="stack"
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
              <div className="muted small">
                {account.host === "gofile"
                  ? "Copy the API token from your Gofile Premium profile. It grants access to that account, so keep it private. Free links can still be opened in your browser."
                  : "Make one at pixeldrain.com → Account → API keys. Downloads then use your account's plan and credit."}
              </div>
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
              <input
                placeholder="Password"
                type="password"
                value={pass}
                onChange={(e) => setPass(e.target.value)}
                autoComplete="current-password"
                disabled={needsCode}
              />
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
              <div className="muted small">
                Logging in can take a few seconds (MEGA asks for a proof of work). With two-step login on, the app can't
                log in again on its own: you're told when it needs the code.
              </div>
            </>
          )}
          <button
            className="btn primary"
            disabled={
              login.isPending || !pass || (!account.apiKey && !user) || (needsCode && code.length !== 6)
            }
          >
            {login.isPending ? "Checking…" : account.apiKey ? "Save key" : needsCode ? "Verify code" : "Log in"}
          </button>
          {needsCode && (
            <button
              type="button"
              className="btn ghost"
              onClick={() => {
                setNeedsCode(false);
                setCode("");
              }}
            >
              Cancel
            </button>
          )}
        </form>
      )}
    </section>
  );
}
