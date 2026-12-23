import type { Torrent } from "../../types";
import { phaseOf, phaseOrder, sizeOf } from "../../lib";

export type SortField =
  | "priority"
  | "name"
  | "size"
  | "added"
  | "progress"
  | "speed"
  | "eta"
  | "category"
  | "completed"
  | "seeders";
export type SortDirection = "asc" | "desc";
export type SortRule = { field: SortField; direction: SortDirection };

export type SortFieldOption = {
  value: SortField;
  label: string;
  defaultDirection: SortDirection;
};

export const SORT_FIELDS: SortFieldOption[] = [
  { value: "priority", label: "Priorité", defaultDirection: "asc" },
  { value: "name", label: "Nom", defaultDirection: "asc" },
  { value: "size", label: "Taille", defaultDirection: "desc" },
  { value: "added", label: "Date d’ajout", defaultDirection: "desc" },
  { value: "progress", label: "Progression", defaultDirection: "desc" },
  { value: "speed", label: "Vitesse", defaultDirection: "desc" },
  { value: "eta", label: "Temps restant", defaultDirection: "asc" },
  { value: "category", label: "Catégorie", defaultDirection: "asc" },
  { value: "completed", label: "Date de fin", defaultDirection: "desc" },
  { value: "seeders", label: "Seeders", defaultDirection: "desc" },
];

/** Même ordre que l’ancien tri par défaut : étape prioritaire, puis ajout le plus récent. */
export const DEFAULT_SORT: SortRule[] = [
  { field: "priority", direction: "asc" },
  { field: "added", direction: "desc" },
];

const cloneDefault = () => DEFAULT_SORT.map((rule) => ({ ...rule }));
const fieldOption = (field: SortField) => SORT_FIELDS.find((f) => f.value === field);

export const sortFieldLabel = (field: SortField) => fieldOption(field)?.label ?? field;
export const defaultDirectionFor = (field: SortField): SortDirection =>
  fieldOption(field)?.defaultDirection ?? "asc";

export function parseSort(raw: string | null): SortRule[] {
  if (!raw) return cloneDefault();
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return cloneDefault();
    const seen = new Set<SortField>();
    const rules: SortRule[] = [];
    for (const item of parsed) {
      if (!item || typeof item !== "object") continue;
      const { field, direction } = item as { field?: unknown; direction?: unknown };
      if (typeof field !== "string" || !fieldOption(field as SortField) || seen.has(field as SortField)) continue;
      if (direction !== "asc" && direction !== "desc") continue;
      seen.add(field as SortField);
      rules.push({ field: field as SortField, direction });
    }
    return rules.length ? rules : cloneDefault();
  } catch {
    return cloneDefault();
  }
}

export function loadSort(): SortRule[] {
  try {
    return parseSort(localStorage.getItem("ad-sort"));
  } catch {
    return cloneDefault();
  }
}

export function saveSort(rules: SortRule[]) {
  try {
    localStorage.setItem("ad-sort", JSON.stringify(rules));
  } catch {
    /* stockage indisponible : le tri reste actif pour la session */
  }
}

const collator = new Intl.Collator("fr", { numeric: true, sensitivity: "base" });

function progressOf(t: Torrent): number {
  const phase = phaseOf(t);
  if (phase === "done") return 1;
  if (phase === "local") return t.progress ?? 0;
  if (phase === "cloud") return t.cloud_progress ?? 0;
  return 0;
}

function sortValue(t: Torrent, field: SortField): string | number | null {
  switch (field) {
    case "priority":
      return phaseOrder[phaseOf(t)];
    case "name":
      return t.name || t.hash;
    case "size":
      return sizeOf(t) || null;
    case "added":
      return t.added_on || null;
    case "progress":
      return progressOf(t);
    case "speed":
      return (t.dlspeed || 0) + (t.ad_speed || 0);
    case "eta":
      return t.eta_seconds != null && t.eta_seconds >= 0 ? t.eta_seconds : null;
    case "category":
      return t.category?.trim() || null;
    case "completed":
      return t.completion_on || null;
    case "seeders":
      return t.seeders ?? null;
  }
}

/**
 * Compare deux torrents sur une suite ordonnée de critères. Les valeurs
 * absentes (ETA inconnue, catégorie vide…) restent en fin de liste quel que
 * soit le sens du critère.
 */
export function compareTorrents(a: Torrent, b: Torrent, rules: readonly SortRule[]): number {
  for (const rule of rules) {
    const va = sortValue(a, rule.field);
    const vb = sortValue(b, rule.field);
    if (va == null || vb == null) {
      if (va == null && vb == null) continue;
      return va == null ? 1 : -1;
    }
    const order =
      typeof va === "number" && typeof vb === "number" ? va - vb : collator.compare(String(va), String(vb));
    if (order !== 0) return rule.direction === "asc" ? order : -order;
  }
  return 0;
}

export function sortTorrents(torrents: readonly Torrent[], rules: readonly SortRule[]): Torrent[] {
  return [...torrents].sort((a, b) => compareTorrents(a, b, rules));
}
