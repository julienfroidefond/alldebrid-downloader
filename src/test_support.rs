#![cfg(test)]
#![allow(dead_code)]
//! Outils de test partagés : dossier temporaire, faux serveur AllDebrid et
//! petites aides pour interroger le routeur axum.

use crate::config::{Config, ConfigPatch, TokenUpdate};
use crate::state::AppState;
use axum::body::Bytes;
use axum::extract::{Path as AxPath, Query, State};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use tokio::net::TcpListener;
use tower::ServiceExt;

pub struct TempDir {
    pub path: PathBuf,
}

pub fn test_password() -> &'static str {
    static PASSWORD: OnceLock<String> = OnceLock::new();
    PASSWORD
        .get_or_init(|| format!("test-{}", uuid::Uuid::new_v4()))
        .as_str()
}

impl TempDir {
    pub fn new() -> Self {
        let path = std::env::temp_dir().join(format!("ad-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn child(&self, rel: &str) -> PathBuf {
        self.path.join(rel)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[derive(Clone, Debug, Default)]
pub struct MockLink {
    pub filename: String,
    pub size: u64,
    pub byte: u8,
    pub truncate: Option<u64>,
    pub fail: bool,
    /// Octets servis par requête avant que le flux ne se fige (sans fermer).
    pub stall_after: Option<u64>,
    /// Délai entre deux morceaux de 10 000 octets (flux lent mais actif).
    pub chunk_delay_ms: u64,
    /// Corps envoyé sans Content-Length (transfert « chunked »).
    pub no_length: bool,
    /// Répond à une requête Range par un 206 dont le Content-Range commence à 0.
    pub bad_range: bool,
}

#[derive(Clone, Debug)]
pub struct MockMagnet {
    pub id: u64,
    pub hash: String,
    pub name: String,
    pub size: u64,
    pub status: String,
    pub status_code: i32,
    pub downloaded: u64,
    pub seeders: Option<u32>,
    pub download_speed: Option<u64>,
    pub files: Vec<Value>,
    pub ready_after_calls: u32,
}

pub struct MockInner {
    pub next_id: u64,
    pub magnets: HashMap<u64, MockMagnet>,
    pub links: HashMap<String, MockLink>,
    pub status_calls: HashMap<u64, u32>,
    pub deleted_ids: Vec<u64>,
    pub restarted_ids: Vec<u64>,
    pub upload_count: u32,
    pub file_upload_count: u32,
    pub user_calls: u32,
    pub user_error: Option<(String, String)>,
    pub upload_error: Option<(String, String)>,
    pub file_upload_error: Option<(String, String)>,
    pub restart_error: Option<(String, String)>,
    pub status_error: Option<(String, String)>,
    pub pin_activated: bool,
    pub pin_error: Option<(String, String)>,
    pub unlock_delayed: bool,
    pub unlock_error: Option<(String, String)>,
    pub unlock_calls: u32,
    pub status_all_returns_empty: bool,
    /// Avec un `id`, renvoie `magnets` sous forme d'objet unique (doc AllDebrid v4.1).
    pub status_single_as_object: bool,
    pub delayed_links: HashMap<u64, String>,
    pub download_requests: Vec<(String, Option<String>)>,
    pub file_upload_bodies: Vec<Vec<u8>>,
    /// Par nom de fichier : (code HTTP, nombre de réponses) renvoyées avant
    /// de servir le fichier (simule un lien expiré).
    pub expired: HashMap<String, (u16, u32)>,
}

impl MockInner {
    pub fn new() -> Self {
        Self {
            next_id: 100,
            magnets: HashMap::new(),
            links: HashMap::new(),
            status_calls: HashMap::new(),
            deleted_ids: Vec::new(),
            restarted_ids: Vec::new(),
            upload_count: 0,
            file_upload_count: 0,
            user_calls: 0,
            user_error: None,
            upload_error: None,
            file_upload_error: None,
            restart_error: None,
            status_error: None,
            pin_activated: true,
            pin_error: None,
            unlock_delayed: false,
            unlock_error: None,
            unlock_calls: 0,
            status_all_returns_empty: false,
            status_single_as_object: false,
            delayed_links: HashMap::new(),
            download_requests: Vec::new(),
            file_upload_bodies: Vec::new(),
            expired: HashMap::new(),
        }
    }

    pub fn register_link(&mut self, link: &str, filename: &str, size: u64, byte: u8) {
        self.links.insert(
            link.to_string(),
            MockLink {
                filename: filename.to_string(),
                size,
                byte,
                ..Default::default()
            },
        );
    }

    pub fn insert_magnet(
        &mut self,
        id: u64,
        hash: &str,
        name: &str,
        status_code: i32,
        files: Vec<Value>,
    ) -> &mut MockMagnet {
        let (status, size) = match status_code {
            1 => ("Downloading", 200000),
            4 => ("Ready", 200000),
            7 => ("Not downloaded in 20 min", 200000),
            9 => ("Internal error", 200000),
            15 => ("File not available - no peer", 200000),
            _ => ("Unknown", 200000),
        };
        self.magnets.insert(
            id,
            MockMagnet {
                id,
                hash: hash.to_string(),
                name: name.to_string(),
                size,
                status: status.to_string(),
                status_code,
                downloaded: 0,
                seeders: Some(5),
                download_speed: None,
                files,
                ready_after_calls: 2,
            },
        );
        self.magnets.get_mut(&id).unwrap()
    }
}

pub struct MockAd {
    pub base: String,
    pub inner: Arc<Mutex<MockInner>>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for MockAd {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl MockAd {
    pub async fn start() -> Self {
        let inner = Arc::new(Mutex::new(MockInner::new()));
        let app = mock_router(inner.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            base: format!("http://{addr}"),
            inner,
            handle,
        }
    }

    pub fn with_inner<R>(&self, f: impl FnOnce(&mut MockInner) -> R) -> R {
        let mut guard = self.inner.lock().unwrap();
        f(&mut guard)
    }

    /// URL de téléchargement direct (sans déverrouillage) d'un lien enregistré.
    pub fn file_url(&self, link: &str) -> String {
        let info = self.with_inner(|s| s.links.get(link).cloned().unwrap());
        direct_url(&self.base, &info)
    }
}

fn ok(data: Value) -> Response {
    Json(json!({"status": "success", "data": data})).into_response()
}

fn err(code: &str, message: &str) -> Response {
    Json(json!({"status": "error", "error": {"code": code, "message": message}})).into_response()
}

fn parse_pairs(body: &Bytes) -> Vec<(String, String)> {
    url::form_urlencoded::parse(body).into_owned().collect()
}

fn pairs_values(pairs: &[(String, String)], key: &str) -> Vec<String> {
    pairs
        .iter()
        .filter(|(k, _)| k == key || k.starts_with(&format!("{key}[")))
        .map(|(_, v)| v.clone())
        .collect()
}

fn host_base(headers: &HeaderMap) -> String {
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .filter(|h| !h.is_empty())
        .unwrap_or("127.0.0.1");
    format!("http://{host}")
}

fn direct_url(base: &str, link: &MockLink) -> String {
    let encoded = link.filename.replace(' ', "%20");
    let mut url = format!("{base}/dl/{encoded}?size={}&byte={}", link.size, link.byte);
    if let Some(t) = link.truncate {
        url.push_str(&format!("&truncate={t}"));
    }
    if link.fail {
        url.push_str("&fail=1");
    }
    if let Some(n) = link.stall_after {
        url.push_str(&format!("&stall_after={n}"));
    }
    if link.chunk_delay_ms > 0 {
        url.push_str(&format!("&delay={}", link.chunk_delay_ms));
    }
    if link.no_length {
        url.push_str("&nolen=1");
    }
    if link.bad_range {
        url.push_str("&badrange=1");
    }
    url
}

fn mock_router(inner: Arc<Mutex<MockInner>>) -> Router {
    Router::new()
        .route("/v4/user", get(user_handler))
        .route("/v4.1/pin/get", get(pin_get_handler))
        .route("/v4/pin/check", post(pin_check_handler))
        .route("/v4/magnet/upload", post(upload_magnet_handler))
        .route("/v4/magnet/upload/file", post(upload_file_handler))
        .route("/v4.1/magnet/status", post(status_handler))
        .route("/v4/magnet/files", post(files_handler))
        .route("/v4/magnet/delete", post(delete_handler))
        .route("/v4/magnet/restart", post(restart_handler))
        .route("/v4/link/unlock", post(unlock_handler))
        .route("/v4/link/delayed", post(delayed_handler))
        .route("/dl/{name}", get(download_handler))
        .route("/fake.torrent", get(fake_torrent_handler))
        .route("/missing.torrent", get(missing_torrent_handler))
        .route("/redirect.torrent", get(redirect_torrent_handler))
        .route("/loop.torrent", get(loop_torrent_handler))
        .route("/big.torrent", get(big_torrent_handler))
        .with_state(inner)
}

async fn redirect_torrent_handler() -> Response {
    (StatusCode::FOUND, [(header::LOCATION, "/fake.torrent")], "").into_response()
}

async fn loop_torrent_handler() -> Response {
    (StatusCode::FOUND, [(header::LOCATION, "/loop.torrent")], "").into_response()
}

async fn big_torrent_handler() -> Response {
    // Un peu plus que la limite de 16 Mio acceptée pour un .torrent.
    let body = vec![b'x'; 16 * 1024 * 1024 + 1024];
    (StatusCode::OK, body).into_response()
}

async fn fake_torrent_handler() -> Response {
    (
        [("content-type", "application/x-bittorrent")],
        b"d8:announce0:4:infod4:name4:testee".to_vec(),
    )
        .into_response()
}

async fn missing_torrent_handler() -> Response {
    (StatusCode::NOT_FOUND, "not found").into_response()
}

async fn user_handler(State(inner): State<Arc<Mutex<MockInner>>>, headers: HeaderMap) -> Response {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let mut guard = inner.lock().unwrap();
    guard.user_calls += 1;
    if let Some((code, msg)) = guard.user_error.clone() {
        return err(&code, &msg);
    }
    if token.contains("bad") {
        return err("AUTH_BAD_APIKEY", "The auth apikey is invalid");
    }
    ok(json!({"user": {
        "username": "mockuser",
        "email": "mock@example.com",
        "isPremium": true,
        "isTrial": false,
        "premiumUntil": "1999999999",
        "fidelityPoints": 42
    }}))
}

async fn pin_get_handler() -> Response {
    ok(json!({
        "pin": "ABCD",
        "check": "check-123",
        "expires_in": 600,
        "user_url": "https://alldebrid.com/pin/?pin=ABCD",
        "base_url": "https://alldebrid.com/pin/"
    }))
}

async fn pin_check_handler(State(inner): State<Arc<Mutex<MockInner>>>, body: Bytes) -> Response {
    let pairs = parse_pairs(&body);
    let _pin = pairs_values(&pairs, "pin");
    let guard = inner.lock().unwrap();
    if let Some((code, msg)) = guard.pin_error.clone() {
        return err(&code, &msg);
    }
    if guard.pin_activated {
        ok(json!({"activated": true, "apikey": "pin-api-key", "expires_in": 500}))
    } else {
        ok(json!({"activated": false, "expires_in": 500}))
    }
}

async fn upload_magnet_handler(
    State(inner): State<Arc<Mutex<MockInner>>>,
    body: Bytes,
) -> Response {
    let pairs = parse_pairs(&body);
    let magnets = pairs_values(&pairs, "magnets[]");
    let mut guard = inner.lock().unwrap();
    guard.upload_count += 1;
    if let Some((code, msg)) = guard.upload_error.clone() {
        return err(&code, &msg);
    }
    let mut out = Vec::new();
    for mag in magnets {
        let parsed = url::Url::parse(&mag).ok();
        let mut hash = String::new();
        let mut dn = String::new();
        if let Some(url) = parsed {
            for (k, v) in url.query_pairs() {
                if k == "xt" {
                    let value = v.to_string();
                    let lower = value.to_ascii_lowercase();
                    if let Some(rest) = lower.strip_prefix("urn:btih:") {
                        hash = rest.to_string();
                    }
                } else if k == "dn" {
                    dn = v.to_string();
                }
            }
        }
        if hash.is_empty() {
            out.push(json!({
                "magnet": mag,
                "error": {"code": "MAGNET_INVALID_URI", "message": "Magnet is not valid"}
            }));
            continue;
        }
        let lower_name = dn.to_lowercase();
        let name = if dn.trim().is_empty() {
            format!("Torrent {}", &hash[..hash.len().min(8)])
        } else {
            dn
        };
        let code = if lower_name.contains("dead") || hash.starts_with("dead") {
            15
        } else if (lower_name.contains("slow") && !lower_name.contains("slowdl"))
            || hash.starts_with("slow")
        {
            1
        } else if lower_name.contains("errmagnet") {
            9
        } else {
            4
        };
        let (status, ready) = match code {
            15 => ("File not available - no peer", false),
            1 => ("Downloading", false),
            9 => ("Internal error", false),
            _ => ("Ready", true),
        };
        let size = if lower_name.contains("multi") {
            400000
        } else {
            200000
        };
        let id = guard.next_id;
        guard.next_id += 1;
        guard.magnets.insert(
            id,
            MockMagnet {
                id,
                hash: hash.clone(),
                name: name.clone(),
                size,
                status: status.to_string(),
                status_code: code,
                downloaded: 0,
                seeders: Some(7),
                download_speed: None,
                files: Vec::new(),
                ready_after_calls: 2,
            },
        );
        out.push(json!({
            "magnet": mag,
            "hash": hash,
            "name": name,
            "size": size,
            "ready": ready,
            "id": id
        }));
    }
    ok(json!({"magnets": out}))
}

async fn upload_file_handler(State(inner): State<Arc<Mutex<MockInner>>>, body: Bytes) -> Response {
    let mut guard = inner.lock().unwrap();
    guard.file_upload_count += 1;
    guard.file_upload_bodies.push(body.to_vec());
    if let Some((code, msg)) = guard.file_upload_error.clone() {
        return err(&code, &msg);
    }
    let id = guard.next_id;
    guard.next_id += 1;
    let hash = "abcd".repeat(10);
    let name = "file-torrent".to_string();
    guard.magnets.insert(
        id,
        MockMagnet {
            id,
            hash: hash.clone(),
            name: name.clone(),
            size: 200000,
            status: "Ready".to_string(),
            status_code: 4,
            downloaded: 0,
            seeders: Some(3),
            download_speed: None,
            files: Vec::new(),
            ready_after_calls: 2,
        },
    );
    ok(json!({"files": [{
        "file": "fake.torrent",
        "name": name,
        "size": 200000,
        "hash": hash,
        "ready": true,
        "id": id
    }]}))
}

async fn status_handler(State(inner): State<Arc<Mutex<MockInner>>>, body: Bytes) -> Response {
    let pairs = parse_pairs(&body);
    let mut ids: Vec<u64> = pairs_values(&pairs, "id")
        .into_iter()
        .filter_map(|v| v.parse().ok())
        .collect();
    let mut guard = inner.lock().unwrap();
    if let Some((code, msg)) = guard.status_error.clone() {
        return err(&code, &msg);
    }
    let single_request = ids.len() == 1;
    let all_ids: Vec<u64> = if ids.is_empty() {
        if guard.status_all_returns_empty {
            return ok(json!({"magnets": []}));
        }
        guard.magnets.keys().copied().collect()
    } else {
        ids.sort_unstable();
        ids
    };
    let mut out = Vec::new();
    for id in all_ids {
        let (status_code, ready_after) = match guard.magnets.get(&id) {
            Some(m) => (m.status_code, m.ready_after_calls),
            None => continue,
        };
        let mut flip_ready = false;
        if status_code == 1 {
            let calls = {
                let c = guard.status_calls.entry(id).or_insert(0);
                *c += 1;
                *c
            };
            flip_ready = calls >= ready_after;
        }
        let m = guard.magnets.get_mut(&id).unwrap();
        if status_code == 1 {
            if flip_ready {
                m.status_code = 4;
                m.status = "Ready".to_string();
            } else {
                m.downloaded = m.size / 2;
                m.download_speed = Some(1024);
            }
        }
        out.push(json!({
            "id": m.id,
            "filename": m.name,
            "size": m.size,
            "status": m.status,
            "statusCode": m.status_code,
            "downloaded": m.downloaded,
            "uploaded": 0,
            "seeders": m.seeders,
            "downloadSpeed": m.download_speed,
            "uploadSpeed": 0,
            "uploadDate": 1700000000,
            "completionDate": 0
        }));
    }
    if single_request && guard.status_single_as_object {
        // Identifiant inconnu : `null` (le vrai service renvoie une erreur
        // MAGNET_INVALID_ID) ; suffit à tester le parsing tolérant.
        return ok(json!({"magnets": out.pop().unwrap_or(Value::Null)}));
    }
    ok(json!({"magnets": out}))
}

fn default_files_for(id: u64, m: &MockMagnet, links: &mut HashMap<String, MockLink>) -> Vec<Value> {
    if !m.files.is_empty() {
        return m.files.clone();
    }
    let lower = m.name.to_lowercase();
    if lower.contains("multi") {
        let mut entries = Vec::new();
        for (idx, (fname, size, byte)) in [
            ("episode1.mkv", 150000u64, b'1'),
            ("episode2.mkv", 150000u64, b'2'),
            ("sample.txt", 5000u64, b'3'),
        ]
        .into_iter()
        .enumerate()
        {
            let link = format!("https://alldebrid.com/f/{id}{}", idx + 1);
            links.insert(
                link.clone(),
                MockLink {
                    filename: fname.to_string(),
                    size,
                    byte,
                    ..Default::default()
                },
            );
            entries.push(json!({"n": fname, "s": size, "l": link}));
        }
        vec![json!({"n": "Season 01", "e": entries})]
    } else {
        let fname = if lower.ends_with(".mkv") {
            m.name.clone()
        } else {
            format!("{}.mkv", m.name)
        };
        let link = format!("https://alldebrid.com/f/{id}1");
        links.insert(
            link.clone(),
            MockLink {
                filename: fname.clone(),
                size: m.size,
                byte: b'B',
                ..Default::default()
            },
        );
        vec![json!({"n": fname, "s": m.size, "l": link})]
    }
}

async fn files_handler(State(inner): State<Arc<Mutex<MockInner>>>, body: Bytes) -> Response {
    let pairs = parse_pairs(&body);
    let ids: Vec<u64> = pairs_values(&pairs, "id[]")
        .into_iter()
        .filter_map(|v| v.parse().ok())
        .collect();
    let mut guard = inner.lock().unwrap();
    let mut out = Vec::new();
    for id in ids {
        if let Some(m) = guard.magnets.get(&id).cloned() {
            let its_links = &mut guard.links;
            let files = default_files_for(id, &m, its_links);
            out.push(json!({"id": id.to_string(), "files": files}));
        } else {
            out.push(json!({
                "id": id.to_string(),
                "error": {"code": "MAGNET_INVALID_ID", "message": "This magnet ID does not exist"}
            }));
        }
    }
    ok(json!({"magnets": out}))
}

async fn delete_handler(State(inner): State<Arc<Mutex<MockInner>>>, body: Bytes) -> Response {
    let pairs = parse_pairs(&body);
    let id: u64 = pairs_values(&pairs, "id")
        .first()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut guard = inner.lock().unwrap();
    if guard.magnets.remove(&id).is_none() {
        return err("MAGNET_INVALID_ID", "This magnet ID does not exist");
    }
    guard.deleted_ids.push(id);
    ok(json!({"message": "Magnet was successfully deleted"}))
}

async fn restart_handler(State(inner): State<Arc<Mutex<MockInner>>>, body: Bytes) -> Response {
    let pairs = parse_pairs(&body);
    let id: u64 = pairs_values(&pairs, "id")
        .first()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut guard = inner.lock().unwrap();
    if let Some((code, msg)) = guard.restart_error.clone() {
        return err(&code, &msg);
    }
    let Some(m) = guard.magnets.get_mut(&id) else {
        return err("MAGNET_INVALID_ID", "This magnet ID does not exist");
    };
    m.status_code = 1;
    m.status = "Downloading".to_string();
    m.downloaded = 0;
    guard.status_calls.remove(&id);
    guard.restarted_ids.push(id);
    ok(json!({"message": "Magnet was successfully restarted"}))
}

async fn unlock_handler(
    State(inner): State<Arc<Mutex<MockInner>>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let pairs = parse_pairs(&body);
    let link = pairs_values(&pairs, "link")
        .into_iter()
        .next()
        .unwrap_or_default();
    let mut guard = inner.lock().unwrap();
    guard.unlock_calls += 1;
    if let Some((code, msg)) = guard.unlock_error.clone() {
        return err(&code, &msg);
    }
    if guard.unlock_delayed {
        let delayed_id = 777;
        guard.delayed_links.insert(delayed_id, link);
        return ok(json!({"delayed": delayed_id}));
    }
    let Some(info) = guard.links.get(&link).cloned() else {
        return err("LINK_DOWN", "This link is not available");
    };
    let url = direct_url(&host_base(&headers), &info);
    ok(json!({"link": url, "filename": info.filename, "filesize": info.size, "host": "mock"}))
}

async fn delayed_handler(
    State(inner): State<Arc<Mutex<MockInner>>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let pairs = parse_pairs(&body);
    let id: u64 = pairs_values(&pairs, "id")
        .first()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let guard = inner.lock().unwrap();
    let Some(link) = guard.delayed_links.get(&id) else {
        return err("DELAYED_INVALID_ID", "Invalid delayed id");
    };
    let Some(info) = guard.links.get(link).cloned() else {
        return err("LINK_DOWN", "This link is not available");
    };
    let url = direct_url(&host_base(&headers), &info);
    ok(json!({"status": 2, "time_left": 0, "link": url}))
}

async fn download_handler(
    State(inner): State<Arc<Mutex<MockInner>>>,
    AxPath(name): AxPath<String>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let range_header = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    {
        let mut guard = inner.lock().unwrap();
        guard
            .download_requests
            .push((name.clone(), range_header.clone()));
        if let Some((code, remaining)) = guard.expired.get_mut(&name)
            && *remaining > 0
        {
            *remaining -= 1;
            return StatusCode::from_u16(*code).unwrap().into_response();
        }
    }
    if q.get("fail").map(|v| v == "1").unwrap_or(false) {
        return (StatusCode::INTERNAL_SERVER_ERROR, "download failed").into_response();
    }
    let flag = |key: &str| q.get(key).map(|v| v == "1").unwrap_or(false);
    let size: u64 = q.get("size").and_then(|v| v.parse().ok()).unwrap_or(0);
    let byte: u8 = q.get("byte").and_then(|v| v.parse().ok()).unwrap_or(b'B');
    let end = q
        .get("truncate")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(size)
        .min(size);
    let start: u64 = range_header
        .as_deref()
        .and_then(|r| r.strip_prefix("bytes="))
        .and_then(|r| r.split('-').next())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    if start >= size || start >= end {
        let mut resp = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
        resp.headers_mut().insert(
            header::CONTENT_RANGE,
            format!("bytes */{size}").parse().unwrap(),
        );
        return resp;
    }
    let len = (end - start) as usize;
    let mut resp = if start > 0 {
        StatusCode::PARTIAL_CONTENT.into_response()
    } else {
        StatusCode::OK.into_response()
    };
    if start > 0 {
        let announced = if flag("badrange") { 0 } else { start };
        resp.headers_mut().insert(
            header::CONTENT_RANGE,
            format!("bytes {announced}-{}/{size}", end - 1)
                .parse()
                .unwrap(),
        );
    }
    let no_length = flag("nolen");
    if !no_length {
        resp.headers_mut()
            .insert(header::CONTENT_LENGTH, len.to_string().parse().unwrap());
    }
    resp.headers_mut()
        .insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
    let stall_after: Option<usize> = q.get("stall_after").and_then(|v| v.parse().ok());
    let delay_ms: u64 = q.get("delay").and_then(|v| v.parse().ok()).unwrap_or(0);
    if stall_after.is_none() && delay_ms == 0 && !no_length {
        *resp.body_mut() = axum::body::Body::from(vec![byte; len]);
        return resp;
    }
    // Corps en flux : morceaux de 10 000 octets, éventuellement espacés, puis
    // éventuellement figé (connexion ouverte, plus aucun octet).
    let served = stall_after.map(|n| n.min(len)).unwrap_or(len);
    let stalls = served < len;
    let chunks: Vec<usize> = (0..served)
        .step_by(10_000)
        .map(|off| (served - off).min(10_000))
        .collect();
    let stream = futures_util::stream::iter(chunks)
        .then(move |n| async move {
            if delay_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            }
            Ok::<_, std::io::Error>(Bytes::from(vec![byte; n]))
        })
        .chain(futures_util::stream::once(async move {
            if stalls {
                futures_util::future::pending::<()>().await;
            }
            Ok::<_, std::io::Error>(Bytes::new())
        }));
    *resp.body_mut() = axum::body::Body::from_stream(stream);
    resp
}

// ---------------------------------------------------------------------------
// Application de test
// ---------------------------------------------------------------------------

pub struct TestApp {
    pub dir: TempDir,
    pub state: Arc<AppState>,
}

impl TestApp {
    pub async fn new(mock: &MockAd) -> Self {
        Self::with_config(mock, None).await
    }

    pub async fn with_config(mock: &MockAd, cfg: Option<Config>) -> Self {
        let dir = TempDir::new();
        let mut config = cfg.unwrap_or_default();
        if config.default_save_path.trim().is_empty()
            || config.default_save_path == Config::default().default_save_path
        {
            config.default_save_path = dir.child("downloads").to_string_lossy().to_string();
        }
        if config.alldebrid_token.trim().is_empty() {
            config.alldebrid_token = "test-token".to_string();
        }
        // Les tests d'authentification utilisent un secret explicite, distinct
        // de toute valeur de configuration de production.
        if !config.has_web_password() {
            config.set_web_password(test_password()).unwrap();
        }
        config.listen_addr = "127.0.0.1".to_string();
        let config_path = dir.child("config.json");
        let state_path = dir.child("torrents.json");
        let http = reqwest::Client::builder()
            .user_agent("alldebrid-downloader-test")
            .build()
            .unwrap();
        let state = Arc::new(
            AppState::new(
                dir.path.clone(),
                config_path,
                state_path,
                config,
                http,
                mock.base.clone(),
            )
            .await,
        );
        // Les tests utilisent un faux serveur local (127.0.0.1) : autoriser les URLs locales.
        state.allow_private_url_fetch.store(true, Ordering::Relaxed);
        Self { dir, state }
    }

    pub fn router(&self) -> Router {
        crate::build_router(self.state.clone())
    }

    pub async fn session_cookie(&self) -> String {
        let token = self.state.sessions.create_session().await;
        format!("SID={token}")
    }
}

/// Modifie la configuration d'un état de test via le store (validation et
/// persistance comprises).
pub async fn patch_config(state: &AppState, patch: ConfigPatch) {
    state.config.apply(patch).await.unwrap();
}

/// Supprime le jeton AllDebrid de la configuration de test.
pub async fn clear_ad_token(state: &AppState) {
    patch_config(
        state,
        ConfigPatch {
            alldebrid_token: Some(TokenUpdate::Clear),
            ..Default::default()
        },
    )
    .await;
}

pub async fn send(app: &Router, req: Request<axum::body::Body>) -> Response {
    app.clone().oneshot(req).await.unwrap()
}

pub fn get_req(path: &str, cookie: Option<&str>) -> Request<axum::body::Body> {
    let mut b = Request::builder().method(Method::GET).uri(path);
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    b.body(axum::body::Body::empty()).unwrap()
}

pub fn post_empty(path: &str, cookie: Option<&str>) -> Request<axum::body::Body> {
    let mut b = Request::builder().method(Method::POST).uri(path);
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    b.body(axum::body::Body::empty()).unwrap()
}

pub fn post_form(
    path: &str,
    cookie: Option<&str>,
    form: &[(&str, &str)],
) -> Request<axum::body::Body> {
    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in form {
        ser.append_pair(k, v);
    }
    let body = ser.finish();
    let mut b = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    b.body(axum::body::Body::from(body)).unwrap()
}

pub fn post_json(path: &str, cookie: Option<&str>, value: &Value) -> Request<axum::body::Body> {
    let mut b = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    b.body(axum::body::Body::from(value.to_string())).unwrap()
}

pub fn post_multipart(
    path: &str,
    cookie: Option<&str>,
    boundary: &str,
    parts: &[(&str, Option<&str>, &[u8])],
) -> Request<axum::body::Body> {
    let mut body: Vec<u8> = Vec::new();
    for (name, filename, data) in parts {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        match filename {
            Some(f) => body.extend_from_slice(
                format!(
                    "Content-Disposition: form-data; name=\"{name}\"; filename=\"{f}\"\r\nContent-Type: application/x-bittorrent\r\n\r\n"
                )
                .as_bytes(),
            ),
            None => body.extend_from_slice(
                format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
            ),
        }
        body.extend_from_slice(data);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    let mut b = Request::builder().method(Method::POST).uri(path).header(
        header::CONTENT_TYPE,
        format!("multipart/form-data; boundary={boundary}"),
    );
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    b.body(axum::body::Body::from(body)).unwrap()
}

pub async fn body_text(resp: Response) -> String {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).to_string()
}

pub async fn body_json(resp: Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}
