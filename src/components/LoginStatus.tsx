import { useEffect, useId, useRef, useState, type CSSProperties } from "react";
import { createPortal } from "react-dom";
import { Ring, type RingTone } from "./Ring";
import { useQueries, useQuery } from "@tanstack/react-query";
import { api, type BooruSite, type HostAccountInfo, type Settings, type SiteInfo } from "../lib/api";
import { useSites } from "../lib/site";
import { PASSWORD_LOGIN, useBoorus } from "./Boorus";

const CHECK_MS = 30 * 60_000;
export type LoginStatus = { key: string; label: string; tone: RingTone; text: string };
const byLabel = (a: { label: string }, b: { label: string }) => a.label.localeCompare(b.label);

export function loginSites(sites: SiteInfo[], s: Settings) {
  return sites.filter((site) => site.supportsLogin && !s.disabledSites.includes(site.id)).sort(byLabel);
}

export function loginBoorus(boorus: BooruSite[], s: Settings) {
  return boorus.filter((b) => !b.noAccount && s.boorus.sites[b.key]?.enabled).sort(byLabel);
}

export function loginHosts(hosts: HostAccountInfo[], s: Settings) {
  return hosts.filter((h) => s.downloadExternalLinks && !s.disabledSources.includes(h.host)).sort(byLabel);
}

export function useHostAccounts(s?: Settings) {
  return useQuery({
    queryKey: ["hostAccounts"],
    queryFn: api.hostAccounts,
    enabled: !!s?.downloadExternalLinks,
    staleTime: CHECK_MS,
  });
}

/** Home never renders user names, account details or provider error messages. */
export function useLoginStatuses(settings?: Settings): LoginStatus[] {
  const sites = useSites();
  const accounts = useQuery({ queryKey: ["accounts"], queryFn: api.accounts, staleTime: 60_000 });
  const hosts = useHostAccounts(settings);
  const { sites: boorus } = useBoorus();
  const mirror = settings ? loginSites(sites.data ?? [], settings) : [];
  const enabledBoorus = settings ? loginBoorus(boorus, settings) : [];
  const signedIn = (id: string) => !!accounts.data?.find((a) => a.site === id)?.username;
  const favorites = useQueries({
    queries: mirror.map((s) => ({
      queryKey: ["favorites", s.id],
      queryFn: () => api.favorites(s.id),
      enabled: signedIn(s.id) && s.supportsFavorites,
      staleTime: CHECK_MS,
      retry: false,
    })),
  });
  const booruChecks = useQueries({
    queries: enabledBoorus.map((b) => {
      const a = settings!.boorus.sites[b.key]!;
      return {
        queryKey: ["booruAccount", b.key, a.user, a.apiKey],
        queryFn: () => api.booruAccountInfo(b.key),
        enabled: !!a.user && !!a.apiKey && (b.family === "danbooru" || PASSWORD_LOGIN.has(b.family)),
        staleTime: CHECK_MS,
        retry: false,
      };
    }),
  });

  const rows: LoginStatus[] = [];
  const add = (key: string, label: string, tone: RingTone, text: string) => rows.push({ key, label, tone, text });
  mirror.forEach((s, i) => {
    const key = `site:${s.id}`;
    if (accounts.isError) add(key, s.label, "err", "Couldn’t check sign-in");
    else if (accounts.isPending) add(key, s.label, "warn", "Checking…");
    else if (!signedIn(s.id)) add(key, s.label, "warn", "Not signed in");
    else if (s.supportsFavorites && favorites[i].isError) add(key, s.label, "err", "Couldn’t check sign-in");
    else if (s.supportsFavorites && favorites[i].isLoading) add(key, s.label, "warn", "Checking…");
    else add(key, s.label, "ok", "");
  });
  enabledBoorus.forEach((b, i) => {
    const a = settings!.boorus.sites[b.key]!;
    const key = `booru:${b.key}`;
    if (!a.user || !a.apiKey) {
      if (b.needsAccount) add(key, b.label, "err", "Sign-in required");
      else add(key, b.label, "warn", "Not signed in");
    } else if (booruChecks[i].isError) add(key, b.label, "err", "Couldn’t check sign-in");
    else if (booruChecks[i].isLoading) add(key, b.label, "warn", "Checking…");
    else add(key, b.label, "ok", "");
  });
  if (settings) {
    for (const h of loginHosts(hosts.data ?? [], settings)) {
      if (!h.username) add(`host:${h.host}`, h.label, "warn", h.apiKey ? "No API key" : "Not signed in");
      else if (h.quotaError) add(`host:${h.host}`, h.label, "err", "Couldn’t check account");
      else add(`host:${h.host}`, h.label, "ok", "");
    }
  }
  return rows.sort(byLabel);
}

