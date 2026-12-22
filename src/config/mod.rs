use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::ops::RangeInclusive;
use std::path::{Component, Path, PathBuf};

use crate::model::{ArrFailurePolicy, MAX_AUTO_RETRIES};

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct CategoryConfig {
    pub save_path: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct Config {
    pub listen_addr: String,
    pub listen_port: u16,
    pub web_username: String,
    /// Hash Argon2id du mot de passe web (jamais le mot de passe en clair).
    pub web_password_hash: String,
    /// Ancien champ en clair, uniquement lu pour migration puis effacé.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub web_password: String,
    pub alldebrid_token: String,
    pub default_save_path: String,
    pub categories: BTreeMap<String, CategoryConfig>,
    pub max_concurrent_downloads: usize,
    pub download_parallelism: usize,
    pub ad_poll_interval_secs: u64,
    /// Vide = tous les fichiers. Sinon liste d'extensions sans point (ex: mkv, mp4, srt)
    pub allowed_extensions: Vec<String>,
    pub exclude_samples: bool,
    pub add_paused_default: bool,
    pub auto_retry_unavailable: bool,
    pub auto_retry_interval_secs: u64,
    /// Signale aux *arr les torrents en échec définitif chez AllDebrid en les
    /// retirant de l'API qBittorrent (voir [`Torrent::definitive_failure`]).
    ///
    /// [`Torrent::definitive_failure`]: crate::model::Torrent::definitive_failure
    pub report_failures_to_arr: bool,
    /// Relances automatiques infructueuses avant signalement (sans effet si la
    /// relance automatique est désactivée : le signalement est alors immédiat).
    pub report_failure_after: u32,
}

/// Bornes des réglages numériques : source unique pour l'UI web et l'API qBittorrent.
pub const MAX_CONCURRENT_DOWNLOADS: RangeInclusive<usize> = 1..=20;
pub const DOWNLOAD_PARALLELISM: RangeInclusive<usize> = 1..=8;
pub const AD_POLL_INTERVAL_SECS: RangeInclusive<u64> = 1..=60;
pub const AUTO_RETRY_INTERVAL_SECS: RangeInclusive<u64> = 60..=7 * 24 * 3600;
/// Au-delà de `MAX_AUTO_RETRIES`, plus aucune relance n'a lieu : le plafond
/// des relances suffit alors à rendre l'échec définitif.
pub const REPORT_FAILURE_AFTER: RangeInclusive<u32> = 1..=MAX_AUTO_RETRIES;
pub const DEFAULT_REPORT_FAILURE_AFTER: u32 = 3;
pub const DEFAULT_LISTEN_PORT: u16 = 3000;
/// Adresse d'écoute par défaut (locale : rien n'est exposé sans action explicite).
pub const DEFAULT_LISTEN_ADDR: &str = "127.0.0.1";
/// Longueur minimale d'un nouveau mot de passe web (cohérent avec l'avertissement
/// émis au démarrage pour `AD_ADMIN_PASSWORD`).
pub const MIN_PASSWORD_LEN: usize = 8;

/// Vrai si l'adresse d'écoute est une adresse IP littérale (v4 ou v6) :
/// toute autre valeur empêcherait le serveur de redémarrer.
pub fn is_valid_listen_addr(addr: &str) -> bool {
    addr.trim().parse::<std::net::IpAddr>().is_ok()
}

/// Modification du jeton AllDebrid demandée par un appelant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenUpdate {
    /// Nouveau jeton (ignoré s'il est vide après trim).
    Set(String),
    /// Suppression du jeton.
    Clear,
}

/// Modification partielle de la configuration (champs absents = inchangés).
/// Les valeurs sont brutes : `Config::apply_patch` les valide et les normalise.
#[derive(Debug, Clone, Default)]
pub struct ConfigPatch {
    pub alldebrid_token: Option<TokenUpdate>,
    pub web_username: Option<String>,
    /// Mot de passe en clair, haché lors de l'application.
    pub web_password: Option<String>,
    pub default_save_path: Option<String>,
    /// Remplace l'ensemble des catégories : `(nom, chemin)`.
    pub categories: Option<Vec<(String, String)>>,
    pub max_concurrent_downloads: Option<usize>,
    pub download_parallelism: Option<usize>,
    pub ad_poll_interval_secs: Option<u64>,
    pub allowed_extensions: Option<Vec<String>>,
    pub exclude_samples: Option<bool>,
    pub add_paused_default: Option<bool>,
    pub auto_retry_unavailable: Option<bool>,
    pub auto_retry_interval_secs: Option<u64>,
    pub report_failures_to_arr: Option<bool>,
    pub report_failure_after: Option<u32>,
    pub listen_addr: Option<String>,
    pub listen_port: Option<u16>,
}

