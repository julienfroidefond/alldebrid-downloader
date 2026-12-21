export type View = "torrents" | "stats" | "settings" | "logs";
export type Level = "ALL" | "INFO" | "WARN" | "ERROR" | "DEBUG";

export type TorrentFile = {
  name: string;
  size: number;
  downloaded: number;
  selected: boolean;
  status: string;
  error?: string | null;
};

export type TorrentState =
  | "queued"
  | "fetching"
  | "downloading"
  | "paused"
  | "completed"
  | "error";

/** Where a torrent sits in the pipeline: AllDebrid (cloud) → disk (local). Computed server-side. */
export type Phase = "cloud" | "local" | "waiting" | "paused" | "done" | "problem";

export type Torrent = {
  hash: string;
  name: string;
  state: TorrentState;
  availability?: string;
  progress?: number;
  downloaded?: number;
  size?: number;
  total_size?: number;
  dlspeed?: number;
  added_on?: number;
  completion_on?: number | null;
  ready_on?: number | null;
  category?: string;
  tags?: string;
  error?: string | null;
  stage?: string;
  phase: Phase;
  /** Selected size, falling back to the total size while unknown. */
  effective_size: number;
  /** AllDebrid-side progress (0–1). */
  cloud_progress: number;
  /** Archive extraction in progress (no byte progress). */
  extracting: boolean;
  save_path?: string;
  content_path?: string;
  ad_status?: string;
  ad_downloaded?: number;
  ad_speed?: number;
  ad_ready?: boolean;
  seeders?: number | null;
  eta_seconds?: number | null;
  files_done?: number;
  files_total?: number;
  retry_count?: number;
  next_retry_at?: number | null;
  /** Relances automatiques consécutives déjà tentées. */
  auto_retries?: number;
  /** Plafond de relances automatiques atteint : plus aucune relance programmée. */
  auto_retry_exhausted?: boolean;
  /** Échec définitif signalé à Sonarr/Radarr : torrent retiré de l’API qBittorrent. */
  reported_to_arr?: boolean;
  files?: TorrentFile[];
};

export type AdUser = {
  username: string;
  email?: string;
  is_premium: boolean;
  is_trial: boolean;
  premium_until: number;
  fidelity_points: number;
};

export type Overview = {
  total: number;
  active: number;
  downloading: number;
  fetching: number;
  queued: number;
  paused: number;
  completed: number;
  unavailable: number;
  errored: number;
  dl_speed: number;
  downloaded: number;
  free_space: number;
  total_space: number;
  default_save_path: string;
  ad_configured: boolean;
  ad_user: AdUser | null;
  ad_user_error: string | null;
  version: string;
  server_time: number;
};

export type Dashboard = { overview: Overview; torrents: Torrent[] };
export type Log = { ts: number; level: string; message: string };

export type Category = { name: string; save_path: string };
export type Settings = {
  listen_addr: string;
  listen_port: number;
  web_username: string;
  web_password_set: boolean;
  /** Identifiants fournis par l'environnement (AD_ADMIN_*) : non modifiables ici. */
  credentials_managed_by_env: boolean;
  alldebrid_token_set: boolean;
  alldebrid_token_hint: string;
  default_save_path: string;
  categories: Category[];
  max_concurrent_downloads: number;
  download_parallelism: number;
  ad_poll_interval_secs: number;
  allowed_extensions: string[];
  exclude_samples: boolean;
  add_paused_default: boolean;
  auto_retry_unavailable: boolean;
  auto_retry_interval_secs: number;
  /** Retire de l’API qBittorrent les torrents en échec définitif pour que Sonarr/Radarr relancent une recherche. */
  report_failures_to_arr: boolean;
  /** Relances automatiques infructueuses avant signalement (1 à 10). */
  report_failure_after: number;
  data_dir: string;
  version: string;
  alldebrid_user: AdUser | null;
  alldebrid_user_error: string | null;
};

/**
 * Point de la série statistique. Côté serveur, chaque compteur est la moyenne
 * arrondie des échantillons du seau ; seul `speed_max` est un maximum.
 */
export type StatsPoint = {
  ts: number;
  speed: number;
  speed_max: number;
  downloaded: number;
  /** Vers le disque + chez AllDebrid (sans la file), comme sur le tableau de bord. */
  active: number;
  total: number;
  completed: number;
  /** Téléchargements vers le disque. */
  downloading: number;
  fetching: number;
  queued: number;
  errors: number;
  paused: number;
};

export type HistoryEntry = {
  hash: string;
  name: string;
  category: string;
  size: number;
  files: number;
  added_on: number;
  ready_on: number | null;
  completed_on: number;
};

export type Statistics = {
  range: number;
  bucket: number;
  samples: StatsPoint[];
  history: HistoryEntry[];
  /** Totaux globaux (toutes périodes confondues). */
  totals: { count: number; bytes: number; first_completed_on: number | null };
  /**
   * Totaux exacts de la période (calculés en SQL). `history` est plafonné à
   * `limit` entrées : `truncated` indique qu’il ne couvre pas toute la période.
   */
  period: { count: number; bytes: number; truncated: boolean; limit: number };
};

export type Notify = (message: string, tone?: "success" | "error" | "info") => void;
