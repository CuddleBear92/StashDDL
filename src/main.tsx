import React from "react";
import ReactDOM from "react-dom/client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { App } from "./App";
import { initMediaBase } from "./lib/media";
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

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <QueryClientProvider client={queryClient}>
      <App />
    </QueryClientProvider>
  </React.StrictMode>,
);
