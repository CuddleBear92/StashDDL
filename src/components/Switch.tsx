/** iOS-style toggle switch in the app's accent colour. */
export function Switch({
  checked,
  onChange,
  label,
  title,
}: {
  checked: boolean;
  onChange: (v: boolean) => void;
  label?: React.ReactNode;
  title?: string;
}) {
  return (
    <label className="switch-wrap" title={title}>
      <button
        type="button"
        role="switch"
        aria-checked={checked}
        className={`switch ${checked ? "on" : ""}`}
        onClick={() => onChange(!checked)}
      >
        <span className="switch-knob" />
      </button>
      {label && <span>{label}</span>}
    </label>
  );
}
