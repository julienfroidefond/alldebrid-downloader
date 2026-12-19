export const fmtBytes = (n = 0) => {
  if (n <= 0) return "0 o";
  const u = ["o", "Ko", "Mo", "Go", "To"];
  const i = Math.min(u.length - 1, Math.floor(Math.log(n) / Math.log(1024)));
  const v = n / 1024 ** i;
  return `${new Intl.NumberFormat("fr-FR", { maximumFractionDigits: i ? (v >= 100 ? 0 : v >= 10 ? 1 : 2) : 0 }).format(v)} ${u[i]}`;
};
export const fmtSpeed = (n = 0) => (n > 0 ? `${fmtBytes(n)}/s` : "0 o/s");
export const fmtDate = (ts?: number) =>
  ts
    ? new Date(ts * 1000).toLocaleString("fr-FR", {
        day: "2-digit",
        month: "2-digit",
        year: "numeric",
        hour: "2-digit",
        minute: "2-digit",
      })
    : "—";
export const age = (ts?: number) => {
  if (!ts) return "—";
  const s = Math.max(0, Math.floor(Date.now() / 1000) - ts);
  return s < 10
    ? "à l'instant"
    : `il y a ${s < 3600 ? `${Math.floor(s / 60)} min` : `${Math.floor(s / 3600)} h`}`;
};
export async function api(path: string, init?: RequestInit) {
  const r = await fetch(path, { ...init, credentials: "same-origin" });
  if (r.status === 401) throw new Error("SESSION");
  return r;
}
export async function json<T>(path: string, init?: RequestInit): Promise<T> {
  const r = await api(path, init);
  const data = await r.json().catch(() => ({}));
  if (!r.ok) throw new Error(data.error || `Erreur HTTP ${r.status}`);
  return data;
}
export const formBody = (data: Record<string, string>) =>
  new URLSearchParams(data).toString();
