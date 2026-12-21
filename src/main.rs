#![recursion_limit = "512"]
#![cfg_attr(test, allow(clippy::field_reassign_with_default))]

mod ad_account;
mod alldebrid;
mod api;
mod auth;
mod config;
mod config_store;
mod downloader;
mod downloads;
mod extract;
mod files_plan;
mod magnet;
mod manager;
mod model;
mod net_guard;
mod ops;
mod qbittorrent;
mod sessions;
mod state;
mod stats;
mod storage;
#[cfg(test)]
mod test_support;
mod torrent_info;
mod torrent_store;
mod web;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{get, post};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

pub(crate) fn build_router(state: Arc<AppState>) -> Router {
    let public_api = Router::new()
        .route("/api/v2/auth/login", post(qbittorrent::login))
        .route("/api/v2/auth/logout", post(qbittorrent::logout))
        .route("/api/ui/me", get(api::me));

    // L'ajout de .torrent autorise un corps plus large (16 Mio) que le reste de l'API.
    let upload_route = Router::new()
        .route("/api/v2/torrents/add", post(qbittorrent::torrents_add))
        .layer(DefaultBodyLimit::max(16 * 1024 * 1024));

    let protected = Router::new()
        // --- API qBittorrent v2 ---
        .route("/api/v2/app/version", get(qbittorrent::version))
        .route(
            "/api/v2/app/webapiVersion",
            get(qbittorrent::webapi_version),
        )
        .route("/api/v2/app/buildInfo", get(qbittorrent::build_info))
        .route("/api/v2/app/preferences", get(qbittorrent::preferences))
        .route(
            "/api/v2/app/setPreferences",
            post(qbittorrent::set_preferences),
        )
        .route("/api/v2/torrents/info", get(qbittorrent::torrents_info))
        .merge(upload_route)
        .route(
            "/api/v2/torrents/delete",
            post(qbittorrent::torrents_delete),
        )
        .route("/api/v2/torrents/pause", post(qbittorrent::torrents_pause))
        .route("/api/v2/torrents/stop", post(qbittorrent::torrents_pause))
        .route(
            "/api/v2/torrents/resume",
            post(qbittorrent::torrents_resume),
        )
        .route("/api/v2/torrents/start", post(qbittorrent::torrents_resume))
        .route("/api/v2/torrents/recheck", post(qbittorrent::torrents_noop))
        .route(
            "/api/v2/torrents/reannounce",
            post(qbittorrent::torrents_noop),
        )
        .route(
            "/api/v2/torrents/setCategory",
            post(qbittorrent::torrents_set_category),
        )
        .route(
            "/api/v2/torrents/topPrio",
            post(qbittorrent::torrents_queue_prio),
        )
        .route(
            "/api/v2/torrents/bottomPrio",
            post(qbittorrent::torrents_queue_prio),
        )
        .route(
            "/api/v2/torrents/increasePrio",
            post(qbittorrent::torrents_queue_prio),
        )
        .route(
            "/api/v2/torrents/decreasePrio",
            post(qbittorrent::torrents_queue_prio),
        )
        .route(
            "/api/v2/torrents/setForceStart",
            post(qbittorrent::torrents_set_force_start),
        )
        .route(
            "/api/v2/torrents/setShareLimits",
            post(qbittorrent::torrents_set_share_limits),
        )
        .route(
            "/api/v2/torrents/setSuperSeeding",
            post(qbittorrent::torrents_set_super_seeding),
        )
        .route(
            "/api/v2/torrents/setAutoManagement",
            post(qbittorrent::torrents_set_auto_management),
        )
        .route(
            "/api/v2/torrents/setLocation",
            post(qbittorrent::torrents_set_location),
        )
        .route("/api/v2/torrents/tags", get(qbittorrent::tags))
        .route("/api/v2/torrents/addTags", post(qbittorrent::add_tags))
        .route(
            "/api/v2/torrents/removeTags",
            post(qbittorrent::remove_tags),
        )
        .route(
            "/api/v2/torrents/createTags",
            post(qbittorrent::create_tags),
        )
        .route(
            "/api/v2/torrents/deleteTags",
            post(qbittorrent::delete_tags),
        )
        .route("/api/v2/torrents/files", get(qbittorrent::torrents_files))
        .route(
            "/api/v2/torrents/properties",
            get(qbittorrent::torrents_properties),
        )
        .route(
            "/api/v2/torrents/trackers",
            get(qbittorrent::torrents_trackers),
        )
        .route("/api/v2/torrents/categories", get(qbittorrent::categories))
        .route(
            "/api/v2/torrents/createCategory",
            post(qbittorrent::create_category),
        )
        .route(
            "/api/v2/torrents/editCategory",
            post(qbittorrent::edit_category),
        )
        .route(
            "/api/v2/torrents/removeCategories",
            post(qbittorrent::remove_categories),
        )
        .route("/api/v2/transfer/info", get(qbittorrent::transfer_info))
        .route("/api/v2/sync/maindata", get(qbittorrent::sync_maindata))
        // --- API interface web ---
        .route("/api/ui/dashboard", get(api::dashboard))
        .route("/api/ui/statistics", get(api::statistics))
        .route(
            "/api/ui/settings",
            get(api::settings_get).post(api::settings_update),
        )
        .route("/api/ui/logs", get(api::ui_logs))
        .route("/api/ui/alldebrid/test", post(api::alldebrid_test))
        .route("/api/ui/alldebrid/pin/start", post(api::pin_start))
        .route("/api/ui/alldebrid/pin/check", post(api::pin_check))
        .route("/api/ui/torrents/add", post(api::ui_add_torrent))
        .route("/api/ui/direct/add", post(api::ui_add_direct))
        .route("/api/ui/torrents/{hash}/retry", post(api::ui_retry))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_auth,
        ));

    Router::new()
        .route("/", get(web::react_index))
        .route("/style.css", get(web::css))
        .route("/react-app.js", get(web::react_js))
        .route("/favicon.svg", get(web::favicon))
        .route("/site.webmanifest", get(web::manifest))
        .route("/apple-touch-icon.png", get(web::apple_touch_icon))
        .route("/fonts/bricolage-grotesque.woff2", get(web::font_display))
        .merge(public_api)
        .merge(protected)
        .fallback(web::not_found)
        .layer(middleware::from_fn(auth::csrf_guard))
        .layer(middleware::from_fn(auth::security_headers))
        .with_state(state)
}

