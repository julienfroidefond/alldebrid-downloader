use reqwest::multipart::{Form, Part};
use reqwest::{Client, Method, RequestBuilder};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;
use url::form_urlencoded;

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
#[serde(default)]
pub struct AdError {
    pub code: String,
    pub message: String,
}

impl AdError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for AdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.code.is_empty() {
            write!(f, "{}", self.message)
        } else {
            write!(f, "{} ({})", self.message, self.code)
        }
    }
}

#[derive(Deserialize)]
struct Envelope<T> {
    #[serde(default)]
    status: String,
    data: Option<T>,
    error: Option<AdError>,
}

pub fn api_base() -> String {
    std::env::var("AD_API_BASE")
        .unwrap_or_else(|_| "https://api.alldebrid.com".to_string())
        .trim_end_matches('/')
        .to_string()
}

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
#[serde(default)]
pub struct AdUserInfo {
    pub username: String,
    pub email: String,
    pub is_premium: bool,
    pub is_trial: bool,
    pub premium_until: u64,
    pub fidelity_points: u64,
}

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(default)]
pub struct AdUploaded {
    pub id: u64,
    pub hash: String,
    pub name: String,
    pub magnet: Option<String>,
    pub size: Option<u64>,
    pub ready: bool,
}

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct AdMagnetStatus {
    pub id: u64,
    pub filename: Option<String>,
    pub size: Option<u64>,
    pub status: Option<String>,
    pub status_code: Option<i32>,
    pub downloaded: Option<u64>,
    pub uploaded: Option<u64>,
    pub seeders: Option<u32>,
    pub download_speed: Option<u64>,
    pub upload_speed: Option<u64>,
    pub upload_date: Option<i64>,
    pub completion_date: Option<i64>,
}

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(default)]
pub struct AdFileNode {
    #[serde(rename = "n")]
    pub name: String,
    #[serde(rename = "s")]
    pub size: Option<u64>,
    #[serde(rename = "l")]
    pub link: Option<String>,
    #[serde(rename = "e")]
    pub entries: Option<Vec<AdFileNode>>,
}

