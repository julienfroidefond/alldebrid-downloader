import { useEffect, useMemo, useRef, useState } from "react";
import type { Log } from "../types";
import { copyText, fmtDay, json, useInterval, useSingleFlight } from "../lib";
import { Icon } from "./Icon";
import { Empty, Segmented, Switch } from "./ui";

type Lvl = "ALL" | "ERROR" | "WARN" | "INFO";

const time = (ts: number) =>
  new Date(ts * 1000).toLocaleTimeString("fr-FR", { hour: "2-digit", minute: "2-digit", second: "2-digit" });

/** Highlights quoted torrent names (« … ») so they stand out in a line. */
function Message({ text }: { text: string }) {
  const parts = text.split(/(«[^»]+»)/g);
  return (
    <>
      {parts.map((p, i) =>
        p.startsWith("«") ? (
          <mark key={i}>{p.slice(1, -1).trim()}</mark>
        ) : (
          <span key={i}>{p}</span>
        ),
      )}
    </>
  );
}

export function LogsView({ onError }: { onError: (e: unknown) => void }) {
  const [logs, setLogs] = useState<Log[] | null>(null);
  const [level, setLevel] = useState<Lvl>("ALL");
  const [query, setQuery] = useState("");
  const [live, setLive] = useState(true);

  const flight = useSingleFlight();
  // Une erreur n’est signalée qu’une fois tant que le journal ne répond pas.
  const failing = useRef(false);
  const load = async ({ poll = false } = {}) => {
    const r = await flight(() => json<Log[]>("/api/ui/logs"), { skipIfBusy: poll });
    if (r.status === "ok") {
      failing.current = false;
      setLogs(r.value);
    } else if (r.status === "error" && !failing.current) {
      failing.current = true;
      onError(r.error);
    }
  };
  useEffect(() => {
    load();
  }, []);
  useInterval(() => load({ poll: true }), live ? 3000 : null);

  const counts = useMemo(() => {
    const c = { ALL: 0, ERROR: 0, WARN: 0, INFO: 0 } as Record<Lvl, number>;
    for (const l of logs || []) {
      c.ALL++;
      if (l.level in c) c[l.level as Lvl]++;
    }
    return c;
  }, [logs]);

  const groups = useMemo(() => {
    const q = query.trim().toLowerCase();
    const out: { day: string; items: Log[] }[] = [];
    for (const l of [...(logs || [])].reverse()) {
      if (level !== "ALL" && l.level !== level) continue;
      if (q && !l.message.toLowerCase().includes(q)) continue;
      const day = fmtDay(l.ts);
      if (!out.length || out[out.length - 1].day !== day) out.push({ day, items: [] });
      out[out.length - 1].items.push(l);
    }
    return out;
  }, [logs, level, query]);

  return (
    <>
      <header className="page-head">
        <h1>Journal</h1>
        <Switch checked={live} onChange={setLive} label="Suivi en direct" />
      </header>

      <section className="list-panel logs">
        <div className="list-toolbar">
          <Segmented<Lvl>
            label="Niveau"
            value={level}
            onChange={setLevel}
            options={[
              { value: "ALL", label: "Tout", count: counts.ALL },
              { value: "ERROR", label: "Erreurs", count: counts.ERROR, tone: "problem" },
              { value: "WARN", label: "Alertes", count: counts.WARN, tone: "warn" },
              { value: "INFO", label: "Infos", count: counts.INFO },
            ]}
          />
          <label className="search">
            <Icon name="search" />
            <input type="search" placeholder="Filtrer" aria-label="Filtrer le journal" value={query} onChange={(e) => setQuery(e.target.value)} />
          </label>
        </div>

        {logs === null ? (
          <div className="skeleton-page" />
        ) : groups.length ? (
          <div className="log-groups">
            {groups.map((g) => (
              <div key={g.day} className="log-group">
                <h2 className="log-day">{g.day}</h2>
                <ol className="log-list">
                  {g.items.map((l, i) => (
                    <li key={`${l.ts}-${i}`} className={`log log-${l.level.toLowerCase()}`}>
                      <time dateTime={new Date(l.ts * 1000).toISOString()}>{time(l.ts)}</time>
                      <span className="log-level">{l.level === "ERROR" ? "Erreur" : l.level === "WARN" ? "Alerte" : l.level === "DEBUG" ? "Debug" : "Info"}</span>
                      <span className="log-msg">
                        <Message text={l.message} />
                      </span>
                      <button className="icon-btn icon-btn-sm log-copy" aria-label="Copier la ligne" onClick={() => copyText(`${new Date(l.ts * 1000).toISOString()} [${l.level}] ${l.message}`)}>
                        <Icon name="copy" />
                      </button>
                    </li>
                  ))}
                </ol>
              </div>
            ))}
          </div>
        ) : (
          <Empty icon={level === "ERROR" ? "check" : "logs"} title={level === "ERROR" && !query ? "Aucune erreur récente" : "Aucun événement ne correspond"} />
        )}
        <p className="hint logs-foot">Les 500 derniers événements du serveur sont conservés.</p>
      </section>
    </>
  );
}
