import { useEffect, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { api, type LoginKind } from "../lib/api";
import { notify } from "./Toasts";

/** The remembered login fills only the user name. The backend reads the password
 *  from the system credential store when the account signs in. */
export function useSavedLogin(kind: LoginKind, target: string, setUser: (v: string) => void, setPass: (v: string) => void) {
  const qc = useQueryClient();
  const saved = useQuery({ queryKey: ["savedLogin", kind, target], queryFn: () => api.savedLogin(kind, target), staleTime: 60_000 });
  const [rememberChoice, setRemember] = useState<boolean | null>(null);
  useEffect(() => {
    if (!saved.data) return;
    setUser(saved.data.username);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [saved.data]);
  const forget = async () => {
    try {
      await api.forgetSavedLogin(kind, target);
      setPass("");
      setRemember(false);
      for (const key of [["savedLogin", kind, target], ["accounts"], ["hostAccounts"], ["booruAccount"], ["settings"]]) {
        void qc.invalidateQueries({ queryKey: key });
      }
      notify("Saved password forgotten");
    } catch (e) {
      notify(String(e), "err");
    }
  };
  const refresh = () => qc.invalidateQueries({ queryKey: ["savedLogin", kind, target] });
  return { saved: saved.data ?? null, error: saved.error, matches: (user: string) => saved.data?.username === user, remember: rememberChoice ?? !!saved.data, setRemember, forget, refresh };
}

/** The "Remember password" box, with a way to forget a saved one. */
export function RememberBox({ login }: { login: ReturnType<typeof useSavedLogin> }) {
  return (
    <div className="row gap wrap small">
      <label className="check" title="Stored in your system credential store for automatic sign-in">
        <input type="checkbox" checked={login.remember} onChange={(e) => login.setRemember(e.target.checked)} />
        Remember password
      </label>
      {login.saved && (
        <button type="button" className="link small" onClick={() => void login.forget()}>
          Forget the saved password
        </button>
      )}
      {login.error && <span className="warn-text">{String(login.error)}</span>}
      {login.saved?.failed && <span className="warn-text">Last automatic login failed: {login.saved.failed}</span>}
    </div>
  );
}
