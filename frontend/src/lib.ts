import { useCallback, useEffect, useRef, useState } from "react";
import type { Phase, Torrent } from "./types";

const nf = (digits: number) =>
  new Intl.NumberFormat("fr-FR", { maximumFractionDigits: digits });

/** Splits a byte count into a formatted value and its unit, so both can be styled. */
export const bytesParts = (n = 0): [string, string] => {
  if (!n || n <= 0) return ["0", "o"];
  const u = ["o", "Ko", "Mo", "Go", "To", "Po"];
  const i = Math.min(u.length - 1, Math.floor(Math.log(n) / Math.log(1024)));
  const v = n / 1024 ** i;
  return [nf(i ? (v >= 100 ? 0 : v >= 10 ? 1 : 2) : 0).format(v), u[i]];
};
export const fmtBytes = (n = 0) => bytesParts(n).join(" ");
export const fmtSpeed = (n = 0) => `${fmtBytes(n)}/s`;
export const fmtNumber = (n = 0) => nf(0).format(n);

export const fmtDuration = (secs?: number | null) => {
  if (secs == null || !Number.isFinite(secs)) return "—";
  const s = Math.max(0, Math.round(secs));
  if (s < 60) return `${s} s`;
  const m = Math.round(s / 60);
  if (m < 60) return `${m} min`;
  const h = Math.floor(m / 60);
  if (h < 24) return m % 60 ? `${h} h ${String(m % 60).padStart(2, "0")}` : `${h} h`;
  const d = Math.floor(h / 24);
  return h % 24 ? `${d} j ${h % 24} h` : `${d} j`;
};

export const fmtDate = (ts?: number | null) =>
  ts
    ? new Date(ts * 1000).toLocaleString("fr-FR", {
        day: "numeric",
        month: "short",
        hour: "2-digit",
        minute: "2-digit",
      })
    : "—";

export const fmtTime = (ts: number) =>
  new Date(ts * 1000).toLocaleTimeString("fr-FR", {
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });

export const fmtDay = (ts: number) => {
  const d = new Date(ts * 1000);
  const today = new Date();
  const yesterday = new Date();
  yesterday.setDate(today.getDate() - 1);
  if (d.toDateString() === today.toDateString()) return "Aujourd’hui";
  if (d.toDateString() === yesterday.toDateString()) return "Hier";
  return d.toLocaleDateString("fr-FR", { weekday: "long", day: "numeric", month: "long" });
};

export const ago = (ts?: number | null) => {
  if (!ts) return "—";
  const s = Math.max(0, Math.floor(Date.now() / 1000) - ts);
  if (s < 45) return "à l’instant";
  if (s < 3600) return `il y a ${Math.round(s / 60)} min`;
  if (s < 86400) return `il y a ${Math.round(s / 3600)} h`;
  const d = Math.round(s / 86400);
  return d === 1 ? "hier" : `il y a ${d} j`;
};

export const plural = (n: number, one: string, many = `${one}s`) =>
  `${fmtNumber(n)} ${n > 1 ? many : one}`;

/** Le serveur ne répond pas (réseau coupé, serveur arrêté, passerelle en erreur). */
export class NetworkError extends Error {
  constructor() {
    super("Serveur injoignable");
    this.name = "NetworkError";
  }
}
export const isNetworkError = (e: unknown): e is NetworkError => e instanceof NetworkError;

export async function api(path: string, init?: RequestInit) {
  let r: Response;
  try {
    r = await fetch(path, { ...init, credentials: "same-origin" });
  } catch (e) {
    if ((e as Error)?.name === "AbortError") throw e;
    throw new NetworkError();
  }
  if (r.status === 401 || r.status === 403) throw new Error("SESSION");
  // Passerelle (proxy inverse) sans réponse du serveur.
  if (r.status === 502 || r.status === 504) throw new NetworkError();
  return r;
}

/** Message d’erreur lisible d’une réponse JSON `{error}` ou `{errors: […]}`. */
export const errorMessage = (data: any, status: number): string =>
  (typeof data?.error === "string" && data.error) ||
  (Array.isArray(data?.errors) && data.errors.filter(Boolean).join(" · ")) ||
  `Erreur HTTP ${status}`;

