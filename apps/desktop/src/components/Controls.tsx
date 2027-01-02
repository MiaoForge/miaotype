import type { ReactNode } from "react";

interface ToggleSwitchProps {
  checked: boolean;
  disabled?: boolean;
  label: string;
  onChange: (next: boolean) => void;
}

export function ToggleSwitch({ checked, disabled, label, onChange }: ToggleSwitchProps) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      disabled={disabled}
      className={`switch ${checked ? "checked" : ""}`}
      onClick={() => onChange(!checked)}
    >
      <span className="switch-thumb" />
    </button>
  );
}

interface SwitchRowProps {
  title: string;
  description?: string;
  tooltip?: string;
  checked: boolean;
  disabled?: boolean;
  onChange: (next: boolean) => void;
}

export function SwitchRow({
  title,
  description,
  tooltip,
  checked,
  disabled,
  onChange,
}: SwitchRowProps) {
  return (
    <div className="card-row" title={tooltip}>
      <div style={{ display: "flex", flexDirection: "column", gap: 2, minWidth: 0 }}>
        <span className="card-title">{title}</span>
        {description ? <span className="subtle">{description}</span> : null}
      </div>
      <ToggleSwitch checked={checked} disabled={disabled} label={title} onChange={onChange} />
    </div>
  );
}

interface MetricCardProps {
  label: string;
  value: string;
  unit?: string;
  tone?: "default" | "green" | "amber";
  tooltip?: string;
}

export function MetricCard({ label, value, unit, tone = "default", tooltip }: MetricCardProps) {
  const toneClass = tone === "green" ? "green" : tone === "amber" ? "amber" : "";
  return (
    <div className="metric-card" title={tooltip}>
      <span className="muted">{label}</span>
      <div className="metric-value-row">
        <span className={`metric-num ${toneClass}`}>{value}</span>
        {unit ? <span className="metric-unit">{unit}</span> : null}
      </div>
    </div>
  );
}

interface SegOption<T extends string | number> {
  value: T;
  label: string;
}

interface SegGroupProps<T extends string | number> {
  options: SegOption<T>[];
  disabled?: boolean;
  value: T;
  onChange: (next: T) => void;
  ariaLabel: string;
}

export function SegGroup<T extends string | number>({
  options,
  value,
  onChange,
  ariaLabel,
  disabled,
}: SegGroupProps<T>) {
  return (
    <div className="seg-group" role="group" aria-label={ariaLabel}>
      {options.map((opt) => (
        <button
          key={String(opt.value)}
          type="button"
          className={`seg-btn ${opt.value === value ? "active" : ""}`}
          disabled={disabled}
          aria-pressed={opt.value === value}
          onClick={() => onChange(opt.value)}
        >
          {opt.label}
        </button>
      ))}
    </div>
  );
}

export function StatusDot({ state }: { state: "ok" | "warn" | "err" | "muted" }) {
  return <span className={`dot dot-${state}`} aria-hidden="true" />;
}

export function Divider() {
  return <div className="row-divider" />;
}

export function PageCard({
  className = "",
  children,
}: {
  className?: string;
  children: ReactNode;
}) {
  return <section className={`card ${className}`.trim()}>{children}</section>;
}
