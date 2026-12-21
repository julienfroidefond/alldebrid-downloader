use super::*;

// ---------------------------------------------------------------------------
// Tags
// ---------------------------------------------------------------------------

/// `torrents/tags` : tags connus (portés par au moins un torrent).
pub async fn tags(State(state): State<Arc<AppState>>) -> Json<Value> {
    let torrents = arr_torrents(&state).await;
    Json(json!(known_tags(&torrents)))
}

pub async fn add_tags(
    State(state): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let hashes = split_hashes(form.get("hashes").map(|s| s.as_str()).unwrap_or(""));
    let added = parse_tags(form.get("tags").map(|s| s.as_str()).unwrap_or(""));
    if added.is_empty() {
        return ok_text("Ok.");
    }
    let list = ops::resolve_hashes(&state, &arr_hashes(&state, hashes).await).await;
    let extra = added.join(",");
    state
        .torrents
        .update_many(&list, |t| {
            let next = normalize_tags(&format!("{},{extra}", t.tags));
            if next == t.tags {
                return false;
            }
            t.tags = next;
            true
        })
        .await;
    ok_text("Ok.")
}

/// `removeTags` : retire les tags listés, ou tous les tags si la liste est vide
/// (comportement qBittorrent).
pub async fn remove_tags(
    State(state): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let hashes = split_hashes(form.get("hashes").map(|s| s.as_str()).unwrap_or(""));
    let removed = parse_tags(form.get("tags").map(|s| s.as_str()).unwrap_or(""));
    let list = ops::resolve_hashes(&state, &arr_hashes(&state, hashes).await).await;
    strip_tags(&state, &list, &removed).await;
    ok_text("Ok.")
}

/// Retire des tags des torrents désignés (tous les tags si `removed` est vide).
async fn strip_tags(state: &Arc<AppState>, hashes: &[String], removed: &[String]) {
    state
        .torrents
        .update_many(hashes, |t| {
            let next = if removed.is_empty() {
                String::new()
            } else {
                normalize_tags(
                    &torrent_tags(t)
                        .filter(|tag| !removed.iter().any(|r| r == tag))
                        .collect::<Vec<_>>()
                        .join(","),
                )
            };
            if next == t.tags {
                return false;
            }
            t.tags = next;
            true
        })
        .await;
}

/// `createTags` : il n'existe pas de registre de tags indépendant des
/// torrents (un tag existe tant qu'un torrent le porte) ; un tag créé seul
/// n'apparaîtrait pas dans `torrents/tags`, d'où un refus explicite.
/// `addTags` crée implicitement les tags, comme qBittorrent.
pub async fn create_tags() -> Response {
    err_text(
        StatusCode::CONFLICT,
        "Standalone tags are not supported, use addTags",
    )
}

/// `deleteTags` : retire les tags listés de tous les torrents.
pub async fn delete_tags(
    State(state): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let removed = parse_tags(form.get("tags").map(|s| s.as_str()).unwrap_or(""));
    if !removed.is_empty() {
        let all = state.torrents.hashes().await;
        strip_tags(&state, &all, &removed).await;
    }
    ok_text("Ok.")
}
