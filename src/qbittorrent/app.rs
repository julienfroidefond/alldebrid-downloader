use super::*;

// ---------------------------------------------------------------------------
// Authentification
// ---------------------------------------------------------------------------

/// IP du client : pair TCP, ou `X-Forwarded-For` si le pair est un proxy de
/// confiance (`AD_TRUSTED_PROXIES`). Voir `auth::resolve_client_ip`.
pub use crate::auth::ClientIp;

fn too_many_attempts(retry_after: i64) -> Response {
    let mut resp = (
        StatusCode::TOO_MANY_REQUESTS,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "Fails.",
    )
        .into_response();
    if let Ok(v) = HeaderValue::from_str(&retry_after.max(1).to_string()) {
        resp.headers_mut().insert(header::RETRY_AFTER, v);
    }
    resp
}

pub async fn login(
    State(state): State<Arc<AppState>>,
    ClientIp(peer_ip): ClientIp,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let username = form.get("username").cloned().unwrap_or_default();
    let password = form.get("password").cloned().unwrap_or_default();
    let throttle_key = throttle_key(&peer_ip, &username);
    let shown_user = truncate_username(&username);

    if let Some(retry_after) = state.sessions.login_retry_after(&throttle_key) {
        if state
            .sessions
            .should_log_login_failure(&format!("lock|{throttle_key}"))
        {
            state.log(
                "WARN",
                format!(
                    "Connexion temporairement bloquée pour « {shown_user} » (ip {peer_ip}, {retry_after}s restantes)"
                ),
            );
        }
        return too_many_attempts(retry_after);
    }

    if !check_credentials(&state, &username, &password).await {
        state.sessions.record_login_failure(&throttle_key);
        if state.sessions.should_log_login_failure(&throttle_key) {
            state.log(
                "WARN",
                format!("Échec de connexion pour « {shown_user} » (ip {peer_ip})"),
            );
        }
        return (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            "Fails.",
        )
            .into_response();
    }
    state.sessions.record_login_success(&throttle_key);
    let token = state.sessions.create_session().await;
    let cookie = session_cookie(&headers, &token, SESSION_TTL_SECS);
    let mut resp = ok_text("Ok.");
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, v);
    }
    if state.sessions.should_log_login_success(&throttle_key) {
        state.log(
            "INFO",
            format!("Connexion réussie : {shown_user} (ip {peer_ip})"),
        );
    }
    resp
}

pub async fn logout(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(token) = cookie_value(&headers, "SID") {
        state.sessions.drop_session(&token).await;
    }
    let mut resp = ok_text("Ok.");
    if let Ok(v) = HeaderValue::from_str(&session_cookie(&headers, "", 0)) {
        resp.headers_mut().insert(header::SET_COOKIE, v);
    }
    resp
}

// ---------------------------------------------------------------------------
// Application
// ---------------------------------------------------------------------------

pub async fn version() -> &'static str {
    APP_VERSION
}

pub async fn webapi_version() -> &'static str {
    WEBAPI_VERSION
}

pub async fn build_info() -> Json<Value> {
    Json(json!({
        "qt": "6.5.0",
        "libtorrent": "2.0.9.0",
        "boost": "1.83.0",
        "openssl": "3.0.0",
        "bitness": 64
    }))
}

