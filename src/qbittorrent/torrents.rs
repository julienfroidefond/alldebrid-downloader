use super::*;

pub async fn torrents_info(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let torrents = arr_torrents(&state).await;
    let mut list: Vec<&Torrent> = torrents.iter().collect();

    if let Some(h) = q.get("hashes") {
        let set: HashSet<String> = split_hashes(h).into_iter().collect();
        if !set.is_empty() {
            list.retain(|t| set.contains(&t.hash));
        }
    }
    if let Some(cat) = q.get("category") {
        let cat = cat.trim().trim_end_matches('/');
        if !cat.is_empty() && cat != "all" {
            list.retain(|t| t.category.trim().trim_end_matches('/') == cat);
        }
    }
    if let Some(tag) = q.get("tag") {
        let tag = tag.trim();
        if !tag.is_empty() && tag != "all" {
            list.retain(|t| t.tags.split(',').any(|x| x.trim() == tag));
        }
    }
    let filter = q.get("filter").map(|s| s.as_str()).unwrap_or("all");
    list.retain(|t| matches_filter(t, filter));

    let sort = q.get("sort").map(|s| s.as_str()).unwrap_or("added_on");
    let reverse = q
        .get("reverse")
        .map(|v| v == "true" || v == "1")
        .unwrap_or(true);
    list.sort_by(|a, b| {
        let ord = match sort {
            "name" => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            // Même valeur que le champ `size` sérialisé.
            "size" => a.effective_size().cmp(&b.effective_size()),
            "progress" => a
                .progress()
                .partial_cmp(&b.progress())
                .unwrap_or(std::cmp::Ordering::Equal),
            "dlspeed" => a.dlspeed.cmp(&b.dlspeed),
            "state" => a.qbit_state().cmp(b.qbit_state()),
            _ => a.added_on.cmp(&b.added_on),
        };
        if reverse { ord.reverse() } else { ord }
    });

    let offset = q
        .get("offset")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(usize::MAX);
    let values: Vec<Value> = list
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(torrent_to_qbit)
        .collect();
    Json(Value::Array(values))
}

pub async fn torrents_delete(
    State(state): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let hashes = split_hashes(form.get("hashes").map(|s| s.as_str()).unwrap_or(""));
    if hashes.is_empty() {
        return ok_text("Ok.");
    }
    let hashes = arr_hashes(&state, hashes).await;
    let delete_files = form
        .get("deleteFiles")
        .map(|v| v == "true" || v == "1")
        .unwrap_or(false);
    ops::delete_torrents(&state, &hashes, delete_files).await;
    ok_text("Ok.")
}

pub async fn torrents_pause(
    State(state): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let hashes = split_hashes(form.get("hashes").map(|s| s.as_str()).unwrap_or(""));
    if !hashes.is_empty() {
        let hashes = arr_hashes(&state, hashes).await;
        ops::pause_torrents(&state, &hashes).await;
    }
    ok_text("Ok.")
}

pub async fn torrents_resume(
    State(state): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let hashes = split_hashes(form.get("hashes").map(|s| s.as_str()).unwrap_or(""));
    if !hashes.is_empty() {
        let hashes = arr_hashes(&state, hashes).await;
        ops::resume_torrents(&state, &hashes).await;
    }
    ok_text("Ok.")
}

pub async fn torrents_noop() -> Response {
    ok_text("Ok.")
}

pub async fn torrents_set_category(
    State(state): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let hashes = arr_hashes(
        &state,
        split_hashes(form.get("hashes").map(|s| s.as_str()).unwrap_or("")),
    )
    .await;
    let category = form
        .get("category")
        .cloned()
        .unwrap_or_default()
        .trim()
        .to_string();
    match ops::set_category(&state, &hashes, &category).await {
        Ok(()) => ok_text("Ok."),
        // Même réponse que qBittorrent pour une catégorie inexistante.
        Err(ops::UnknownCategory) => err_text(StatusCode::CONFLICT, "Incorrect category name"),
    }
}

// ---------------------------------------------------------------------------
// Actions qBittorrent sans équivalent débridé
//
// Les *arr appellent ces routes ; plutôt qu'un 404, on répond comme
// qBittorrent. Quand l'action demandée changerait réellement un état que
// l'appelant relira, on refuse explicitement (409) au lieu de simuler un succès.
// ---------------------------------------------------------------------------

fn form_flag(form: &HashMap<String, String>, key: &str) -> bool {
    form.get(key)
        .map(|v| v.trim().eq_ignore_ascii_case("true") || v.trim() == "1")
        .unwrap_or(false)
}

/// `topPrio`, `bottomPrio`, `increasePrio`, `decreasePrio` : la file n'est pas
/// réordonnable. qBittorrent répond 409 quand la file est indisponible, cas que
/// Sonarr/Radarr ignorent proprement.
pub async fn torrents_queue_prio() -> Response {
    err_text(
        StatusCode::CONFLICT,
        "Torrent queue reordering is not supported",
    )
}

/// `setForceStart` : le démarrage forcé (hors limites de file) n'existe pas ;
/// `value=false` correspond déjà à l'état réel.
pub async fn torrents_set_force_start(Form(form): Form<HashMap<String, String>>) -> Response {
    if form_flag(&form, "value") {
        err_text(StatusCode::CONFLICT, "Force start is not supported")
    } else {
        ok_text("Ok.")
    }
}

