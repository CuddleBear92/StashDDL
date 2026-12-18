import { useEffect, useRef } from "react";

export function CreatorSearchToolbar({
  q, setQ, service, setService, sort, setSort, services,
}: {
  q: string;
  setQ: (value: string) => void;
  service: string;
  setService: (value: string) => void;
  sort: string;
  setSort: (value: string) => void;
  services?: readonly string[];
}) {
  // Focus without undoing the restored scroll position when returning to the list.
  const searchBox = useRef<HTMLInputElement>(null);
  useEffect(() => searchBox.current?.focus({ preventScroll: true }), []);
  return (
    <div className="toolbar">
      <input
        className="search"
        placeholder="Search name or id…"
        value={q}
        onChange={(e) => setQ(e.target.value)}
        ref={searchBox}
      />
      <select value={service} onChange={(e) => setService(e.target.value)}>
        <option value="">All services</option>
        {services?.map((s) => (
          <option key={s} value={s}>
            {s}
          </option>
        ))}
      </select>
      <select value={sort} onChange={(e) => setSort(e.target.value)}>
        <option value="favorited">Most favorited</option>
        <option value="updated">Recently updated</option>
        <option value="indexed">Recently added</option>
        <option value="name">Name</option>
      </select>
    </div>
  );
}
