import { AnimatePresence, motion } from "motion/react";
import { useEffect, useId, useRef, type ReactNode } from "react";
import { useTweened } from "../lib";
import { Icon } from "./Icon";

export const spring = { type: "spring", stiffness: 520, damping: 40, mass: 0.8 } as const;
export const softSpring = { type: "spring", stiffness: 260, damping: 30 } as const;

/** Segmented control with a sliding indicator. */
export function Segmented<T extends string | number>({
  value,
  options,
  onChange,
  label,
  size = "md",
}: {
  value: T;
  options: { value: T; label: ReactNode; count?: number; tone?: string }[];
  onChange: (v: T) => void;
  label: string;
  size?: "sm" | "md";
}) {
  const id = useId();
  return (
    <div className={`segmented segmented-${size}`} role="tablist" aria-label={label}>
      {options.map((o) => {
        const active = o.value === value;
        return (
          <button
            key={String(o.value)}
            type="button"
            role="tab"
            aria-selected={active}
            className={`segment ${active ? "is-active" : ""} ${o.tone ? `tone-${o.tone}` : ""}`}
            onClick={() => onChange(o.value)}
          >
            {active && (
              <motion.span layoutId={`seg-${id}`} className="segment-pill" transition={spring} />
            )}
            <span className="segment-label">{o.label}</span>
            {o.count !== undefined && <span className="segment-count">{o.count}</span>}
          </button>
        );
      })}
    </div>
  );
}

export function Switch({
  checked,
  onChange,
  label,
  hint,
}: {
  checked: boolean;
  onChange: (v: boolean) => void;
  label: string;
  hint?: string;
}) {
  return (
    <label className="switch-row">
      <span className="switch-text">
        <span className="switch-label">{label}</span>
        {hint && <span className="hint">{hint}</span>}
      </span>
      <input
        type="checkbox"
        role="switch"
        className="switch-input"
        checked={checked}
        onChange={(e) => onChange(e.target.checked)}
      />
      <span className="switch" aria-hidden="true">
        <span className="switch-thumb" />
      </span>
    </label>
  );
}

export function Stepper({
  value,
  onChange,
  min,
  max,
  label,
  id,
  disabled = false,
}: {
  value: number;
  onChange: (v: number) => void;
  min: number;
  max: number;
  label: string;
  id?: string;
  disabled?: boolean;
}) {
  const clamp = (v: number) => Math.min(max, Math.max(min, v));
  return (
    <div className="stepper">
      <button type="button" aria-label={`Diminuer ${label}`} onClick={() => onChange(clamp(value - 1))} disabled={disabled || value <= min}>
        −
      </button>
      <input
        id={id}
        type="number"
        inputMode="numeric"
        min={min}
        max={max}
        value={value}
        aria-label={label}
        disabled={disabled}
        onChange={(e) => onChange(clamp(e.target.valueAsNumber || min))}
      />
      <button type="button" aria-label={`Augmenter ${label}`} onClick={() => onChange(clamp(value + 1))} disabled={disabled || value >= max}>
        +
      </button>
    </div>
  );
}

export function Dialog({
  open,
  onClose,
  title,
  children,
  wide,
  labelledBy,
}: {
  open: boolean;
  onClose: () => void;
  title?: string;
  children: ReactNode;
  wide?: boolean;
  labelledBy?: string;
}) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    const prev = document.activeElement as HTMLElement | null;
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", onKey);
    const t = window.setTimeout(() => {
      const root = ref.current;
      const field = root?.querySelector<HTMLElement>("textarea, input:not([hidden]):not([type=hidden])");
      const action = root?.querySelector<HTMLElement>(".dialog-actions .btn:last-child");
      (field || action)?.focus();
    }, 30);
    return () => {
      window.removeEventListener("keydown", onKey);
      clearTimeout(t);
      prev?.focus?.();
    };
  }, [open]);
  return (
    <AnimatePresence>
      {open && (
        <motion.div
          className="dialog-backdrop"
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0 }}
          transition={{ duration: 0.18 }}
          onMouseDown={(e) => e.target === e.currentTarget && onClose()}
        >
          <motion.div
            ref={ref}
            role="dialog"
            aria-modal="true"
            aria-label={title}
            aria-labelledby={labelledBy}
            className={`dialog ${wide ? "dialog-wide" : ""}`}
            initial={{ opacity: 0, y: 16, scale: 0.97 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: 8, scale: 0.98, transition: { duration: 0.14 } }}
            transition={softSpring}
          >
            <button type="button" className="dialog-close icon-btn" onClick={onClose} aria-label="Fermer">
              <Icon name="close" />
            </button>
            {children}
          </motion.div>
        </motion.div>
      )}
    </AnimatePresence>
  );
}

/** A number that rolls to its new value. */
export function Tween({ value, format }: { value: number; format: (n: number) => ReactNode }) {
  const v = useTweened(value);
  return <>{format(v)}</>;
}

export function Empty({
  icon,
  title,
  children,
  action,
}: {
  icon: string;
  title: string;
  children?: ReactNode;
  action?: ReactNode;
}) {
  return (
    <motion.div
      className="empty"
      initial={{ opacity: 0, y: 6 }}
      animate={{ opacity: 1, y: 0 }}
      transition={softSpring}
    >
      <div className="empty-icon">
        <Icon name={icon} />
      </div>
      <div className="empty-title">{title}</div>
      {children && <p className="empty-text">{children}</p>}
      {action}
    </motion.div>
  );
}

export function Unit({ parts }: { parts: [string, string] }) {
  return (
    <>
      {parts[0]}
      <span className="unit">{parts[1]}</span>
    </>
  );
}
