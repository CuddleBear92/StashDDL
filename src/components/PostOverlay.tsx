import { appPostPath } from "../lib/nav";
import { useCallback, useEffect, useRef } from "react";
import { createPortal } from "react-dom";
import { MemoryRouter, Route, Routes, UNSAFE_LocationContext, UNSAFE_RouteContext, useLocation, useNavigate } from "react-router-dom";
import type { SiteId } from "../lib/api";
import { OverlayClose } from "../lib/overlay";
import { PostPage } from "../pages/PostPage";

export interface OverlayPost {
  site: SiteId;
  service: string;
  creatorId: string;
  postId: string;
}

export const overlayPostPath = (p: OverlayPost) =>
  appPostPath(p.site, p.service, p.creatorId, p.postId);

/**
 * A post shown over the current page, with the normal post rendering, so
 * whatever the page holds (an unsaved rule, a filter) stays as it was.
 * The post runs in a router of its own: Newer/Older and links to other
 * posts stay in the overlay; a link anywhere else closes it and goes there
 * in the app. Esc, Backspace or a click outside closes it.
 */
export function PostOverlay({ post, onClose }: { post: OverlayPost; onClose: () => void }) {
  const appNav = useNavigate();
  const appPath = useLocation().pathname;
  const closeRef = useRef(onClose);
  closeRef.current = onClose;
  const close = useCallback(() => closeRef.current(), []);
  // Leaving the post: back to this page (just close), or elsewhere.
  const leave = (path: string) => {
    closeRef.current();
    if (path.split("?")[0] !== appPath) appNav(path);
  };
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      // The media viewer inside takes Esc first.
      if (e.key !== "Escape" || document.querySelector(".viewer")) return;
      e.preventDefault();
      closeRef.current();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);
  return createPortal(
    <div className="post-overlay" onClick={() => closeRef.current()}>
      <div className="post-overlay-panel" onClick={(e) => e.stopPropagation()}>
        <button className="icon-btn post-overlay-close" title="Close (Esc)" onClick={() => closeRef.current()}>
          ✕
        </button>
        {/* A router of its own inside the app's (allowed once the outer
            one, and the page's route, are hidden from it). */}
        <UNSAFE_LocationContext.Provider value={null as never}>
          <UNSAFE_RouteContext.Provider value={{ outlet: null, matches: [], isDataRoute: false }}>
            <OverlayClose.Provider value={close}>
            <MemoryRouter initialEntries={[overlayPostPath(post)]}>
              <Routes>
                <Route path="/p/:site/:service/:creatorId/:postId" element={<PostPage />} />
                <Route path="*" element={<Leave to={leave} />} />
              </Routes>
            </MemoryRouter>
            </OverlayClose.Provider>
          </UNSAFE_RouteContext.Provider>
        </UNSAFE_LocationContext.Provider>
      </div>
    </div>,
    document.body,
  );
}

function Leave({ to }: { to: (path: string) => void }) {
  const loc = useLocation();
  useEffect(() => to(loc.pathname + loc.search), []);
  return null;
}
