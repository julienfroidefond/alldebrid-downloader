use super::categories::categories_map;
use super::*;

// ---------------------------------------------------------------------------
// Transfert / Sync
// ---------------------------------------------------------------------------

fn transfer_info_value(torrents: &[Torrent]) -> Value {
    let dl_speed: u64 = torrents
        .iter()
        .filter(|t| t.state == TorrentState::Downloading)
        .map(|t| t.dlspeed)
        .sum();
    // Volume cumulé : somme du champ `downloaded` exposé par `torrents/info`
    // pour tous les torrents connus (pas seulement les actifs), donc
    // non décroissant tant qu'aucun torrent n'est supprimé. Il n'existe pas de
    // compteur de session distinct.
    let dl_data: u64 = torrents.iter().map(Torrent::effective_downloaded).sum();
    json!({
        "dl_info_speed": dl_speed,
        "dl_info_data": dl_data,
        "up_info_speed": 0,
        "up_info_data": 0,
        "dl_rate_limit": 0,
        "up_rate_limit": 0,
        "dht_nodes": 0,
        "connection_status": "connected",
        "queueing": true,
        "use_alt_speed_limits": false,
        "last_external_address_v4": "",
        "last_external_address_v6": ""
    })
}

pub async fn transfer_info(State(state): State<Arc<AppState>>) -> Json<Value> {
    let torrents = arr_torrents(&state).await;
    Json(transfer_info_value(&torrents))
}

pub async fn sync_maindata(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    // Révision lue avant l'instantané : une mutation concurrente donnera au
    // plus une réponse complète de trop, jamais un changement manqué.
    let cur = state.torrents.revision();
    let torrents = arr_torrents(&state).await;
    if let Some(rid) = q.get("rid").and_then(|s| s.parse::<u64>().ok())
        && rid == cur
        && rid != 0
    {
        return Json(json!({"rid": cur}));
    }
    let cfg = state.config.get().await;
    let mut torrents_map = serde_json::Map::new();
    for t in &torrents {
        torrents_map.insert(t.hash.clone(), torrent_to_qbit(t));
    }
    let cats = categories_map(&cfg);
    let server_state = transfer_info_value(&torrents);
    Json(json!({
        "rid": cur,
        "full_update": true,
        "torrents": torrents_map,
        "categories": cats,
        "tags": known_tags(&torrents),
        "server_state": server_state
    }))
}
