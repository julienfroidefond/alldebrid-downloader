use super::*;

// ---------------------------------------------------------------------------
// Catégories
// ---------------------------------------------------------------------------

pub async fn categories(State(state): State<Arc<AppState>>) -> Json<Value> {
    let cfg = state.config.get().await;
    Json(Value::Object(categories_map(&cfg)))
}

/// Catégories au format qBittorrent, avec le dossier réellement utilisé
/// (`default_save_path/<catégorie>` quand aucun chemin n'est configuré).
/// qBittorrent n'expose pas de catégorie racine : seules les catégories
/// configurées sont listées.
pub(super) fn categories_map(cfg: &crate::config::Config) -> serde_json::Map<String, Value> {
    cfg.categories
        .keys()
        .map(|name| {
            (
                name.clone(),
                json!({"name": name, "savePath": cfg.category_save_path(name)}),
            )
        })
        .collect()
}

pub async fn create_category(
    State(state): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let name = form.get("category").map(String::as_str).unwrap_or_default();
    let save_path = form.get("savePath").map(String::as_str).unwrap_or_default();
    match state.config.set_category(name, save_path).await {
        Ok(name) => {
            state.torrents.touch();
            state.log("INFO", format!("Catégorie créée : {name}"));
        }
        Err(ConfigError::MissingCategory) => {
            return (StatusCode::BAD_REQUEST, "Missing category").into_response();
        }
        Err(e) => state.log("ERROR", e.to_string()),
    }
    ok_text("Ok.")
}

pub async fn edit_category(
    State(state): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let name = form.get("category").map(String::as_str).unwrap_or_default();
    let save_path = form.get("savePath").map(String::as_str).unwrap_or_default();
    match state.config.set_category(name, save_path).await {
        Ok(name) => {
            state.torrents.touch();
            state.log("INFO", format!("Catégorie modifiée : {name}"));
        }
        Err(ConfigError::MissingCategory) => {
            return (StatusCode::BAD_REQUEST, "Missing category").into_response();
        }
        Err(e) => state.log("ERROR", e.to_string()),
    }
    ok_text("Ok.")
}

pub async fn remove_categories(
    State(state): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let raw = form.get("categories").cloned().unwrap_or_default();
    let names: Vec<String> = raw
        .split(['\n', ',', '|'])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if let Err(e) = state.config.remove_categories(&names).await {
        state.log("ERROR", e.to_string());
    } else if !names.is_empty() {
        state.torrents.touch();
        state.log(
            "INFO",
            format!("Catégorie(s) supprimée(s) : {}", names.join(", ")),
        );
    }
    ok_text("Ok.")
}