/// Changement effectif du jeton AllDebrid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenChange {
    Updated,
    Cleared,
}

/// Résumé des effets d'un patch, pour que les appelants décident des effets
/// de bord (révocation de sessions, rafraîchissement du compte, journal…).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigChanges {
    /// La configuration diffère de l'état précédent.
    pub changed: bool,
    /// Identifiant ou mot de passe web modifié.
    pub credentials_changed: bool,
    /// Un changement d'identifiants a été ignoré car ils sont gérés par
    /// l'environnement (`AD_ADMIN_*`).
    pub credentials_locked_ignored: bool,
    /// La limite de téléchargements simultanés a changé.
    pub max_concurrent_downloads_changed: bool,
    /// La limite de téléchargements simultanés a été abaissée (les torrents en
    /// excédent doivent être mis en pause).
    pub max_concurrent_downloads_decreased: bool,
    pub token: Option<TokenChange>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    PasswordHash(String),
    Persist(String),
    MissingCategory,
    /// Nouveau mot de passe plus court que `MIN_PASSWORD_LEN`.
    PasswordTooShort,
    /// Adresse d'écoute qui n'est pas une adresse IP.
    InvalidListenAddr(String),
    /// Identifiants gérés par l'environnement : non modifiables à chaud.
    CredentialsLocked,
}

impl ConfigError {
    /// Erreur due à une valeur invalide fournie par l'appelant (et non à une
    /// défaillance interne) : à renvoyer au client avec un statut 4xx.
    pub fn is_validation(&self) -> bool {
        matches!(
            self,
            ConfigError::PasswordTooShort
                | ConfigError::InvalidListenAddr(_)
                | ConfigError::CredentialsLocked
        )
    }
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigError::PasswordHash(e) => write!(f, "Hachage du mot de passe impossible : {e}"),
            ConfigError::Persist(e) => write!(f, "Sauvegarde de la configuration impossible: {e}"),
            ConfigError::MissingCategory => write!(f, "Missing category"),
            ConfigError::PasswordTooShort => write!(
                f,
                "Le mot de passe doit contenir au moins {MIN_PASSWORD_LEN} caractères"
            ),
            ConfigError::InvalidListenAddr(a) => write!(
                f,
                "Adresse d'écoute invalide « {a} » : indiquez une adresse IP (ex. 127.0.0.1 ou 0.0.0.0)"
            ),
            ConfigError::CredentialsLocked => write!(
                f,
                "Identifiants gérés par l'environnement (AD_ADMIN_USERNAME / AD_ADMIN_PASSWORD) : modifiez-les dans la configuration du serveur puis redémarrez"
            ),
        }
    }
}

/// Normalise une catégorie : nom trimé (vide = rejet), chemin vide conservé
/// tel quel (= dossier par défaut/nom), sinon rendu absolu.
pub fn normalize_category(name: &str, save_path: &str) -> Option<(String, CategoryConfig)> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let sp = save_path.trim();
    let save_path = if sp.is_empty() {
        String::new()
    } else {
        absolutize(sp)
    };
    Some((name.to_string(), CategoryConfig { save_path }))
}

pub fn hash_password(password: &str) -> Result<String, String> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| e.to_string())
}

