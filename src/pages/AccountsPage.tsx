import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, type AccountInfo, type SiteInfo } from "../lib/api";
import { useSites } from "../lib/site";
import { formatRelative } from "../lib/media";
import { notify } from "../components/Toasts";

export function AccountsPage() {
  const sites = useSites();
  const accounts = useQuery({ queryKey: ["accounts"], queryFn: api.accounts });
  return (
    <div className="page">
      <header className="page-head">
        <h1>Accounts</h1>
        <p className="muted">
          Log in to import your site favorites as follows. Passwords are sent to the site once and never stored; only the
          session cookie is kept in the local database.
        </p>
      </header>
      <div className="cards">
        {sites.data
          ?.filter((s) => s.enabled && s.supportsLogin)
          .map((s) => <AccountCard key={s.id} site={s} account={accounts.data?.find((a) => a.site === s.id)} />)}
      </div>
    </div>
  );
}

function AccountCard({ site, account }: { site: SiteInfo; account?: AccountInfo }) {
  const qc = useQueryClient();
  const [user, setUser] = useState("");
  const [pass, setPass] = useState("");
  const [backfill, setBackfill] = useState(false);
  const refresh = () => qc.invalidateQueries({ queryKey: ["accounts"] });
  const login = useMutation({
    mutationFn: () => api.login(site.id, user, pass),
    onSuccess: () => {
      setPass("");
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
            All favorites, creators and posts, are listed under <b>My creators → ★ Site favorites</b>.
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
          <button className="btn primary" disabled={!user || !pass || login.isPending}>
            {login.isPending ? "Logging in…" : "Log in"}
          </button>
        </form>
      )}
    </section>
  );
}
