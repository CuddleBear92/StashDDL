import { MotionPaused, useBackgroundMotionPaused } from "./lib/uiMotion";
import { NetworkPause, ResumeNetworkToastAction } from "./components/NetworkPause";
import { useEffect, useState } from "react";
import argonautLogo from "./assets/argonaut-logo.webp";
import { BrowserRouter, Navigate, NavLink, Route, Routes, useLocation, useNavigate } from "react-router-dom";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, type Settings } from "./lib/api";
import { setDateFormat } from "./lib/media";
import { CurrentSiteContext, isSiteId, isSource, useCurrentSite, useEnabledSites, useSites, type Source } from "./lib/site";
import { useTauriEvent } from "./lib/events";
import { BooruCheckOverlay, BooruCheckWaiting } from "./components/BooruCheckWaiting";
import { Notifier, Toasts, notify } from "./components/Toasts";
import { copyText, currentPageLink, urlIn } from "./lib/clipboard";
import { LoginStatusRing, refreshHostAccount, useLoginStatuses, type LoginStatuses } from "./components/LoginStatus";
import { HomePage } from "./pages/HomePage";
import { BrowsePage } from "./pages/BrowsePage";
import { FeedPage } from "./pages/FeedPage";
import { CreatorPage } from "./pages/CreatorPage";
import { PostPage } from "./pages/PostPage";
import { FollowingPage } from "./pages/FollowingPage";
import { CreatorListsPage } from "./pages/CreatorListsPage";
import { DownloadsPage } from "./pages/DownloadsPage";
import { SettingsPage } from "./pages/SettingsPage";
import { BlacklistPage } from "./pages/BlacklistPage";
import { LibraryPage } from "./pages/LibraryPage";
import { BoorusPage } from "./pages/BoorusPage";
import { CreatorMenuProvider } from "./components/CreatorMenu";
import { UpdateBanner } from "./components/UpdateBanner";
import { BuildTracker } from "./components/BuildTracker";
import { StatusPanel } from "./components/StatusPanel";
import { VersionBadge } from "./components/VersionBadge";
import { HydrusLights } from "./components/HydrusLights";
import { ScrollRestorer } from "./components/ScrollRestorer";
import { BackToTop } from "./components/BackToTop";
import { PageErrorBoundary } from "./components/PageErrorBoundary";
import { AllSitesIcon, SiteDot } from "./components/CreatorSites";
import { usePersistent } from "./lib/usePersistent";
import { appCreatorPath, appPostPath, place, reopen } from "./lib/nav";
import { rememberPage, routeSite } from "./lib/lastPage";
import { canGoBack, useBackspace } from "./lib/useBackspace";
import { boundAnywhere, isKey, mouseBinding, resolve, useShortcuts } from "./lib/shortcuts";
import { useSuggestionCount } from "./components/VersionSuggestionsView";

function ThumbnailMigrationBanner() {
  const qc = useQueryClient();
  const key = ["libraryThumbnailMigration"];
  const status = useQuery({ queryKey: key, queryFn: () => api.libraryThumbnailMigration(), staleTime: Infinity, retry: false });
  const choice = useMutation({
    mutationFn: (convert: boolean) => api.libraryThumbnailMigration(convert),
    onSuccess: (result, convert) => {
      qc.setQueryData(key, result);
      if (convert) notify(`Moved ${result.converted.toLocaleString()} saved thumbnails.${result.kept ? ` Kept ${result.kept.toLocaleString()} unchanged.` : ""}`);
    },
    onError: (error) => notify(String(error), "err"),
  });
  if (!status.data?.offer) return null;
  return (
    <aside className="card pad" aria-label="Move saved thumbnails">
      <b>Move saved thumbnails?</b>
      <p>Move existing WebPs into the new folders without re-encoding. Old video thumbnails are replaced with fresh stills from the original videos as you browse.</p>
      <div className="row gap">
        <button className="btn primary" disabled={choice.isPending} onClick={() => choice.mutate(true)}>
          {choice.isPending ? "Moving… see Activity" : "Move now"}
        </button>
        <button className="btn" disabled={choice.isPending} onClick={() => choice.mutate(false)}>Not now</button>
      </div>
    </aside>
  );
}

