import { useState } from "react";
import type { Level, Log } from "../types";
import { fmtDate } from "../lib";
import { Icon } from "./Icon";

export function LogsView({
  logs,
  reload,
}: {
  logs: Log[];
  reload: () => void;
}) {
  const [level, setLevel] = useState<Level>("ALL");
  const filtered = logs
    .filter((l) => level === "ALL" || l.level === level)
    .slice()
    .reverse();
  return (
    <div className="panel logs-panel">
      <div className="panel-head">
        <div>
          <h2>Journal d’activité</h2>
          <p className="help">Les 500 derniers événements du serveur</p>
        </div>
        <div className="row gap-sm">
          <select
            value={level}
            onChange={(e) => setLevel(e.target.value as Level)}
          >
            <option>ALL</option>
            <option>INFO</option>
            <option>WARN</option>
            <option>ERROR</option>
            <option>DEBUG</option>
          </select>
          <button
            className="btn btn-ghost btn-icon"
            onClick={reload}
            aria-label="Rafraîchir"
          >
            <Icon name="refresh" />
          </button>
        </div>
      </div>
      <div className="logs-list">
        {filtered.length ? (
          filtered.map((l, i) => (
            <div className="log-row" key={`${l.ts}-${i}`}>
              <span className="log-time">{fmtDate(l.ts)}</span>
              <span
                className={`badge badge-${l.level === "ERROR" ? "red" : l.level === "WARN" ? "amber" : "blue"}`}
              >
                {l.level}
              </span>
              <span className="log-msg">{l.message}</span>
            </div>
          ))
        ) : (
          <div className="logs-empty">Aucun événement pour ce filtre.</div>
        )}
      </div>
    </div>
  );
}