#[tokio::main]
async fn main() {
    // Charge un éventuel fichier .env local sans écraser les variables déjà définies.
    let _ = dotenvy::dotenv();
    let data_dir_raw = std::env::var("AD_DATA_DIR").unwrap_or_else(|_| "data".to_string());
    let data_dir_path = PathBuf::from(&data_dir_raw);
    let data_dir = if data_dir_path.is_absolute() {
        data_dir_path
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(data_dir_path)
    };
    if let Err(e) = std::fs::create_dir_all(&data_dir) {
        eprintln!(
            "Impossible de créer le dossier de données {}: {e}",
            data_dir.display()
        );
        std::process::exit(1);
    }
    let data_dir = std::fs::canonicalize(&data_dir).unwrap_or(data_dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&data_dir, std::fs::Permissions::from_mode(0o700));
    }
    let config_path = data_dir.join("config.json");
    let state_path = data_dir.join("torrents.json");
    let config_existed = config_path.exists();
    let legacy_plain_password = std::fs::read_to_string(&config_path)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| {
            v.get("web_password")
                .and_then(|x| x.as_str())
                .map(|s| !s.is_empty())
        })
        .unwrap_or(false);
    let database_path = data_dir.join("data.sqlite");
    let mut config = storage::load_config(&database_path, &config_path);
    let env_username = std::env::var("AD_ADMIN_USERNAME").ok();
    let env_password = std::env::var("AD_ADMIN_PASSWORD").ok();
    let env_password_file = std::env::var("AD_ADMIN_PASSWORD_FILE").ok();
    let bootstrap = match config::bootstrap_admin_credentials(
        &mut config,
        env_username.as_deref(),
        env_password.as_deref(),
        env_password_file.as_deref(),
    ) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("Configuration des identifiants administrateur impossible : {e}");
            std::process::exit(1);
        }
    };
    // Écrit le fichier au premier lancement et persiste les identifiants/migrations.
    if (!config_existed || legacy_plain_password || bootstrap.changed)
        && let Err(e) = storage::save_config(&database_path, &config_path, &config)
    {
        eprintln!("Impossible d'écrire la configuration: {e}");
    }
    // Une adresse persistée invalide ne doit jamais empêcher le redémarrage.
    let mut startup_warnings = Vec::new();
    if !config::is_valid_listen_addr(&config.listen_addr) {
        startup_warnings.push(format!(
            "Adresse d'écoute persistée invalide « {} » : {} utilisée à la place",
            config.listen_addr,
            config::DEFAULT_LISTEN_ADDR
        ));
        config.listen_addr = config::DEFAULT_LISTEN_ADDR.to_string();
    }
    // Surcharges d'environnement (utile pour Docker) : appliquées en mémoire
    // uniquement, jamais recopiées dans la configuration persistée.
    let (listen_addr_override, listen_port_override) = listen_overrides(&mut startup_warnings);

    let http = match reqwest::Client::builder()
        .user_agent(format!(
            "alldebrid-downloader/{}",
            env!("CARGO_PKG_VERSION")
        ))
        .connect_timeout(Duration::from_secs(20))
        // Délai d'inactivité par lecture (pas une durée totale) : une
        // connexion figée vers AllDebrid ne bloque plus un créneau à vie.
        .read_timeout(Duration::from_secs(60))
        .pool_idle_timeout(Duration::from_secs(60))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Impossible de créer le client HTTP: {e}");
            std::process::exit(1);
        }
    };

    let state = Arc::new(
        AppState::new(
            data_dir.clone(),
            config_path,
            state_path,
            config,
            http,
            alldebrid::api_base(),
        )
        .await,
    );

    state.log(
        "INFO",
        format!(
            "Démarrage d'AllDebrid Downloader v{}",
            env!("CARGO_PKG_VERSION")
        ),
    );
    state.log(
        "INFO",
        format!("Dossier de données : {}", data_dir.display()),
    );
    for warning in startup_warnings {
        state.log("WARN", warning);
    }
    state
        .config
        .set_listen_overrides(listen_addr_override, listen_port_override)
        .await;
    // Identifiants fournis par l'environnement : verrouillés dans l'UI et l'API.
    state.config.set_credentials_locked(bootstrap.used_env);
    if bootstrap.changed && config_existed {
        // Identifiants modifiés dans l'environnement depuis le dernier démarrage :
        // toutes les sessions ouvertes avec les anciens sont révoquées.
        state.sessions.revoke_other_sessions(None).await;
        state.log(
            "INFO",
            "Identifiants administrateur modifiés dans l'environnement : toutes les sessions ont été révoquées",
        );
    }
    if state
        .config
        .read(|c| c.alldebrid_token.trim().is_empty())
        .await
    {
        state.log(
            "WARN",
            "Aucune clé API AllDebrid configurée : ouvrez Réglages pour connecter votre compte",
        );
    }
    if bootstrap.used_env {
        state.log(
            "INFO",
            format!(
                "Identifiants administrateur chargés depuis l'environnement (utilisateur : {}).",
                state.config.read(|c| c.web_username.clone()).await
            ),
        );
    }
    if env_password
        .as_deref()
        .map(|p| p.chars().count() < 8)
        .unwrap_or(false)
    {
        state.log(
            "WARN",
            "Le mot de passe fourni via AD_ADMIN_PASSWORD fait moins de 8 caractères : préférez un secret plus long.",
        );
    }
    // Supprime l'ancien artefact éventuel d'une version qui générait un secret.
    let _ = std::fs::remove_file(data_dir.join("initial-admin-password.txt"));

    if !state
        .config
        .read(|c| c.alldebrid_token.trim().is_empty())
        .await
    {
        let state_refresh = state.clone();
        tokio::spawn(async move {
            manager::refresh_alldebrid_user(&state_refresh).await;
        });
    }

    let state_manager = state.clone();
    tokio::spawn(async move {
        manager::manager_loop(state_manager).await;
    });

    // Purge périodique des sessions expirées (absolu ou inactivité).
    let state_purge = state.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(3600));
        loop {
            tick.tick().await;
            let purged = state_purge.sessions.purge_expired().await;
            if purged > 0 {
                state_purge.log("INFO", format!("{purged} session(s) expirée(s) purgée(s)"));
            }
        }
    });

    let app = build_router(state.clone());
    let (bind_addr, bind_port) = state
        .config
        .read(|c| (c.listen_addr.clone(), c.listen_port))
        .await;
    let addr_str = if bind_addr.contains(':') {
        format!("[{bind_addr}]:{bind_port}")
    } else {
        format!("{bind_addr}:{bind_port}")
    };
    let addr: SocketAddr = match addr_str.parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("Adresse d'écoute invalide '{addr_str}': {e}");
            std::process::exit(1);
        }
    };
    let listener = match TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Impossible d'écouter sur {addr}: {e}");
            std::process::exit(1);
        }
    };

    state.log(
        "INFO",
        format!("Interface web & API qBittorrent : http://{addr}/"),
    );
    println!(
        "AllDebrid Downloader démarré sur http://{addr}/ (données: {})",
        data_dir.display()
    );

    let state_shutdown = state.clone();
    // Enregistré avant de servir : un SIGTERM précoce est bien intercepté.
    let signal = shutdown_signal();
    if let Err(e) = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        let name = signal.await;
        state_shutdown.log("INFO", format!("Arrêt du serveur ({name})…"));
        // Écrit les mutations différées (progression, statuts AllDebrid…).
        state_shutdown.torrents.flush().await;
    })
    .await
    {
        eprintln!("Erreur du serveur HTTP: {e}");
    }
    let state_logs = state.clone();
    let _ =
        tokio::task::spawn_blocking(move || state_logs.flush_logs(Duration::from_secs(5))).await;
}