pub fn verify_password_hash(hash: &str, password: &str) -> bool {
    match PasswordHash::new(hash) {
        Ok(parsed) => Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok(),
        Err(_) => false,
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdminBootstrap {
    pub changed: bool,
    pub used_env: bool,
}

/// Initialise les identifiants administrateur au démarrage.
///
/// `AD_ADMIN_USERNAME` et `AD_ADMIN_PASSWORD` (ou `AD_ADMIN_PASSWORD_FILE`)
/// sont obligatoires à chaque démarrage et constituent la source de vérité :
/// ils écrasent à chaque démarrage les identifiants persistés (`changed` indique
/// qu'ils différaient, l'appelant révoque alors toutes les sessions) et
/// verrouillent leur modification via l'UI et l'API qBittorrent (`used_env`).
/// La configuration persistée ne peut jamais servir de compte de secours.
pub fn bootstrap_admin_credentials(
    config: &mut Config,
    username_env: Option<&str>,
    password_env: Option<&str>,
    password_file_env: Option<&str>,
) -> Result<AdminBootstrap, String> {
    let Some(username) = username_env.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(
            "Identifiants administrateur absents : définissez AD_ADMIN_USERNAME et AD_ADMIN_PASSWORD dans l'environnement (.env), ou utilisez AD_ADMIN_PASSWORD_FILE pour le secret."
                .to_string(),
        );
    };
    let env_password = password_env.filter(|s| !s.is_empty()).map(str::to_string);
    let mut password = env_password;
    if let Some(path) = password_file_env.map(str::trim).filter(|s| !s.is_empty()) {
        let content = fs::read_to_string(path)
            .map_err(|e| format!("Lecture de AD_ADMIN_PASSWORD_FILE ({path}) impossible : {e}"))?;
        let pw = content.trim_end_matches(['\r', '\n']).to_string();
        if pw.is_empty() {
            return Err(format!("AD_ADMIN_PASSWORD_FILE ({path}) est vide"));
        }
        password = Some(pw);
    }
    let Some(password) = password else {
        return Err(
            "Mot de passe administrateur absent : définissez AD_ADMIN_PASSWORD ou AD_ADMIN_PASSWORD_FILE dans l'environnement (.env ou Docker secret)."
                .to_string(),
        );
    };

    let username_changed = config.web_username != username;
    if username_changed {
        config.web_username = username.to_string();
    }
    let password_changed = !config.verify_web_password(&password);
    if password_changed {
        config
            .set_web_password(&password)
            .map_err(|e| format!("Hachage du mot de passe impossible : {e}"))?;
    }
    Ok(AdminBootstrap {
        changed: username_changed || password_changed,
        used_env: true,
    })
}

/// Comparaison à temps constant (pour les chaînes non hachées).
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();
    let mut diff = a.len() ^ b.len();
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= (*x ^ *y) as usize;
    }
    diff == 0
}

impl Default for Config {
    fn default() -> Self {
        Self {
            // Écoute locale par défaut : n'expose pas l'interface sur le réseau sans action explicite.
            listen_addr: "127.0.0.1".to_string(),
            listen_port: DEFAULT_LISTEN_PORT,
            web_username: "admin".to_string(),
            web_password_hash: String::new(),
            web_password: String::new(),
            alldebrid_token: String::new(),
            default_save_path: default_download_dir().to_string_lossy().to_string(),
            categories: BTreeMap::new(),
            max_concurrent_downloads: 2,
            download_parallelism: 2,
            ad_poll_interval_secs: 3,
            allowed_extensions: Vec::new(),
            exclude_samples: false,
            add_paused_default: false,
            auto_retry_unavailable: false,
            auto_retry_interval_secs: 3600,
            report_failures_to_arr: false,
            report_failure_after: DEFAULT_REPORT_FAILURE_AFTER,
        }
    }
}

pub fn default_download_dir() -> PathBuf {
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("downloads")
}

