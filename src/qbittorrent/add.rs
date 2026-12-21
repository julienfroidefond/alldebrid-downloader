use super::*;

fn summarize_add_input(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.to_ascii_lowercase().starts_with("magnet:") {
        if let Some((_, parsed)) = crate::magnet::normalize_magnet(trimmed) {
            return format!("magnet btih={} ({} caractères)", parsed.hash, trimmed.len());
        }
        return format!("magnet invalide ({} caractères)", trimmed.len());
    }
    if trimmed.is_empty() {
        "entrée vide".to_string()
    } else {
        format!("entrée non-magnet ({} caractères)", trimmed.len())
    }
}

fn collect_add_text_field(
    name: &str,
    text: String,
    urls: &mut Vec<String>,
    category: &mut String,
    tags: &mut String,
    savepath: &mut String,
    paused: &mut Option<bool>,
) {
    match name {
        "urls" => urls.extend(
            text.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(ToOwned::to_owned),
        ),
        "category" => *category = text,
        "tags" => *tags = text,
        "savepath" => *savepath = text,
        "paused" | "stopped" => *paused = Some(text == "true" || text == "1"),
        _ => {}
    }
}

pub async fn torrents_add(State(state): State<Arc<AppState>>, request: Request) -> Response {
    let mut urls: Vec<String> = Vec::new();
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut category = String::new();
    let mut tags = String::new();
    let mut savepath = String::new();
    let mut paused: Option<bool> = None;

    let (parts, body) = request.into_parts();
    let content_type = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let has_multipart_boundary =
        content_type.starts_with("multipart/form-data") && content_type.contains("boundary=");

    if has_multipart_boundary {
        let mut multipart =
            match Multipart::from_request(Request::from_parts(parts, body), &state).await {
                Ok(multipart) => multipart,
                Err(error) => {
                    let message = format!("Multipart invalide : {error}");
                    state.log("ERROR", format!("API qBittorrent : {message}"));
                    return (StatusCode::BAD_REQUEST, message).into_response();
                }
            };

        loop {
            match multipart.next_field().await {
                Ok(Some(field)) => {
                    let name = field.name().unwrap_or("").to_string();
                    let filename = field.file_name().map(str::to_string);
                    let data = match field.bytes().await {
                        Ok(b) => b,
                        Err(e) => {
                            let message = format!("Multipart invalide : {e}");
                            state.log(
                                "ERROR",
                                format!("API qBittorrent : erreur de lecture multipart : {e}"),
                            );
                            return (StatusCode::BAD_REQUEST, message).into_response();
                        }
                    };
                    if filename.is_some() || name == "torrents" || name == "torrents[]" {
                        if !data.is_empty() {
                            files.push((
                                filename.unwrap_or_else(|| "upload.torrent".to_string()),
                                data.to_vec(),
                            ));
                        }
                        continue;
                    }
                    collect_add_text_field(
                        &name,
                        String::from_utf8_lossy(&data).trim().to_string(),
                        &mut urls,
                        &mut category,
                        &mut tags,
                        &mut savepath,
                        &mut paused,
                    );
                }
                Ok(None) => break,
                Err(e) => {
                    state.log(
                        "ERROR",
                        format!("API qBittorrent : erreur de lecture multipart : {e}"),
                    );
                    return (StatusCode::BAD_REQUEST, format!("Multipart invalide : {e}"))
                        .into_response();
                }
            }
        }
    } else {
        let bytes = match to_bytes(body, 16 * 1024 * 1024).await {
            Ok(bytes) => bytes,
            Err(error) => {
                let message = format!("Corps de requête invalide : {error}");
                state.log("ERROR", format!("API qBittorrent : {message}"));
                return (StatusCode::BAD_REQUEST, message).into_response();
            }
        };
        if content_type.starts_with("multipart/form-data") {
            state.log(
                "WARN",
                "API qBittorrent : boundary multipart absente, repli vers formulaire URL-encodé",
            );
        }
        let body_text = String::from_utf8_lossy(&bytes);
        for (name, value) in url::form_urlencoded::parse(body_text.as_bytes()) {
            collect_add_text_field(
                &name,
                value.trim().to_string(),
                &mut urls,
                &mut category,
                &mut tags,
                &mut savepath,
                &mut paused,
            );
        }
        if urls.is_empty() && !body_text.contains('=') {
            let raw = body_text.trim();
            if !raw.is_empty() {
                urls.push(raw.to_string());
            }
        }
    }

    // Comme qBittorrent : une catégorie inconnue est créée (chemin vide, donc
    // `default_save_path/<catégorie>`) ; si la création échoue, le torrent est
    // ajouté sans catégorie.
    let mut category = category.trim().to_string();
    if !category.is_empty()
        && (!urls.is_empty() || !files.is_empty())
        && !state
            .config
            .read(|cfg| cfg.categories.contains_key(&category))
            .await
    {
        match state.config.set_category(&category, "").await {
            Ok(name) => {
                state.torrents.touch();
                state.log(
                    "INFO",
                    format!("API qBittorrent : catégorie créée à l'ajout : {name}"),
                );
            }
            Err(e) => {
                state.log(
                    "ERROR",
                    format!(
                        "API qBittorrent : création de la catégorie « {category} » impossible : {e}"
                    ),
                );
                category.clear();
            }
        }
    }

    let base_opts = AddOptions {
        category: category.clone(),
        tags: tags.clone(),
        save_path: savepath.clone(),
        paused,
    };
    let mut ok_count = 0usize;
    let mut errors: Vec<String> = Vec::new();
    for url in urls {
        let summary = summarize_add_input(&url);
        match ops::add_any(&state, &url, base_opts.clone()).await {
            Ok(_) => ok_count += 1,
            Err(e) => errors.push(format!("{summary}: {e}")),
        }
    }
    for (fname, bytes) in files {
        match ops::add_torrent_file(&state, &fname, bytes, base_opts.clone()).await {
            Ok(_) => ok_count += 1,
            Err(e) => errors.push(e),
        }
    }
    if ok_count > 0 {
        state.log(
            "INFO",
            format!("API qBittorrent : {ok_count} torrent(s) ajouté(s)"),
        );
        ok_text("Ok.")
    } else if errors.is_empty() {
        ok_text("Fails.")
    } else {
        state.log(
            "ERROR",
            format!("API qBittorrent : ajout échoué : {}", errors.join(" | ")),
        );
        ok_text("Fails.")
    }
}