/** Follows stashddl:// links (link files in download folders) into the app. */
function LinkOpener() {
  const navigate = useNavigate();
  const { setSite } = useCurrentSite();
  const go = (route: string | null) => {
    if (!route) return;
    const site = route.split("/")[2];
    if (isSiteId(site)) setSite(site);
    navigate(route);
  };
  useEffect(() => {
    api.takePendingRoute().then(go).catch(() => {});
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  useTauriEvent<string>("open-route", (r) => {
    api.takePendingRoute().catch(() => {});
    go(r);
  });
  return null;
}

/** Saved logins renewed in the background: lists refresh; a failure is told
 *  in the app (never a window over other programs). */
function LoginWatcher() {
  const qc = useQueryClient();
  useTauriEvent<{ kind: string; target: string }>("logins-changed", ({ kind, target }) => {
    void qc.invalidateQueries({ queryKey: ["savedLogin", kind, target] });
    if (kind === "site") {
      void qc.invalidateQueries({ queryKey: ["accounts"] });
      void qc.invalidateQueries({ queryKey: ["savedSiteAccounts", target] });
      void qc.invalidateQueries({ queryKey: ["favorites", target] });
    } else if (kind === "booru") {
      // Renewal saves a new session; the settings change updates that site's query key.
      void qc.invalidateQueries({ queryKey: ["settings"] });
    } else if (kind === "host") {
      void refreshHostAccount(qc, target).catch(() => {});
    }
  });
  useTauriEvent<{ label: string; error: string }>("login-failed", (f) => {
    qc.invalidateQueries({ queryKey: ["savedLogin"] });
    qc.invalidateQueries({ queryKey: ["savedSiteAccounts"] });
    notify(`Couldn't log in to ${f.label} again with the saved password (${f.error}): log in under Settings → Accounts`, "err");
  });
  return null;
}

/** Mouse buttons bound as shortcuts (middle, back, forward) act as key
 *  presses: they're handed to the same key handlers, and their own effect
 *  (scrolling, the browser's back) is held back. Unbound, they do as usual. */
function MouseKeys() {
  const keys = useShortcuts();
  useEffect(() => {
    const onMouse = (e: MouseEvent) => {
      const b = mouseBinding(e);
      if (!b || !boundAnywhere(keys, b)) return;
      e.preventDefault();
      if (e.type !== "mousedown") return;
      const name = b.split("+").pop()!;
      // Dispatch below window, like a real key press. At the window target,
      // the page's earlier Back listener can run before the viewer's capture listener.
      const target = e.target instanceof Element && e.target.isConnected ? e.target : document.body;
      target.dispatchEvent(
        new KeyboardEvent("keydown", { key: name, ctrlKey: e.ctrlKey, altKey: e.altKey, shiftKey: e.shiftKey, metaKey: e.metaKey, bubbles: true, cancelable: true }),
      );
    };
    for (const t of ["mousedown", "mouseup", "auxclick"]) window.addEventListener(t, onMouse as EventListener);
    return () => {
      for (const t of ["mousedown", "mouseup", "auxclick"]) window.removeEventListener(t, onMouse as EventListener);
    };
  }, [keys]);
  return null;
}

/** Backspace goes back a page; pages showing a viewer or overlay close that first. */
function BackKey() {
  const navigate = useNavigate();
  useBackspace(() => {
    if (canGoBack()) navigate(-1);
  });
  return null;
}

/**
 * Ctrl+C with nothing selected copies the open post's or creator's preferred
 * page link; Ctrl+Shift+C copies the other kind. Ctrl+V outside text fields
 * opens a pasted link (a post or
 * creator on one of the sites, or on Patreon, Fanbox, OnlyFans and the
 * other services; a booru post or search) in the app.
 */
function ClipboardLinks() {
  const navigate = useNavigate();
  const { site, setSite } = useCurrentSite();
  const { data: settings } = useQuery({ queryKey: ["settings"], queryFn: api.settings, staleTime: Infinity });
  useEffect(() => {
    const keys = resolve(settings?.shortcuts);
    const preferSite = settings?.copySiteLinks ?? false;
    const inField = (t: EventTarget | null) => {
      const el = t as HTMLElement | null;
      return !!el && (el.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(el.tagName));
    };
    const onCopy = (e: ClipboardEvent) => {
      if (inField(e.target) || (window.getSelection()?.toString() ?? "") !== "") return;
      const url = currentPageLink(preferSite);
      if (!url || !e.clipboardData) return;
      e.preventDefault();
      e.clipboardData.setData("text/plain", url);
      notify(preferSite ? "Site link copied" : "Argonaut link copied");
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.repeat || inField(e.target) || (window.getSelection()?.toString() ?? "") !== "") return;
      const alternate = isKey(e, keys["app.copyOtherPage"]);
      if (!alternate && !isKey(e, keys["app.copyPage"])) {
        // A remapped/disabled shortcut must not fall through to the native
        // copy event and still copy a page link. Real selected text is untouched.
        if ((e.ctrlKey || e.metaKey) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "c" && currentPageLink(false)) e.preventDefault();
        return;
      }
      const other = alternate ? !preferSite : preferSite;
      const url = currentPageLink(other);
      if (!url) return;
      e.preventDefault();
      void copyText(url).then(() => notify(other ? "Site link copied" : "Argonaut link copied"))
        .catch(err => notify(String(err), "err"));
    };
    const onPaste = async (e: ClipboardEvent) => {
      if (inField(e.target)) return;
      const url = urlIn(e.clipboardData?.getData("text") ?? "");
      if (!url) return;
      e.preventDefault();
      notify("Opening the pasted link…");
      try {
        const b = /^(?:argonaut|stashddl):/i.test(url) ? null : await api.booruLink(url);
        if (b) {
          navigate(`/boorus?${new URLSearchParams({ q: b[1], booru: b[0] })}`);
          return;
        }
        const t = await api.openLink(url, isSiteId(site) ? site : null);
        if (!t) {
          notify("No post or creator found for that link on the active sites", "err");
          return;
        }
        setSite(t.site);
        navigate(t.postId ? appPostPath(t.site, t.service, t.creatorId, t.postId) : appCreatorPath(t.site, t.service, t.creatorId));
      } catch (err) {
        notify(String(err), "err");
      }
    };
    const paste = (e: ClipboardEvent) => void onPaste(e);
    document.addEventListener("keydown", onKey);
    document.addEventListener("copy", onCopy);
    document.addEventListener("paste", paste);
    return () => {
      document.removeEventListener("keydown", onKey);
      document.removeEventListener("copy", onCopy);
      document.removeEventListener("paste", paste);
    };
  }, [navigate, site, setSite, settings]);
  return null;
}

function loadSite(): Source {
  const fromRoute = routeSite(window.location.pathname);
  if (fromRoute) return fromRoute;
  try {
    const s = localStorage.getItem("site") ?? undefined;
    return isSource(s) ? s : "kemono";
  } catch {
    return "kemono";
  }
}

function RememberLastPage({ settings }: { settings: Settings | undefined }) {
  const { pathname, search, hash } = useLocation();
  useEffect(() => {
    if (settings) rememberPage(pathname + search + hash, settings);
  }, [pathname, search, hash, settings]);
  return null;
}

export function App() {
  const [site, setSiteState] = useState<Source>(loadSite);
  // Dates everywhere follow the setting; pages are drawn again when it changes.
  const settings = useQuery({ queryKey: ["settings"], queryFn: api.settings });
  const motionPaused = useBackgroundMotionPaused(settings.data?.keepBackgroundAnimations ?? false);
  const signIns = useLoginStatuses(settings.data);
  const dateFormat = settings.data?.dateFormat ?? "system";
  setDateFormat(dateFormat);
  const setSite = (s: Source) => {
    setSiteState(s);
    try {
      localStorage.setItem("site", s);
    } catch {
      /* ignore */
    }
  };
  return (
    <CurrentSiteContext.Provider value={{ site, setSite }}>
      <BrowserRouter>
        <CreatorMenuProvider>
        <MotionPaused.Provider value={motionPaused}>
        <div className={motionPaused ? "shell motion-paused" : "shell"}>
          <Sidebar signIns={settings.data?.statusPanel ? signIns : undefined} />
          <LinkOpener />
          <RememberLastPage settings={settings.data} />
          <ClipboardLinks />
          <BackKey />
          <LoginWatcher />
          <MouseKeys />
          <ScrollRestorer />
          <main className="content" key={dateFormat} tabIndex={-1}>
            <ThumbnailMigrationBanner />
            <PageErrorBoundary>
            <Routes>
              <Route path="/" element={<HomePage signIns={signIns} />} />
              <Route path="/browse/:site" element={<BrowsePage />} />
              <Route path="/feed/:site" element={<FeedPage />} />
              <Route path="/files/:site" element={<FeedPage files />} />
              <Route path="/c/:site/:service/:id" element={<CreatorPage />} />
              <Route path="/p/:site/:service/:creatorId/:postId" element={<PostPage />} />
              <Route path="/following" element={<FollowingPage />} />
              <Route path="/creator-lists" element={<CreatorListsPage />} />
              <Route path="/downloads" element={<DownloadsPage />} />
              <Route path="/accounts" element={<Navigate to="/settings#accounts" replace />} />
              <Route path="/settings" element={<SettingsPage />} />
              <Route path="/blacklist" element={<BlacklistPage />} />
              <Route path="/library" element={<LibraryPage />} />
              <Route path="/boorus" element={<BoorusPage />} />
              <Route path="*" element={<Navigate to="/" replace />} />
            </Routes>
            </PageErrorBoundary>
            <BackToTop />
          </main>
          <Toasts resumeNetwork={<ResumeNetworkToastAction />} />
          <Notifier resumeNetwork={<ResumeNetworkToastAction />} />
          <BooruCheckWaiting />
          <BooruCheckOverlay />
        </div>
        </MotionPaused.Provider>
        </CreatorMenuProvider>
      </BrowserRouter>
    </CurrentSiteContext.Provider>
  );
}

/** A sidebar link back to the last place visited in its section, with its
 * search, filters and scroll position. With `fresh`, clicking it while that
 * page is open starts it over (first tab, no filters, at the top). */
function MemLink({ section, to, fresh, children }: { section: string; to: string; fresh?: boolean; children: React.ReactNode }) {
  const nav = useNavigate();
  const location = useLocation();
  return (
    <NavLink
      to={to}
      onClick={(e) => {
        if (e.ctrlKey || e.metaKey || e.shiftKey) return;
        e.preventDefault();
        if (fresh && location.pathname === to) {
          nav(to);
          return;
        }
        const p = place(section, to);
        reopen(nav, p.path, p.state);
      }}
    >
      {children}
    </NavLink>
  );
}

/** Overlapping circles: every site at once. */
function Sidebar({ signIns }: { signIns?: LoginStatuses }) {
  const { site, setSite } = useCurrentSite();
  const sites = useSites();
  const enabled = useEnabledSites();
  // The current site was switched off in Settings: move to one that's on.
  useEffect(() => {
    if (site === "all" ? enabled.length < 2 : enabled.length && !enabled.includes(site)) setSite(enabled[0] ?? "kemono");
  }, [enabled, site, setSite]);
  const nav = useNavigate();
  const location = useLocation();
  const qc = useQueryClient();
  const summary = useQuery({ queryKey: ["dlSummary"], queryFn: api.downloadSummary, refetchInterval: 5000 });
  useTauriEvent("downloads-changed", () => qc.invalidateQueries({ queryKey: ["dlSummary"] }));
  useTauriEvent("creator-links-changed", () => {
    for (const key of ["creatorProfiles", "creatorProfileSocialLinks", "linkMapStatus", "linkedAccounts", "removedLinks", "accountSuggestions", "allCreators", "mergedCreatorPosts", "creatorCopies", "managedCreators"]) {
      void qc.invalidateQueries({ queryKey: [key] });
    }
  });
  const s = summary.data;
  const pending = s ? s.active + s.queued : 0;
  const suggested = useSuggestionCount();
  // The site list folded under "All sites" (the open site stays shown).
  const [folded, setFolded] = usePersistent("sitesFolded", false);

  return (
    <nav className="sidebar">
      <NavLink to="/" end className="brand" aria-label="The Argonaut Home" title="Home">
        <img src={argonautLogo} alt="" width={156} height={104} />
      </NavLink>
      <div className="site-switch">
        {/* With two or more sites on: all of them merged, as one more source. */}
        {(enabled.length > 1 ? (["all", ...enabled] as Source[]) : enabled)
          .filter((id) => !folded || enabled.length < 2 || id === "all" || id === site)
          .map((id) => (
          <button
            key={id}
            className={`${site === id ? "active" : ""}${id !== "all" && enabled.length > 1 ? " site-sub" : ""}`}
            onClick={() => {
              // Clicking the open site on its creator or post list: back to the top.
              if (site === id && new RegExp(`^/(browse|feed|files)/${id}/?$`).test(location.pathname)) {
                document.querySelector(".content")?.scrollTo({ top: 0, behavior: "smooth" });
                return;
              }
              setSite(id);
              // Back to where this site was left (creator, filters, scroll);
              // clicking the open site's tab again goes to its creator list.
              const here = new RegExp(`^/(browse|feed|files|c|p)/${id}(/|$)`).test(location.pathname);
              const p = here ? place(`browse:${id}`, `/browse/${id}`) : place(`site:${id}`, `/browse/${id}`);
              reopen(nav, p.path, p.state);
            }}
          >
            {id === "all" ? <AllSitesIcon /> : <SiteDot site={id} />}
            {id === "all" ? "All sites" : (sites.data?.find((x) => x.id === id)?.label ?? id)}
            {id === "all" && (
              <span
                role="button"
                className={`fold-arrow${folded ? " folded" : ""}`}
                title={folded ? "Show the sites" : "Hide the sites (the open one stays)"}
                onClick={(e) => {
                  e.stopPropagation();
                  setFolded(!folded);
                }}
              >
                ▾
              </span>
            )}
          </button>
        ))}
      </div>
      <div className="nav-group">Browse</div>
      <MemLink section={`browse:${site}`} to={`/browse/${site}`}>Creators</MemLink>
      <MemLink section={`feed:${site}`} to={`/feed/${site}`}>Posts</MemLink>
      <MemLink section={`files:${site}`} to={`/files/${site}`}>Files</MemLink>
      <MemLink section="page:/boorus" to="/boorus">
        Boorus
      </MemLink>
      <div className="nav-group">Library</div>
      <MemLink section="page:/library" to="/library" fresh>
        Downloaded
      </MemLink>
      <MemLink section="page:/following" to="/following" fresh>
        My Creator
        {suggested > 0 && (
          <span className="count" title={`${suggested} suggestion${suggested === 1 ? "" : "s"} (My Creator → Suggestions)`}>
            {suggested}
          </span>
        )}
      </MemLink>
      <NavLink to="/creator-lists">Creator lists</NavLink>
      <NavLink to="/downloads">
        Downloads
        {pending > 0 && <span className="count">{pending}</span>}
        {s && s.failed > 0 && <span className="count err">{s.failed}</span>}
      </NavLink>
      <NavLink to="/blacklist">Blacklist</NavLink>
      <div className="grow" />
      <StatusPanel />
      <div className="sidebar-network-status">
        {signIns && <LoginStatusRing status={signIns} compact />}
        <NetworkPause compact />
      </div>
      <HydrusLights />
      <BuildTracker />
      <UpdateBanner />
      <div className="sidebar-footer">
        <NavLink className="sidebar-settings" to="/settings" title="Settings" aria-label="Settings">
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
            <path d="M9.7 3h4.6l.5 2.3 1.7 1 2.3-.7 2.3 4-1.7 1.6v1.9l1.7 1.6-2.3 4-2.3-.7-1.7 1-.5 2.3H9.7l-.5-2.3-1.7-1-2.3.7-2.3-4 1.7-1.6v-1.9L2.9 9.6l2.3-4 2.3.7 1.7-1L9.7 3Z" />
            <circle cx="12" cy="12" r="3" />
          </svg>
        </NavLink>
        <VersionBadge />
      </div>
    </nav>
  );
}