/// Nettoie lexicalement un chemin (sans accès disque) pour supprimer `.` et `..`.
pub fn clean_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Joint un chemin relatif à une base en refusant toute traversée (`..`), racine
/// ou préfixe absolu. Retourne `None` si le chemin relatif est dangereux.
pub fn safe_join(base: &Path, rel: &str) -> Option<PathBuf> {
    let rel_path = Path::new(rel);
    let mut out = base.to_path_buf();
    let mut has_component = false;
    for comp in rel_path.components() {
        match comp {
            Component::Normal(part) => {
                out.push(part);
                has_component = true;
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if has_component { Some(out) } else { None }
}

/// Rend un chemin absolu (relatif au répertoire courant si besoin).
pub fn absolutize(p: &str) -> String {
    let raw = PathBuf::from(p);
    let abs = if raw.is_absolute() {
        raw
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(raw)
    };
    clean_path(&abs).to_string_lossy().to_string()
}

/// Variable d'environnement listant des racines d'écriture supplémentaires.
pub const ALLOWED_ROOTS_ENV: &str = "AD_ALLOWED_ROOTS";

/// Analyse `AD_ALLOWED_ROOTS` : chemins absolus séparés par `:` ou `,`. Les
/// entrées vides ou relatives sont ignorées (une racine relative dépendrait du
/// répertoire courant, ce qui la rendrait ambiguë).
pub fn parse_allowed_roots(raw: &str) -> Vec<PathBuf> {
    raw.split([':', ','])
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| clean_path(&p))
        .collect()
}

/// Racines supplémentaires lues dans l'environnement (relu à chaque appel :
/// les ajouts sont rares et la lecture est peu coûteuse).
fn env_allowed_roots() -> Vec<PathBuf> {
    std::env::var(ALLOWED_ROOTS_ENV)
        .map(|raw| parse_allowed_roots(&raw))
        .unwrap_or_default()
}

/// Canonicalise la plus longue partie existante de `path` puis y rajoute le
/// reste (encore inexistant) : un lien symbolique présent dans la partie
/// existante est ainsi résolu, même si le dossier final n'existe pas encore.
fn canonicalize_existing_prefix(path: &Path) -> Option<PathBuf> {
    let mut existing = path.to_path_buf();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(canon) = fs::canonicalize(&existing) {
            let mut out = canon;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return Some(clean_path(&out));
        }
        let name = existing.file_name()?.to_os_string();
        rest.push(name);
        if !existing.pop() {
            return None;
        }
    }
}

/// `path` est-il situé dans (ou égal à) l'une des `roots` ?
///
/// Le contrôle est d'abord lexical (après suppression de `.`/`..`), puis
/// refait sur les chemins canonicalisés pour qu'un lien symbolique placé dans
/// une racine ne permette pas d'écrire ailleurs.
pub fn path_within_roots(path: &Path, roots: &[PathBuf]) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let lexical = clean_path(path);
    let Some(canonical) = canonicalize_existing_prefix(&lexical) else {
        return false;
    };
    roots.iter().filter(|r| r.is_absolute()).any(|root| {
        let root_lexical = clean_path(root);
        let root_canonical =
            canonicalize_existing_prefix(&root_lexical).unwrap_or(root_lexical.clone());
        lexical.starts_with(&root_lexical) && canonical.starts_with(&root_canonical)
    })
}

impl Config {
    /// Politique de signalement des échecs aux *arr, `None` si l'option est inactive.
    pub fn arr_failure_policy(&self) -> Option<ArrFailurePolicy> {
        self.report_failures_to_arr.then_some(ArrFailurePolicy {
            auto_retry: self.auto_retry_unavailable,
            after: self.report_failure_after,
        })
    }

    pub fn load(path: &Path) -> Self {
        let mut cfg: Config = match fs::read_to_string(path) {
            Ok(s) => serde_json::from_str(&s).unwrap_or_else(|e| {
                eprintln!(
                    "[config] fichier de configuration invalide ({e}), valeurs par défaut utilisées"
                );
                Config::default()
            }),
            Err(_) => Config::default(),
        };
        // Migration : un ancien mot de passe en clair est immédiatement haché puis effacé.
        if !cfg.web_password.is_empty() {
            let initial = std::mem::take(&mut cfg.web_password);
            cfg.web_password_hash = hash_password(&initial).unwrap_or_default();
        }
        cfg.web_password.clear();
        cfg.normalize();
        cfg
    }

