import { createContext, useContext } from "react";

/** Set inside a post shown over a page (PostOverlay): closes it. */
export const OverlayClose = createContext<(() => void) | null>(null);

export const useOverlayClose = () => useContext(OverlayClose);