export async function json<T>(path: string, init?: RequestInit): Promise<T> {
  const r = await api(path, init);
  const data = await r.json().catch(() => ({}));
  if (!r.ok) throw new Error(errorMessage(data, r.status));
  return data;
}
export const postJson = <T,>(path: string, body: unknown) =>
  json<T>(path, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
/** POST de formulaire (API compatible qBittorrent) ; lève une erreur si le serveur refuse. */
export async function postForm(path: string, data: Record<string, string>) {
  const r = await api(path, {
    method: "POST",
    headers: { "Content-Type": "application/x-www-form-urlencoded" },
    body: new URLSearchParams(data).toString(),
  });
  if (!r.ok) {
    const text = (await r.text().catch(() => "")).trim();
    throw new Error(text && text.length < 200 ? text : `Erreur HTTP ${r.status}`);
  }
  return r;
}

/* -------------------------------------------------------------------------- */
/* Torrent domain helpers                                                     */
/* -------------------------------------------------------------------------- */

export type { Phase };

export const phaseOf = (t: Torrent): Phase => t.phase;

export const phaseLabel: Record<Phase, string> = {
  cloud: "Chez AllDebrid",
  local: "Téléchargement",
  waiting: "En file",
  paused: "En pause",
  done: "Terminé",
  problem: "À vérifier",
};

export const phaseOrder: Record<Phase, number> = {
  local: 0,
  cloud: 1,
  problem: 2,
  waiting: 3,
  paused: 4,
  done: 5,
};
export const byPriority = (a: Torrent, b: Torrent) =>
  phaseOrder[phaseOf(a)] - phaseOrder[phaseOf(b)] ||
  (b.added_on || 0) - (a.added_on || 0);

export const sizeOf = (t: Torrent) => t.effective_size || 0;

/* -------------------------------------------------------------------------- */
/* Hooks                                                                       */
/* -------------------------------------------------------------------------- */

export const prefersReducedMotion = () =>
  typeof window !== "undefined" &&
  window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;

/** Smoothly tweens a number towards its target (ease-out, ~600 ms). */
export function useTweened(target: number, duration = 650) {
  const [value, setValue] = useState(target);
  const from = useRef(target);
  const current = useRef(target);
  useEffect(() => {
    if (prefersReducedMotion() || !Number.isFinite(target)) {
      current.current = target;
      setValue(target);
      return;
    }
    from.current = current.current;
    const start = performance.now();
    let raf = 0;
    const tick = (now: number) => {
      const p = Math.min(1, (now - start) / duration);
      const eased = 1 - Math.pow(1 - p, 3);
      const v = from.current + (target - from.current) * eased;
      current.current = v;
      setValue(v);
      if (p < 1) raf = requestAnimationFrame(tick);
    };
    raf = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(raf);
  }, [target, duration]);
  return value;
}

/**
 * Calls `fn` every `ms` milliseconds (`null` stops it). Ticks are skipped while
 * the tab is hidden, unless `background` is set.
 */
export function useInterval(fn: () => void, ms: number | null, { background = false } = {}) {
  const saved = useRef(fn);
  saved.current = fn;
  useEffect(() => {
    if (ms == null) return;
    const id = window.setInterval(() => {
      if (background || document.visibilityState === "visible") saved.current();
    }, ms);
    return () => clearInterval(id);
  }, [ms, background]);
}

type Flight<T> = { status: "stale" } | { status: "ok"; value: T } | { status: "error"; error: unknown };

/**
 * Sérialise des requêtes concurrentes vers une même ressource : chaque appel
 * reçoit un numéro de séquence et seule la réponse la plus récente est
 * « fraîche » (les réponses périmées sont signalées `stale` et à ignorer).
 * Avec `skipIfBusy`, l’appel est abandonné tant qu’une requête est en vol
 * (ticks de polling : les requêtes lentes ne s’empilent pas).
 */
export function useSingleFlight() {
  const seq = useRef(0);
  const busy = useRef(false);
  return useCallback(async <T,>(task: () => Promise<T>, { skipIfBusy = false } = {}): Promise<Flight<T>> => {
    if (skipIfBusy && busy.current) return { status: "stale" };
    const id = ++seq.current;
    busy.current = true;
    try {
      const value = await task();
      return id === seq.current ? { status: "ok", value } : { status: "stale" };
    } catch (error) {
      return id === seq.current ? { status: "error", error } : { status: "stale" };
    } finally {
      if (id === seq.current) busy.current = false;
    }
  }, []);
}

export async function copyText(text: string) {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}