pub async fn preferences(State(state): State<Arc<AppState>>) -> Json<Value> {
    let cfg = state.config.get().await;
    let now_ts = now();
    Json(json!({
        "save_path": cfg.default_save_path,
        "temp_path": cfg.default_save_path,
        "temp_path_enabled": false,
        "auto_tmm_enabled": false,
        "dht": true,
        "pex": true,
        "lsd": true,
        "upnp": false,
        "max_connec": 500,
        "max_connec_per_torrent": 100,
        "max_uploads": 500,
        "max_uploads_per_torrent": 20,
        "listen_port": 6881,
        "random_port": false,
        "dl_limit": 0,
        "up_limit": 0,
        "alt_dl_limit": 0,
        "alt_up_limit": 0,
        "scheduler_enabled": false,
        "queueing_enabled": true,
        "max_active_downloads": cfg.max_concurrent_downloads,
        "max_active_torrents": cfg.max_concurrent_downloads,
        "max_active_uploads": 0,
        "dont_count_slow_torrents": false,
        "slow_torrent_dl_rate_threshold": 2,
        "slow_torrent_inactive_timer": 60,
        "web_ui_port": cfg.listen_port,
        "web_ui_username": cfg.web_username,
        "web_ui_address": cfg.listen_addr,
        "start_paused": cfg.add_paused_default,
        "add_to_top_of_queue": false,
        "create_subfolder_enabled": true,
        "use_incomplete_folder": false,
        "incomplete_files_ext": ".!qB",
        "export_dir": "",
        "export_dir_fin": "",
        "mail_notification_enabled": false,
        "proxy_type": "none",
        "proxy_port": 8080,
        "proxy_peer_disable": false,
        "proxy_hostname_lookup": false,
        "current_network_interface": "",
        "current_interface_address": "",
        "locale": "fr",
        "alternative_ui_selection_prompt": "",
        "refresh_interval": 1500,
        "status_bar_visible": true,
        "confirm_torrent_deletion": false,
        "last_external_address_v4": "",
        "last_external_address_v6": "",
        "server_time": now_ts
    }))
}

pub async fn set_preferences(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let Some(raw) = form.get("json") else {
        return (StatusCode::BAD_REQUEST, "Missing json field").into_response();
    };
    let Ok(v) = serde_json::from_str::<Value>(raw) else {
        return (StatusCode::BAD_REQUEST, "Invalid json").into_response();
    };
    let patch = ConfigPatch {
        default_save_path: v
            .get("save_path")
            .and_then(|x| x.as_str())
            .map(str::to_string),
        max_concurrent_downloads: v
            .get("max_active_downloads")
            .and_then(|x| x.as_u64())
            .map(|m| m as usize),
        add_paused_default: v.get("start_paused").and_then(|x| x.as_bool()),
        web_username: v
            .get("web_ui_username")
            .and_then(|x| x.as_str())
            .map(str::to_string),
        ..Default::default()
    };
    let changes = match state.config.apply(patch).await {
        Ok(changes) => changes,
        Err(e) => {
            state.log("ERROR", e.to_string());
            // Préférences non appliquées : ne jamais répondre « Ok. ».
            return match e {
                ConfigError::MissingCategory => {
                    err_text(StatusCode::BAD_REQUEST, "Invalid preferences")
                }
                // Erreurs internes (persistance, hachage…).
                _ => err_text(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to save preferences",
                ),
            };
        }
    };
    // Identifiants gérés par l'environnement : le champ est ignoré (les autres
    // préférences sont appliquées) et le refus est journalisé.
    if changes.credentials_locked_ignored {
        state.log(
            "WARN",
            "setPreferences : changement d'identifiant ignoré, les identifiants sont gérés par l'environnement (AD_ADMIN_USERNAME)",
        );
    }
    // Comme côté interface web : un changement d'identifiant révoque toutes les
    // sessions sauf celle de l'appelant (aucune si l'appel est authentifié en Basic).
    if changes.credentials_changed {
        let current = cookie_value(&headers, "SID");
        state
            .sessions
            .revoke_other_sessions(current.as_deref())
            .await;
        state.log(
            "INFO",
            "Identifiants de connexion modifiés via l'API qBittorrent : les autres sessions ont été révoquées",
        );
    }
    if changes.max_concurrent_downloads_changed {
        crate::manager::reconcile_download_limit(
            &state,
            changes.max_concurrent_downloads_decreased,
        )
        .await;
    }
    if changes.changed {
        state.log("INFO", "Préférences mises à jour via l'API qBittorrent");
        state.notify_worker();
    }
    ok_text("Ok.")
}
