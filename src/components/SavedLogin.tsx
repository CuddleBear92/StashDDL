import { useEffect, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { api, type LoginKind } from "../lib/api";
import { notify } from "./Toasts";

/** The remembered login for a form: fills the user name and password once
 *  it's read. The "Remember password" box is opt-in for new logins. */
export function useSavedLogin(kind: LoginKind, target: string, setUser: (v: string) => void, setPass: (v: string) => void) {
  const qc = useQueryClient();
  const saved = useQuery({ queryKey: ["savedLogin", kind, target], queryFn: () => api.savedLogin(kind, target), staleTime: 60_000 });
  const [rememberChoice, setRemember] = useState<boolean | null>(null);
  useEffect(() => {
    if (!saved.data) return;
    setUser(saved.data.username);
    setPass(saved.data.password);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [saved.data]);
  const forget = async () => {
    await api.forgetSavedLogin(kind, target);
    setPass("");
    setRemember(false);
    qc.invalidateQueries({ queryKey: ["savedLogin", kind, target] });
    notify("Saved password forgotten");
  };
  const refresh = () => qc.invalidateQueries({ queryKey: ["savedLogin", kind, target] });
  return { saved: saved.data ?? null, remember: rememberChoice ?? !!saved.data, setRemember, forget, refresh };
}

/** The "Remember password" box, with a way to forget a saved one. */
export function RememberBox({ login }: { login: ReturnType<typeof useSavedLogin> }) {
  return (
    <div className="row gap wrap small">
      <label className="check" title="Kept in the app's database: the form is filled in, and the app logs in again on its own when the session ends">
        <input type="checkbox" checked={login.remember} onChange={(e) => login.setRemember(e.target.checked)} />
        Remember password
      </label>
      {login.saved && (
        <button type="button" className="link small" onClick={() => void login.forget()}>
          Forget the saved password
        </button>
      )}
      {login.saved?.failed && <span className="warn-text">Last automatic login failed: {login.saved.failed}</span>}
    </div>
  );
}