#[derive(Deserialize, Serialize, Debug, Clone, Default)]
#[serde(default)]
pub struct AdPin {
    pub pin: String,
    pub check: String,
    pub expires_in: u64,
    pub user_url: String,
    pub base_url: String,
}

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(default)]
pub struct AdPinCheck {
    pub activated: bool,
    pub expires_in: u64,
    pub apikey: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct UploadList<T> {
    #[serde(default)]
    magnets: Vec<T>,
    #[serde(default)]
    files: Vec<T>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct UploadItem {
    id: u64,
    hash: String,
    name: String,
    #[serde(rename = "magnet")]
    magnet: Option<String>,
    size: Option<u64>,
    ready: bool,
    error: Option<AdError>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct MagnetStatusList {
    #[serde(deserialize_with = "one_or_many")]
    magnets: Vec<AdMagnetStatus>,
}

/// `magnets` est un tableau pour la liste complète, mais un objet unique quand
/// `/v4.1/magnet/status` est appelé avec un `id` : les deux formes sont acceptées.
fn one_or_many<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: DeserializeOwned,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany<T> {
        Many(Vec<T>),
        One(T),
    }
    Ok(match Option::<OneOrMany<T>>::deserialize(deserializer)? {
        Some(OneOrMany::Many(v)) => v,
        Some(OneOrMany::One(item)) => vec![item],
        None => Vec::new(),
    })
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct MagnetFilesItem {
    files: Vec<AdFileNode>,
    error: Option<AdError>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct MagnetFilesList {
    magnets: Vec<MagnetFilesItem>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct UnlockData {
    link: Option<String>,
    #[allow(dead_code)]
    filename: Option<String>,
    #[allow(dead_code)]
    filesize: Option<u64>,
    delayed: Option<u64>,
    status: Option<i32>,
    time_left: Option<u64>,
}

#[derive(Clone)]
pub struct AllDebrid {
    http: Client,
    base: String,
    token: String,
}

impl AllDebrid {
    pub fn with_base(http: Client, token: impl Into<String>, base: impl Into<String>) -> Self {
        Self {
            http,
            base: base.into().trim_end_matches('/').to_string(),
            token: token.into(),
        }
    }

    async fn exec<T: DeserializeOwned>(&self, rb: RequestBuilder) -> Result<T, AdError> {
        let rb = if self.token.is_empty() {
            rb
        } else {
            rb.header("Authorization", format!("Bearer {}", self.token))
        };
        let resp = rb
            .send()
            .await
            .map_err(|e| AdError::new("NETWORK_ERROR", format!("Erreur réseau AllDebrid: {e}")))?;
        let status = resp.status();
        let text = resp.text().await.map_err(|e| {
            AdError::new("NETWORK_ERROR", format!("Lecture réponse AllDebrid: {e}"))
        })?;
        let env: Envelope<T> = serde_json::from_str(&text).map_err(|e| {
            let preview: String = text.chars().take(200).collect();
            AdError::new(
                "PARSE_ERROR",
                format!(
                    "Réponse AllDebrid invalide (HTTP {}): {} [{}]",
                    status.as_u16(),
                    e,
                    preview
                ),
            )
        })?;
        if let Some(err) = env.error
            && (!err.code.is_empty() || !err.message.is_empty())
        {
            return Err(err);
        }
        if env.status != "success" {
            return Err(AdError::new(
                format!("HTTP_{}", status.as_u16()),
                format!("AllDebrid a répondu '{}'", env.status),
            ));
        }
        env.data
            .ok_or_else(|| AdError::new("EMPTY_DATA", "Réponse AllDebrid sans données"))
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, AdError> {
        let url = format!("{}{}", self.base, path);
        self.exec(self.http.request(Method::GET, url)).await
    }

    async fn post_form<T: DeserializeOwned>(
        &self,
        path: &str,
        pairs: &[(&str, String)],
    ) -> Result<T, AdError> {
        let url = format!("{}{}", self.base, path);
        let body = {
            let mut ser = form_urlencoded::Serializer::new(String::new());
            for (k, v) in pairs {
                ser.append_pair(k, v);
            }
            ser.finish()
        };
        self.exec(
            self.http
                .request(Method::POST, url)
                .header(
                    reqwest::header::CONTENT_TYPE,
                    "application/x-www-form-urlencoded",
                )
                .body(body),
        )
        .await
    }

    pub async fn user(&self) -> Result<AdUserInfo, AdError> {
        let value: Value = self.get("/v4/user").await?;
        let u = &value["user"];
        let premium_until = u["premiumUntil"]
            .as_u64()
            .or_else(|| {
                u["premiumUntil"]
                    .as_str()
                    .and_then(|s| s.parse::<u64>().ok())
            })
            .unwrap_or(0);
        Ok(AdUserInfo {
            username: u["username"].as_str().unwrap_or("").to_string(),
            email: u["email"].as_str().unwrap_or("").to_string(),
            is_premium: u["isPremium"].as_bool().unwrap_or(false),
            is_trial: u["isTrial"].as_bool().unwrap_or(false),
            premium_until,
            fidelity_points: u["fidelityPoints"].as_u64().unwrap_or(0),
        })
    }

    pub async fn upload_magnet(&self, magnet: &str) -> Result<AdUploaded, AdError> {
        let data: UploadList<UploadItem> = self
            .post_form(
                "/v4/magnet/upload",
                &[("magnets[]", magnet.trim().to_string())],
            )
            .await?;
        let item =
            data.magnets.into_iter().next().ok_or_else(|| {
                AdError::new("EMPTY_RESPONSE", "Aucun magnet retourné par AllDebrid")
            })?;
        if let Some(err) = item.error {
            return Err(err);
        }
        Ok(AdUploaded {
            id: item.id,
            hash: item.hash,
            name: item.name,
            magnet: item.magnet,
            size: item.size,
            ready: item.ready,
        })
    }

    pub async fn upload_torrent_file(
        &self,
        filename: &str,
        bytes: &[u8],
    ) -> Result<AdUploaded, AdError> {
        let url = format!("{}/v4/magnet/upload/file", self.base);
        let part = Part::bytes(bytes.to_vec())
            .file_name(filename.to_string())
            .mime_str("application/x-bittorrent")
            .map_err(|e| AdError::new("BUILD_ERROR", e.to_string()))?;
        let form = Form::new().part("files[]", part);
        let data: UploadList<UploadItem> = self
            .exec(self.http.request(Method::POST, url).multipart(form))
            .await?;
        let item = data.files.into_iter().next().ok_or_else(|| {
            AdError::new("EMPTY_RESPONSE", "Aucun fichier retourné par AllDebrid")
        })?;
        if let Some(err) = item.error {
            return Err(err);
        }
        Ok(AdUploaded {
            id: item.id,
            hash: item.hash,
            name: item.name,
            magnet: item.magnet,
            size: item.size,
            ready: item.ready,
        })
    }

    pub async fn magnet_status_all(&self) -> Result<Vec<AdMagnetStatus>, AdError> {
        let data: MagnetStatusList = self.post_form("/v4.1/magnet/status", &[]).await?;
        Ok(data.magnets)
    }

    pub async fn magnet_status(&self, id: u64) -> Result<Option<AdMagnetStatus>, AdError> {
        let data: MagnetStatusList = self
            .post_form("/v4.1/magnet/status", &[("id", id.to_string())])
            .await?;
        Ok(data.magnets.into_iter().find(|m| m.id == id))
    }

    pub async fn magnet_files(&self, id: u64) -> Result<Vec<AdFileNode>, AdError> {
        let data: MagnetFilesList = self
            .post_form("/v4/magnet/files", &[("id[]", id.to_string())])
            .await?;
        let item = data.magnets.into_iter().next().ok_or_else(|| {
            AdError::new("MAGNET_INVALID_ID", "Magnet introuvable chez AllDebrid")
        })?;
        if let Some(err) = item.error {
            return Err(err);
        }
        Ok(item.files)
    }

    pub async fn magnet_delete(&self, id: u64) -> Result<(), AdError> {
        let _: Value = self
            .post_form("/v4/magnet/delete", &[("id", id.to_string())])
            .await?;
        Ok(())
    }

    pub async fn magnet_restart(&self, id: u64) -> Result<(), AdError> {
        let _: Value = self
            .post_form("/v4/magnet/restart", &[("id", id.to_string())])
            .await?;
        Ok(())
    }

    async fn delayed_link(&self, id: u64) -> Result<String, AdError> {
        #[cfg(test)]
        const DELAYED_POLL_INTERVAL: Duration = Duration::from_millis(1);
        #[cfg(not(test))]
        const DELAYED_POLL_INTERVAL: Duration = Duration::from_secs(3);
        for _ in 0..120 {
            tokio::time::sleep(DELAYED_POLL_INTERVAL).await;
            let data: UnlockData = self
                .post_form("/v4/link/delayed", &[("id", id.to_string())])
                .await?;
            match data.status.unwrap_or(1) {
                2 => {
                    if let Some(link) = data.link {
                        return Ok(link);
                    }
                    return Err(AdError::new(
                        "LINK_MISSING",
                        "Lien déverrouillé absent de la réponse AllDebrid",
                    ));
                }
                3 => {
                    return Err(AdError::new(
                        "DELAYED_FAILED",
                        "AllDebrid n'a pas pu générer le lien de téléchargement",
                    ));
                }
                _ => {
                    let _ = data.time_left;
                }
            }
        }
        Err(AdError::new(
            "DELAYED_TIMEOUT",
            "Délai dépassé pour la génération du lien AllDebrid",
        ))
    }

    pub async fn unlock(&self, link: &str) -> Result<String, AdError> {
        let data: UnlockData = self
            .post_form("/v4/link/unlock", &[("link", link.to_string())])
            .await?;
        if let Some(link) = data.link
            && !link.is_empty()
        {
            return Ok(link);
        }
        if let Some(delayed) = data.delayed {
            return self.delayed_link(delayed).await;
        }
        Err(AdError::new(
            "LINK_MISSING",
            "Lien déverrouillé absent de la réponse AllDebrid",
        ))
    }

    pub async fn pin_get(&self) -> Result<AdPin, AdError> {
        self.get("/v4.1/pin/get").await
    }

    pub async fn pin_check(&self, pin: &str, check: &str) -> Result<AdPinCheck, AdError> {
        self.post_form(
            "/v4/pin/check",
            &[("pin", pin.to_string()), ("check", check.to_string())],
        )
        .await
    }
}

/// Codes d'erreur de déverrouillage pour lesquels une nouvelle tentative a du sens.
pub fn is_retryable_unlock_error(code: &str) -> bool {
    matches!(
        code,
        "LINK_TOO_MANY_DOWNLOADS"
            | "LINK_HOST_FULL"
            | "LINK_HOST_UNAVAILABLE"
            | "LINK_TEMPORARY_UNAVAILABLE"
            | "LINK_ERROR"
            | "NETWORK_ERROR"
    )
}

/// Traduit les codes d'erreur AllDebrid liés aux magnets en message lisible.
pub fn magnet_error_message(code: i32, status: &str) -> String {
    let fr = match code {
        5 => "Échec de l'envoi vers AllDebrid",
        6 => "Erreur interne AllDebrid (décompression)",
        7 => "Torrent indisponible : non téléchargé en 20 minutes (pas de pairs)",
        8 => "Fichier trop volumineux pour AllDebrid",
        9 => "Erreur interne AllDebrid",
        10 => "Téléchargement trop long (plus de 72h)",
        11 => "Fichier supprimé sur le site hôte",
        12 | 13 => "Échec du traitement par AllDebrid",
        14 => "Erreur de contact avec le tracker",
        15 => "Torrent indisponible : aucun pair",
        _ => "Erreur AllDebrid",
    };
    if status.is_empty() {
        fr.to_string()
    } else {
        format!("{fr} — {status}")
    }
}

#[cfg(test)]
mod tests;