/** One segment per enabled sign-in, the same status on Home and in the sidebar. */
export function LoginStatusRing({ rows, compact }: { rows: LoginStatus[]; compact?: boolean }) {
  const id = useId();
  const [anchor, setAnchor] = useState<CSSProperties | null>(null);
  const hideTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const stopHiding = () => { if (hideTimer.current) clearTimeout(hideTimer.current); };
  const hideSoon = () => { stopHiding(); hideTimer.current = setTimeout(() => setAnchor(null), 180); };
  useEffect(() => () => { if (hideTimer.current) clearTimeout(hideTimer.current); }, []);
  if (!rows.length) return null;
  const exceptions = rows.filter((r) => r.tone !== "ok");
  const good = rows.length - exceptions.length;
  const summary = `${good} of ${rows.length} sign-ins green`;
  const segments = (["ok", "warn", "err"] as const).flatMap((tone) => rows.filter((r) => r.tone === tone).map(() => tone));
  const show = (el: HTMLButtonElement) => {
    stopHiding();
    const rect = el.getBoundingClientRect();
    const width = Math.min(310, window.innerWidth - 16);
    const below = window.innerHeight - rect.bottom - 12;
    const above = (compact ? rect.bottom : rect.top - 4) - 8;
    const openBelow = !compact && below >= above;
    setAnchor({
      left: Math.max(8, Math.min(compact ? rect.right + 6 : rect.right - width, window.innerWidth - width - 8)),
      top: openBelow ? rect.bottom + 4 : undefined,
      bottom: openBelow ? undefined : window.innerHeight - above - 8,
      maxHeight: Math.min(420, openBelow ? below : above),
    });
  };
  return (
    <>
      <button
        className={`login-ring${compact ? " compact" : ""}`}
        type="button"
        aria-label={`Sign-ins: ${summary}`}
        aria-expanded={!!anchor}
        aria-controls={anchor ? id : undefined}
        onMouseEnter={(e) => show(e.currentTarget)}
        onMouseLeave={(e) => { if (!e.currentTarget.matches(":focus-visible")) hideSoon(); }}
        onFocus={(e) => { if (e.currentTarget.matches(":focus-visible")) show(e.currentTarget); }}
        onBlur={() => setAnchor(null)}
        onClick={(e) => show(e.currentTarget)}
        onKeyDown={(e) => { if (e.key === "Escape" && anchor) { e.stopPropagation(); setAnchor(null); } }}
      >
        <Ring segments={segments} size={compact ? 16 : 28} />
        <span>Sign-ins</span>
      </button>
      {anchor && createPortal(
        <section id={id} aria-label="Sign-in details" className="login-ring-pop" style={anchor} onMouseEnter={stopHiding} onMouseLeave={hideSoon}>
          <strong>Sign-in status</strong>
          <div className="muted small">{summary}</div>
          {!!exceptions.length && (
            <ul>
              {exceptions.map((r) => (
                <li key={r.key}>
                  <span className={`login-dot ${r.tone}`} aria-hidden="true" />
                  <b>{r.label}</b>
                  <span className="muted small">{r.text}</span>
                </li>
              ))}
            </ul>
          )}
        </section>, document.body,
      )}
    </>
  );
}
