import { useMutation, useMutationState } from "@tanstack/react-query";
import { notify } from "../components/Toasts";
import { api } from "./api";

const mutationKey = ["installUpdate"];

export function useInstallUpdate() {
  return useMutation({
    mutationKey,
    mutationFn: (version?: string) => api.installUpdate(version),
    onError: (e) => {
      if (!String(e).includes("cancelled")) notify(String(e), "err");
    },
  });
}

export function usePendingUpdates() {
  return useMutationState({
    filters: { mutationKey, status: "pending", exact: true },
    select: (mutation) => mutation.state.variables as string | undefined,
  });
}