    /// Applique les invariants de la configuration (bornes, chemins absolus,
    /// catégories et extensions normalisées). Idempotent : appelé au chargement
    /// et après chaque modification, de sorte que les lecteurs n'aient jamais à
    /// re-valider les valeurs.
    pub fn normalize(&mut self) {
        if self.default_save_path.trim().is_empty() {
            self.default_save_path = default_download_dir().to_string_lossy().to_string();
        }
        self.default_save_path = absolutize(self.default_save_path.trim());
        self.categories = std::mem::take(&mut self.categories)
            .into_iter()
            .filter_map(|(name, cat)| normalize_category(&name, &cat.save_path))
            .collect();
        self.allowed_extensions = normalize_extensions(&self.allowed_extensions);
        self.max_concurrent_downloads = self.max_concurrent_downloads.clamp(
            *MAX_CONCURRENT_DOWNLOADS.start(),
            *MAX_CONCURRENT_DOWNLOADS.end(),
        );
        self.download_parallelism = self
            .download_parallelism
            .clamp(*DOWNLOAD_PARALLELISM.start(), *DOWNLOAD_PARALLELISM.end());
        self.ad_poll_interval_secs = self
            .ad_poll_interval_secs
            .clamp(*AD_POLL_INTERVAL_SECS.start(), *AD_POLL_INTERVAL_SECS.end());
        self.auto_retry_interval_secs = self.auto_retry_interval_secs.clamp(
            *AUTO_RETRY_INTERVAL_SECS.start(),
            *AUTO_RETRY_INTERVAL_SECS.end(),
        );
        self.report_failure_after = self
            .report_failure_after
            .clamp(*REPORT_FAILURE_AFTER.start(), *REPORT_FAILURE_AFTER.end());
        if self.listen_port == 0 {
            self.listen_port = DEFAULT_LISTEN_PORT;
        }
    }

    /// Applique un patch partiel puis renormalise. Atomique : en cas d'erreur
    /// (hachage du mot de passe), la configuration n'est pas modifiée.
    ///
    /// Les valeurs vides (jeton, utilisateur, mot de passe, chemin, adresse,
    /// port nul) sont ignorées, comme le faisaient les deux API HTTP.
    pub fn apply_patch(&mut self, patch: ConfigPatch) -> Result<ConfigChanges, ConfigError> {
        // Validation et hachage d'abord : ce sont les seules étapes faillibles.
        let listen_addr = match patch.listen_addr.as_deref().map(str::trim) {
            Some(a) if !a.is_empty() => {
                if !is_valid_listen_addr(a) {
                    return Err(ConfigError::InvalidListenAddr(
                        a.chars().take(100).collect(),
                    ));
                }
                Some(a.to_string())
            }
            _ => None,
        };
        let password_hash = match patch.web_password.as_deref() {
            Some(p) if !p.is_empty() => {
                if p.chars().count() < MIN_PASSWORD_LEN {
                    return Err(ConfigError::PasswordTooShort);
                }
                Some(hash_password(p).map_err(ConfigError::PasswordHash)?)
            }
            _ => None,
        };
        let before = self.clone();
        let mut changes = ConfigChanges::default();

        match patch.alldebrid_token {
            Some(TokenUpdate::Set(tok)) => {
                let t = tok.trim();
                if !t.is_empty() && t != self.alldebrid_token {
                    self.alldebrid_token = t.to_string();
                    changes.token = Some(TokenChange::Updated);
                }
            }
            Some(TokenUpdate::Clear) if !self.alldebrid_token.is_empty() => {
                self.alldebrid_token.clear();
                changes.token = Some(TokenChange::Cleared);
            }
            Some(TokenUpdate::Clear) | None => {}
        }
        if let Some(u) = patch.web_username {
            let u = u.trim();
            if !u.is_empty() && u != self.web_username {
                self.web_username = u.to_string();
                changes.credentials_changed = true;
            }
        }
        if let Some(hash) = password_hash {
            self.web_password_hash = hash;
            self.web_password.clear();
            changes.credentials_changed = true;
        }
        if let Some(sp) = patch.default_save_path
            && !sp.trim().is_empty()
        {
            self.default_save_path = sp.trim().to_string();
        }
        if let Some(cats) = patch.categories {
            self.categories = cats
                .iter()
                .filter_map(|(name, path)| normalize_category(name, path))
                .collect();
        }
        if let Some(m) = patch.max_concurrent_downloads {
            self.max_concurrent_downloads = m;
        }
        if let Some(p) = patch.download_parallelism {
            self.download_parallelism = p;
        }
        if let Some(i) = patch.ad_poll_interval_secs {
            self.ad_poll_interval_secs = i;
        }
        if let Some(exts) = patch.allowed_extensions {
            self.allowed_extensions = exts;
        }
        if let Some(b) = patch.exclude_samples {
            self.exclude_samples = b;
        }
        if let Some(b) = patch.add_paused_default {
            self.add_paused_default = b;
        }
        if let Some(b) = patch.auto_retry_unavailable {
            self.auto_retry_unavailable = b;
        }
        if let Some(i) = patch.auto_retry_interval_secs {
            self.auto_retry_interval_secs = i;
        }
        if let Some(b) = patch.report_failures_to_arr {
            self.report_failures_to_arr = b;
        }
        if let Some(n) = patch.report_failure_after {
            self.report_failure_after = n;
        }
        if let Some(a) = listen_addr {
            self.listen_addr = a;
        }
        if let Some(p) = patch.listen_port
            && p > 0
        {
            self.listen_port = p;
        }
        self.normalize();
        changes.changed = *self != before;
        changes.max_concurrent_downloads_changed =
            self.max_concurrent_downloads != before.max_concurrent_downloads;
        changes.max_concurrent_downloads_decreased =
            self.max_concurrent_downloads < before.max_concurrent_downloads;
        Ok(changes)
    }

