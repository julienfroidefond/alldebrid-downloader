import { useEffect, useRef, useState } from "react";
import { Icon } from "../Icon";
import {
  DEFAULT_SORT,
  SORT_FIELDS,
  defaultDirectionFor,
  sortFieldLabel,
  type SortDirection,
  type SortField,
  type SortRule,
} from "./sort";

const directionLabel: Record<SortDirection, string> = {
  asc: "croissant",
  desc: "décroissant",
};

export function SortMenu({ rules, onChange }: { rules: SortRule[]; onChange: (rules: SortRule[]) => void }) {
  const [open, setOpen] = useState(false);
  const wrapRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const used = new Set(rules.map((rule) => rule.field));

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (e: PointerEvent) => {
      if (!wrapRef.current?.contains(e.target as Node)) setOpen(false);
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setOpen(false);
        triggerRef.current?.focus();
      }
    };
    window.addEventListener("pointerdown", onPointerDown);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("pointerdown", onPointerDown);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [open]);

  const isDefault =
    rules.length === DEFAULT_SORT.length &&
    rules.every((rule, i) => rule.field === DEFAULT_SORT[i]!.field && rule.direction === DEFAULT_SORT[i]!.direction);
  const summary = rules
    .map((rule) => `${sortFieldLabel(rule.field)} ${rule.direction === "asc" ? "↑" : "↓"}`)
    .join(" puis ");

  function update(index: number, patch: Partial<SortRule>) {
    onChange(rules.map((rule, i) => (i === index ? { ...rule, ...patch } : rule)));
  }

  function changeField(index: number, field: SortField) {
    onChange(
      rules.map((rule, i) => (i === index ? { field, direction: defaultDirectionFor(field) } : rule)),
    );
  }

  function remove(index: number) {
    onChange(rules.filter((_, i) => i !== index));
  }

  function move(index: number, delta: -1 | 1) {
    const target = index + delta;
    if (target < 0 || target >= rules.length) return;
    const next = [...rules];
    [next[index], next[target]] = [next[target]!, next[index]!];
    onChange(next);
  }

  function add() {
    const field = SORT_FIELDS.find((option) => !used.has(option.value));
    if (!field) return;
    onChange([...rules, { field: field.value, direction: field.defaultDirection }]);
  }

  return (
    <div className="sort-wrap" ref={wrapRef}>
      <button
        ref={triggerRef}
        type="button"
        className={`btn btn-ghost btn-sm sort-trigger ${open ? "is-open" : ""}`}
        aria-haspopup="dialog"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
        title={`Trier — ${summary}`}
      >
        <Icon name="sort" />
        <span>Trier</span>
        {rules.length > 1 && <span className="sort-count">{rules.length}</span>}
      </button>

      {open && (
        <div className="sort-panel" role="dialog" aria-label="Trier les téléchargements">
          <div className="sort-head">
            <strong>Trier par</strong>
            <button
              type="button"
              className="sort-reset"
              onClick={() => onChange(DEFAULT_SORT.map((rule) => ({ ...rule })))}
              disabled={isDefault}
            >
              Réinitialiser
            </button>
          </div>

          <ol className="sort-rules">
            {rules.map((rule, index) => (
              <li className="sort-rule" key={index}>
                <span className="sort-rank" aria-hidden="true">
                  {index + 1}
                </span>
                <select
                  aria-label={`Critère ${index + 1}`}
                  value={rule.field}
                  onChange={(e) => changeField(index, e.target.value as SortField)}
                >
                  {SORT_FIELDS.filter((option) => option.value === rule.field || !used.has(option.value)).map(
                    (option) => (
                      <option key={option.value} value={option.value}>
                        {option.label}
                      </option>
                    ),
                  )}
                </select>
                <button
                  type="button"
                  className="icon-btn icon-btn-sm sort-dir"
                  title={`Sens : ${directionLabel[rule.direction]}`}
                  aria-label={`Sens : ${directionLabel[rule.direction]}`}
                  onClick={() => update(index, { direction: rule.direction === "asc" ? "desc" : "asc" })}
                >
                  <Icon name={rule.direction === "asc" ? "arrowUp" : "arrowDown"} />
                </button>
                <button
                  type="button"
                  className="icon-btn icon-btn-sm sort-move sort-up"
                  title="Monter ce critère"
                  aria-label="Monter ce critère"
                  disabled={index === 0}
                  onClick={() => move(index, -1)}
                >
                  <Icon name="chevron" />
                </button>
                <button
                  type="button"
                  className="icon-btn icon-btn-sm sort-move sort-down"
                  title="Descendre ce critère"
                  aria-label="Descendre ce critère"
                  disabled={index === rules.length - 1}
                  onClick={() => move(index, 1)}
                >
                  <Icon name="chevron" />
                </button>
                <button
                  type="button"
                  className="icon-btn icon-btn-sm icon-btn-danger sort-remove"
                  title="Retirer ce critère"
                  aria-label="Retirer ce critère"
                  disabled={rules.length <= 1}
                  onClick={() => remove(index)}
                >
                  <Icon name="close" />
                </button>
              </li>
            ))}
          </ol>

          {rules.length < SORT_FIELDS.length && (
            <button type="button" className="btn btn-ghost btn-sm sort-add" onClick={add}>
              <Icon name="plus" />
              Ajouter un axe
            </button>
          )}
          <p className="hint">Les critères sont appliqués dans l’ordre.</p>
        </div>
      )}
    </div>
  );
}
