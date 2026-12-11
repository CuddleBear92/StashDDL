import { useState } from "react";
import { useQueries, useQuery } from "@tanstack/react-query";
import { NavLink } from "react-router-dom";
import { api, type BooruAccount } from "../lib/api";
import { useSites } from "../lib/site";
import { PASSWORD_LOGIN, booruIcon, useBoorus } from "./Boorus";

export type Light = "ok" | "err" | "off" | "wait";

export interface LoginRow {
  group: "Mirror sites" | "Boorus" | "File hosts";
  key: string;
  label: string;
  icon?: string | null;
  light: Light;
  text: string;
}

const NO_ACCOUNT: BooruAccount = { enabled: false, user: "", apiKey: "" };
/** How long a login check is trusted before it's asked again. */
const CHECK_MS = 30 * 60_000;

/**
 * Every login the app keeps (mirror sites, boorus, file hosts) and whether it
 * still works: green signed in, red needs attention (a login that stopped
 * working, a missing key), yellow checking, grey off or not logged in.
 */
export function useLoginStatus(): LoginRow[] {
  const sites = useSites();
  const accounts = useQuery({ queryKey: ["accounts"], queryFn: api.accounts, staleTime: 60_000 });
  const hosts = useQuery({ queryKey: ["hostAccounts"], queryFn: api.hostAccounts, staleTime: CHECK_MS });
  const { sites: boorus } = useBoorus();
  const settings = useQuery({ queryKey: ["settings"], queryFn: api.settings, staleTime: 60_000 });

  const mirror = (sites.data ?? []).filter((s) => s.enabled && s.supportsLogin);
  const loggedIn = (id: string) => accounts.data?.find((a) => a.site === id)?.username ?? null;
  // A logged-in site with favorites: reading them shows the session still works.
  const favs = useQueries({
    queries: mirror.map((s) => ({
      queryKey: ["favorites", s.id],
      queryFn: () => api.favorites(s.id),
      enabled: !!loggedIn(s.id) && s.supportsFavorites,
      staleTime: CHECK_MS,
      retry: false,
    })),
  });
  const icons = useQueries({
    queries: mirror.map((s) => ({ queryKey: ["siteIcon", s.id], queryFn: () => api.siteIcon(s.id), staleTime: Infinity })),
  });

  const acct = (k: string) => ({ ...NO_ACCOUNT, ...settings.data?.boorus.sites[k] });
  const checked = (x: (typeof boorus)[number]) => {
    const a = acct(x.key);
    return a.enabled && !!a.user && !!a.apiKey && (x.family === "danbooru" || PASSWORD_LOGIN.has(x.family));
  };
  const booruChecks = useQueries({
    queries: boorus.map((x) => {
      const a = acct(x.key);
      return {
        queryKey: ["booruAccount", x.key, a.user, a.apiKey],
        queryFn: () => api.booruAccountInfo(x.key),
        enabled: checked(x),
        staleTime: CHECK_MS,
        retry: false,
      };
    }),
  });

  const rows: LoginRow[] = [];
  mirror.forEach((s, i) => {
    const user = loggedIn(s.id);
    const f = favs[i];
    let light: Light = "off";
    let text = "Not logged in";
    if (user) {
      if (!s.supportsFavorites) [light, text] = ["ok", `Logged in as ${user}`];
      else if (f.isLoading) [light, text] = ["wait", "Checking…"];
      else if (f.error) [light, text] = ["err", `Login no longer works (${String(f.error)}): log in again`];
      else [light, text] = ["ok", `Logged in as ${user}`];
    }
    rows.push({ group: "Mirror sites", key: s.id, label: s.label, icon: icons[i]?.data, light, text });
  });

  boorus.forEach((x, i) => {
    const a = acct(x.key);
    const has = !!a.user && !!a.apiKey;
    const q = booruChecks[i];
    let light: Light = "off";
    let text: string;
    if (!a.enabled) text = "Off";
    else if (x.noAccount) text = "No login needed";
    else if (!has) {
      light = x.needsAccount ? "err" : "off";
      text = x.needsAccount ? "Needs the user id and API key" : PASSWORD_LOGIN.has(x.family) ? "Not logged in" : "Anonymous (no key)";
    } else if (!checked(x)) [light, text] = ["ok", `Key set for ${a.user} (not checked)`];
    else if (q.isLoading) [light, text] = ["wait", "Checking…"];
    else if (q.error) [light, text] = ["err", `Login no longer works (${String(q.error)})`];
    else {
      const info = q.data;
      [light, text] = ["ok", `Signed in as ${info?.name || a.user}${info?.levelName ? ` · ${info.levelName}` : ""}`];
    }
    rows.push({ group: "Boorus", key: x.key, label: x.label, icon: booruIcon(x.key, x.host), light, text });
  });

  for (const h of hosts.data ?? []) {
    let light: Light = "off";
    let text = h.apiKey ? "No API key" : "Not logged in";
    if (h.username) {
      if (h.quotaError) [light, text] = ["err", `${h.quotaError}`];
      else [light, text] = ["ok", `${h.apiKey ? "API key of" : "Logged in as"} ${h.username}`];
    }
    rows.push({ group: "File hosts", key: h.host, label: h.label, light, text });
  }
  return rows;
}

/** The status list, grouped. */
export function LoginStatusList({ rows, compact }: { rows: LoginRow[]; compact?: boolean }) {
  const groups = ["Mirror sites", "Boorus", "File hosts"] as const;
  return (
    <div className={`login-status${compact ? " compact" : ""}`}>
      {groups.map((g) => {
        const list = rows.filter((r) => r.group === g && (!compact || r.light !== "off"));
        if (!list.length) return null;
        return (
          <div key={g} className="login-status-group">
            <div className="login-status-head">{g}</div>
            <div className="login-status-rows">
              {list.map((r) => (
                <div key={r.key} className={`login-status-row${r.light === "err" ? " bad" : ""}`}>
                  <span className={`status-dot ${r.light}`} />
                  {r.icon ? <img className="login-status-icon" src={r.icon} alt="" /> : <span className="login-status-icon" />}
                  <b className="ellipsis">{r.label}</b>
                  <span className={`small ${r.light === "err" ? "warn-text" : "muted"} ellipsis`} title={r.text}>
                    {r.text}
                  </span>
                </div>
              ))}
            </div>
          </div>
        );
      })}
    </div>
  );
}

/** The sidebar's Accounts link: a warning when a login stopped working, and
 * the status list while hovered. */
export function AccountsNav() {
  const rows = useLoginStatus();
  const bad = rows.filter((r) => r.light === "err").length;
  // Fixed, beside the link: the sidebar scrolls and would clip it.
  const [hover, setHover] = useState<{ left: number; top: number } | null>(null);
  return (
    <div
      className="accounts-nav"
      onMouseEnter={(e) => {
        const r = e.currentTarget.getBoundingClientRect();
        setHover({ left: r.right - 2, top: Math.max(8, Math.min(r.top - 8, window.innerHeight - 420)) });
      }}
      onMouseLeave={() => setHover(null)}
    >
      <NavLink to="/accounts">
        Accounts
        {bad > 0 && (
          <span className="count err" title={`${bad} login${bad === 1 ? "" : "s"} need attention`}>
            !
          </span>
        )}
      </NavLink>
      {hover && (
        <div className="accounts-pop" style={hover}>
          <LoginStatusList rows={rows} compact />
          {!rows.some((r) => r.light !== "off") && <div className="muted small">No logins yet.</div>}
        </div>
      )}
    </div>
  );
}