    /// Crée ou remplace une catégorie (nom et chemin normalisés).
    pub fn set_category(&mut self, name: &str, save_path: &str) -> Result<String, ConfigError> {
        let (name, cat) =
            normalize_category(name, save_path).ok_or(ConfigError::MissingCategory)?;
        self.categories.insert(name.clone(), cat);
        Ok(name)
    }

    /// Supprime les catégories nommées ; retourne `true` si au moins une existait.
    pub fn remove_categories(&mut self, names: &[String]) -> bool {
        let mut removed = false;
        for n in names {
            removed |= self.categories.remove(n.trim()).is_some();
        }
        removed
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let data = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        // Fichier temporaire 0600 synchronisé (fsync) puis renommé.
        crate::storage::write_atomic(path, &data)
    }

    /// Chemin d'enregistrement effectif pour un torrent.
    pub fn resolve_save_path(&self, category: &str, explicit: &str) -> String {
        let explicit = explicit.trim();
        if !explicit.is_empty() {
            return absolutize(explicit);
        }
        let category = category.trim();
        if !category.is_empty() {
            if let Some(cat) = self.categories.get(category)
                && !cat.save_path.trim().is_empty()
            {
                return absolutize(&cat.save_path);
            }

            // Keep categories separated even when no explicit category path
            // exists. The sanitized component prevents category input from
            // escaping the default download directory.
            let category_dir = sanitize_component(category);
            return clean_path(&PathBuf::from(&self.default_save_path).join(category_dir))
                .to_string_lossy()
                .to_string();
        }
        absolutize(&self.default_save_path)
    }

    /// Dossier réellement utilisé pour une catégorie (sans chemin explicite) :
    /// son chemin configuré, ou `default_save_path/<catégorie>` s'il est vide.
    /// Même règle que [`Config::resolve_save_path`].
    pub fn category_save_path(&self, name: &str) -> String {
        self.resolve_save_path(name, "")
    }

    /// Racines où l'application a le droit d'écrire : dossier par défaut,
    /// dossiers des catégories configurées et `extra` (`AD_ALLOWED_ROOTS`).
    pub fn allowed_roots_with(&self, extra: &[PathBuf]) -> Vec<PathBuf> {
        let mut roots = vec![PathBuf::from(absolutize(&self.default_save_path))];
        roots.extend(
            self.categories
                .values()
                .filter(|c| !c.save_path.trim().is_empty())
                .map(|c| PathBuf::from(absolutize(&c.save_path))),
        );
        roots.extend(extra.iter().cloned());
        roots
    }

    /// `allowed_roots_with` complété par la variable `AD_ALLOWED_ROOTS`.
    pub fn allowed_roots(&self) -> Vec<PathBuf> {
        self.allowed_roots_with(&env_allowed_roots())
    }

    /// Le dossier `path` est-il une destination d'écriture autorisée ?
    pub fn is_save_path_allowed(&self, path: &str) -> bool {
        path_within_roots(Path::new(path), &self.allowed_roots())
    }

    /// Comme `resolve_save_path`, mais refuse un dossier situé hors des racines
    /// autorisées (voir `allowed_roots`).
    pub fn checked_save_path(&self, category: &str, explicit: &str) -> Result<String, String> {
        let resolved = self.resolve_save_path(category, explicit);
        if self.is_save_path_allowed(&resolved) {
            Ok(resolved)
        } else {
            Err(save_path_refused_message(&resolved))
        }
    }

