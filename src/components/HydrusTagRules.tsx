import { useQuery } from "@tanstack/react-query";
import { api, type HydrusClient, type HydrusService, type TagRule } from "../lib/api";
import { ask } from "../lib/ask";

/**
 * Per tag kind: its namespace, and the tag services it goes to (the
 * client's tag service, others, or none). Tag repositories are offered only
 * for objective kinds, and turning one on asks first.
 */
export function HydrusTagRules({
  client: c,
  services,
  onChange,
}: {
  client: HydrusClient;
  /** The client's tag services, from Hydrus (empty until it was reached). */
  services: HydrusService[];
  onChange: (rules: Record<string, TagRule>) => void;
}) {
  const kinds = useQuery({ queryKey: ["hydrusTagKinds"], queryFn: api.hydrusTagKinds, staleTime: Infinity });
  if (!kinds.data) return null;
  const tagServices = services.filter((s) => s.tagService);
  const set = (id: string, rule: TagRule | null) => {
    const next = { ...c.tagRules };
    if (!rule || (rule.services == null && !rule.namespace)) delete next[id];
    else next[id] = rule;
    onChange(next);
  };
  return (
    <div className="hydrus-tag-rules">
      {!tagServices.length && <p className="muted small">Test the connection to choose tag services per kind.</p>}
      {kinds.data.map((k) => {
        const rule = c.tagRules[k.id] ?? { services: null, namespace: null };
        const own = rule.services;
        const toggle = async (s: HydrusService, on: boolean) => {
          if (on && s.tagRepository) {
            const ok = await ask(
              `Send "${k.label}" tags to ${s.name}?\n\nIt's a public tag repository: everyone who uses it sees these tags, e.g.\n  ${k.example}\n\nOnly objective tags belong there.`,
            );
            if (!ok) return;
          }
          const cur = own ?? [];
          const next = on ? [...cur.filter((x) => x !== s.key), s.key] : cur.filter((x) => x !== s.key);
          set(k.id, { ...rule, services: next });
        };
        return (
          <div key={k.id} className="hydrus-tag-rule">
            <div>
              <b>{k.label}</b>
              <div className="muted small">
                <code>{k.namespace && rule.namespace ? k.example.replace(k.namespace, rule.namespace) : k.example}</code>
              </div>
            </div>
            {k.namespace ? (
              <input
                className="small"
                placeholder={k.namespace}
                title="Namespace (empty: the usual one)"
                value={rule.namespace ?? ""}
                onChange={(e) => set(k.id, { ...rule, namespace: e.target.value || null })}
              />
            ) : (
              <span className="muted small">no namespace to change</span>
            )}
            <div className="row gap wrap">
              <label className="check">
                <input type="radio" checked={own == null} onChange={() => set(k.id, { ...rule, services: null })} />
                The client's tag service
              </label>
              {tagServices
                .filter((s) => k.public || !s.tagRepository)
                .map((s) => (
                  <label key={s.key} className="check" title={s.tagRepository ? "A public tag repository" : undefined}>
                    <input type="checkbox" checked={!!own?.includes(s.key)} onChange={(e) => void toggle(s, e.target.checked)} />
                    {s.name}
                    {s.tagRepository && <span className="warn-text small"> (public)</span>}
                  </label>
                ))}
              <label className="check">
                <input type="radio" checked={!!own && own.length === 0} onChange={() => set(k.id, { ...rule, services: [] })} />
                Don't send
              </label>
            </div>
          </div>
        );
      })}
    </div>
  );
}
