import React from "react";
import ReactDOM from "react-dom/client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { App } from "./App";
import { startupPage } from "./lib/lastPage";
import { initMediaBase, setRemoteThroughApp } from "./lib/media";
import { api } from "./lib/api";
import "./styles.css";

const queryClient = new QueryClient({
  defaultOptions: {
    queries: {
      staleTime: 60_000,
      // Lists stay in memory for a while, so going back to a page shows it
      // as it was instead of loading it again.
      gcTime: 3 * 60 * 60_000,
      retry: 1,
      refetchOnWindowFocus: false,
    },
  },
});

await initMediaBase();
try {
  const settings = await api.settings();
  setRemoteThroughApp(settings.proxy?.mode === "manual");
  queryClient.setQueryData(["settings"], settings);
  if (["/", "/index.html"].includes(window.location.pathname) && !window.location.search && !window.location.hash) {
    const page = startupPage(settings);
    if (page) window.history.replaceState(window.history.state, "", page);
  }
} catch {
  /* direct */
}

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <QueryClientProvider client={queryClient}>
      <App />
    </QueryClientProvider>
  </React.StrictMode>,
);