    pub fn verify_web_password(&self, password: &str) -> bool {
        if !self.web_password_hash.is_empty() {
            verify_password_hash(&self.web_password_hash, password)
        } else if !self.web_password.is_empty() {
            constant_time_eq(&self.web_password, password)
        } else {
            false
        }
    }

    pub fn set_web_password(&mut self, password: &str) -> Result<(), String> {
        let hash = hash_password(password)?;
        self.web_password_hash = hash;
        self.web_password.clear();
        Ok(())
    }

    pub fn has_web_password(&self) -> bool {
        !self.web_password_hash.is_empty() || !self.web_password.is_empty()
    }
}

/// Message d'erreur d'un dossier de destination hors des racines autorisées.
pub fn save_path_refused_message(path: &str) -> String {
    format!(
        "Dossier de destination refusé : {path} est hors des dossiers autorisés (dossier par défaut, dossiers des catégories ou {ALLOWED_ROOTS_ENV})"
    )
}

/// Longueur maximale (en octets) d'un composant de chemin assaini : la plupart
/// des systèmes de fichiers limitent un nom à 255 octets.
const MAX_COMPONENT_BYTES: usize = 240;

/// Noms réservés par Windows (insensibles à la casse, avec ou sans extension) :
/// un partage SMB/NTFS refuserait de créer ces fichiers.
const WINDOWS_RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Tronque `s` à au plus `max` octets sans couper un caractère multi-octets.
pub fn truncate_on_char_boundary(s: &mut String, max: usize) {
    if s.len() <= max {
        return;
    }
    let mut cut = max;
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    s.truncate(cut);
}

/// Raccourcit un nom trop long en conservant son extension (si elle est courte),
/// toujours sur une frontière de caractère.
fn shorten_component(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    if let Some((stem, ext)) = s.rsplit_once('.')
        && !stem.is_empty()
        && !ext.is_empty()
        && ext.len() <= 16
        && ext.chars().all(|c| c.is_alphanumeric())
    {
        let mut stem = stem.to_string();
        truncate_on_char_boundary(&mut stem, max - ext.len() - 1);
        return format!("{stem}.{ext}");
    }
    let mut out = s.to_string();
    truncate_on_char_boundary(&mut out, max);
    out
}

/// Assainit un composant de chemin issu d'un torrent (anti-traversée de répertoire).
///
/// En plus des séparateurs et caractères interdits, le résultat ne se termine
/// jamais par un point ou une espace (refusés par Windows/SMB), n'est jamais un
/// nom réservé Windows (`CON`, `NUL`, `COM1`…) et ne dépasse pas 240 octets
/// (coupure sur une frontière de caractère UTF-8, extension conservée).
pub fn sanitize_component(input: &str) -> String {
    let s: String = input
        .chars()
        .map(|c| match c {
            '/' | '\\' | '\0' | '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let mut s = s.trim().to_string();
    if s.is_empty() || s.chars().all(|c| c == '.') {
        return "_".to_string();
    }
    s = shorten_component(&s, MAX_COMPONENT_BYTES);
    // Point ou espace final : supprimés (après troncature, qui peut en exposer).
    let trimmed = s.trim_end_matches(['.', ' ']);
    s = if trimmed.is_empty() {
        "_".to_string()
    } else {
        trimmed.to_string()
    };
    let stem = s.split('.').next().unwrap_or("").trim_end();
    if WINDOWS_RESERVED
        .iter()
        .any(|reserved| reserved.eq_ignore_ascii_case(stem))
    {
        s.insert(0, '_');
    }
    s
}

/// Normalise une liste d'extensions (minuscules, sans point).
pub fn normalize_extensions(exts: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for e in exts {
        for part in e.split(',') {
            let p = part.trim().trim_start_matches('.').to_lowercase();
            if !p.is_empty() && !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// Normalise une chaîne de tags "a, b,c" -> "a, b, c".
pub fn normalize_tags(tags: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for part in tags.split(',') {
        let p = part.trim();
        if !p.is_empty() && !out.iter().any(|x| x == p) {
            out.push(p.to_string());
        }
    }
    out.join(", ")
}

#[cfg(test)]
mod tests;