/// Lit `AD_LISTEN_ADDR` / `AD_LISTEN_PORT` ; une valeur invalide est ignorée
/// avec un avertissement.
fn listen_overrides(warnings: &mut Vec<String>) -> (Option<String>, Option<u16>) {
    let addr = std::env::var("AD_LISTEN_ADDR")
        .ok()
        .map(|a| a.trim().to_string())
        .filter(|a| !a.is_empty())
        .and_then(|a| {
            if config::is_valid_listen_addr(&a) {
                Some(a)
            } else {
                warnings.push(format!(
                    "AD_LISTEN_ADDR invalide « {a} » (adresse IP attendue) : ignorée"
                ));
                None
            }
        });
    let port = std::env::var("AD_LISTEN_PORT")
        .ok()
        .and_then(|p| p.trim().parse::<u16>().ok())
        .filter(|p| *p > 0);
    (addr, port)
}

/// Attend Ctrl-C ou SIGTERM (`docker stop` envoie SIGTERM au PID 1, qui
/// l'ignorerait sans gestionnaire explicite). Les gestionnaires sont installés
/// dès l'appel, avant l'attente. Renvoie le nom du signal reçu.
fn shutdown_signal() -> impl std::future::Future<Output = &'static str> {
    #[cfg(unix)]
    let mut term = match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        Ok(s) => Some(s),
        Err(e) => {
            eprintln!("Écoute de SIGTERM impossible : {e}");
            None
        }
    };
    let ctrl_c = tokio::signal::ctrl_c();
    async move {
        #[cfg(unix)]
        let term_recv = async {
            match term.as_mut() {
                Some(s) => {
                    s.recv().await;
                }
                None => std::future::pending::<()>().await,
            }
        };
        #[cfg(not(unix))]
        let term_recv = std::future::pending::<()>();
        tokio::select! {
            _ = ctrl_c => "SIGINT",
            _ = term_recv => "SIGTERM",
        }
    }
}

#[cfg(all(test, unix))]
mod shutdown_tests {
    use super::shutdown_signal;
    use std::time::Duration;

    #[tokio::test]
    async fn sigterm_triggers_graceful_shutdown() {
        let signal = shutdown_signal();
        let status = std::process::Command::new("kill")
            .args(["-TERM", &std::process::id().to_string()])
            .status()
            .expect("commande kill");
        assert!(status.success());
        let name = tokio::time::timeout(Duration::from_secs(5), signal)
            .await
            .expect("SIGTERM non reçu");
        assert_eq!(name, "SIGTERM");
    }
}

use state::AppState;