/// `setSuperSeeding` : aucun partage n'a lieu ; seul `value=false` est vrai.
pub async fn torrents_set_super_seeding(Form(form): Form<HashMap<String, String>>) -> Response {
    if form_flag(&form, "value") {
        err_text(StatusCode::CONFLICT, "Super seeding is not supported")
    } else {
        ok_text("Ok.")
    }
}

/// `setAutoManagement` : la gestion automatique (auto_tmm) n'existe pas ;
/// seul `enable=false` correspond à l'état réel.
pub async fn torrents_set_auto_management(Form(form): Form<HashMap<String, String>>) -> Response {
    if form_flag(&form, "enable") {
        err_text(
            StatusCode::CONFLICT,
            "Automatic torrent management is not supported",
        )
    } else {
        ok_text("Ok.")
    }
}

/// `setShareLimits` : les torrents ne sont jamais partagés et le ratio est
/// déclaré atteint dès la fin du téléchargement : toute limite est déjà
/// satisfaite, l'accepter ne masque aucun écart.
pub async fn torrents_set_share_limits() -> Response {
    ok_text("Ok.")
}

/// `setLocation` : déplacer des données n'est pas pris en charge ; refus
/// explicite plutôt qu'un succès qui laisserait `save_path` inchangé.
pub async fn torrents_set_location(Form(form): Form<HashMap<String, String>>) -> Response {
    let location = form.get("location").map(|s| s.trim()).unwrap_or_default();
    if location.is_empty() {
        return err_text(StatusCode::BAD_REQUEST, "Save path cannot be empty");
    }
    err_text(
        StatusCode::CONFLICT,
        "Changing torrent location is not supported",
    )
}

pub async fn torrents_files(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let hash = q
        .get("hash")
        .map(|s| s.trim().to_lowercase())
        .unwrap_or_default();
    let Some(t) = arr_torrent(&state, &hash).await else {
        return hash_not_found();
    };
    let files: Vec<Value> = t
        .files
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let progress = if f.status == FileStatus::Done {
                1.0
            } else if f.size > 0 {
                (f.downloaded as f64 / f.size as f64).clamp(0.0, 1.0)
            } else {
                0.0
            };
            json!({
                "index": i,
                // Chemin réellement écrit sur disque (assaini), relatif à `save_path`.
                "name": file_path_on_disk(&t, f),
                "size": f.size,
                "progress": progress,
                "priority": if f.selected { 1 } else { 0 },
                "is_seed": false,
                "piece_range": [0, 0],
                "availability": 1.0
            })
        })
        .collect();
    Json(Value::Array(files)).into_response()
}

pub async fn torrents_properties(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let hash = q
        .get("hash")
        .map(|s| s.trim().to_lowercase())
        .unwrap_or_default();
    let Some(t) = arr_torrent(&state, &hash).await else {
        return hash_not_found();
    };
    let size = t.effective_size();
    let progress = t.progress();
    let downloaded = t.effective_downloaded();
    let now_ts = now();
    Json(json!({
        "hash": &t.hash,
        "infohash_v1": &t.hash,
        "infohash_v2": "",
        "name": &t.name,
        "save_path": &t.save_path,
        // Pas de dossier de téléchargement temporaire (`temp_path_enabled` = false).
        "download_path": "",
        "comment": "",
        "created_by": "",
        "creation_date": t.added_on,
        "addition_date": t.added_on,
        "completion_date": t.completion_on.unwrap_or(0),
        "last_seen": t.last_activity,
        "total_size": size,
        "total_downloaded": downloaded,
        "total_downloaded_session": downloaded,
        "total_uploaded": 0,
        "total_uploaded_session": 0,
        "total_wasted": 0,
        "dl_limit": 0,
        "up_limit": 0,
        "dl_speed": t.dlspeed,
        "dl_speed_avg": t.dlspeed,
        "up_speed": 0,
        "up_speed_avg": 0,
        "eta": qbit_eta(&t),
        "time_elapsed": (now_ts - t.added_on).max(0),
        "seeding_time": 0,
        "share_ratio": share_ratio(&t),
        "nb_connections": 1,
        "nb_connections_limit": 100,
        "peers": t.seeders.unwrap_or(0),
        "peers_total": t.seeders.unwrap_or(0),
        "seeds": t.seeders.unwrap_or(0),
        "seeds_total": t.seeders.unwrap_or(0),
        "piece_size": 0,
        "pieces_have": 0,
        "pieces_num": 0,
        "reannounce": 0,
        "progress": progress
    }))
    .into_response()
}

pub async fn torrents_trackers(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let hash = q
        .get("hash")
        .map(|s| s.trim().to_lowercase())
        .unwrap_or_default();
    let Some(t) = arr_torrent(&state, &hash).await else {
        return hash_not_found();
    };
    let mut trackers: Vec<Value> = Vec::new();
    if !t.tracker.is_empty() {
        trackers.push(json!({
            "url": &t.tracker,
            "status": 2,
            "tier": 0,
            "num_peers": t.seeders.unwrap_or(0),
            "num_seeds": t.seeders.unwrap_or(0),
            "num_leeches": 0,
            "num_downloaded": 0,
            "msg": ""
        }));
    }
    for (url, msg) in [
        ("** [DHT] **", "AllDebrid"),
        ("** [PeX] **", "AllDebrid"),
        ("** [LSD] **", "AllDebrid"),
    ] {
        trackers.push(json!({
            "url": url,
            "status": 2,
            "tier": -1,
            "num_peers": 0,
            "num_seeds": 0,
            "num_leeches": 0,
            "num_downloaded": 0,
            "msg": msg
        }));
    }
    Json(Value::Array(trackers)).into_response()
}
