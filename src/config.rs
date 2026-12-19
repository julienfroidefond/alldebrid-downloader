use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct CategoryConfig {
    pub save_path: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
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

/// Mot de passe aléatoire de 24 caractères hexadécimaux (96 bits d'entropie).
pub fn generate_random_password() -> String {
    let raw = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    raw.chars().take(24).collect()
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdminBootstrap {
    pub changed: bool,
    pub generated_password: Option<String>,
    pub used_env: bool,
    pub rotated_insecure_default: bool,
}

/// Initialise les identifiants administrateur au démarrage.
///
/// - `AD_ADMIN_USERNAME` / `AD_ADMIN_PASSWORD` / `AD_ADMIN_PASSWORD_FILE` sont
///   la source de vérité à chaque démarrage : s'ils sont fournis, ils sont
///   appliqués (et le hash du mot de passe mis à jour s'il diffère).
/// - Sans mot de passe d'environnement : si aucun mot de passe n'existe, ou si
///   la config contient encore l'ancien `adminadmin`, un mot de passe aléatoire
///   est généré (retourné une seule fois) ; sinon le mot de passe personnalisé
///   de la configuration (défini via l'interface) est conservé.
pub fn bootstrap_admin_credentials(
    config: &mut Config,
    username_env: Option<&str>,
    password_env: Option<&str>,
    password_file_env: Option<&str>,
) -> Result<AdminBootstrap, String> {
    let mut env_username = username_env
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if env_username.is_none() && config.web_username.trim().is_empty() {
        env_username = Some("admin".to_string());
    }
    let mut env_password = password_env.filter(|s| !s.is_empty()).map(str::to_string);
    if let Some(path) = password_file_env.map(str::trim).filter(|s| !s.is_empty()) {
        let content = fs::read_to_string(path)
            .map_err(|e| format!("Lecture de AD_ADMIN_PASSWORD_FILE ({path}) impossible : {e}"))?;
        let pw = content.trim_end_matches(['\r', '\n']).to_string();
        if pw.is_empty() {
            return Err(format!("AD_ADMIN_PASSWORD_FILE ({path}) est vide"));
        }
        env_password = Some(pw);
    }

    let had_password = config.has_web_password();
    let insecure_default = had_password && config.verify_web_password("adminadmin");
    let mut changed = false;
    let mut used_env = false;

    if let Some(username) = env_username
        && config.web_username != username
    {
        config.web_username = username;
        changed = true;
        used_env = true;
    }

    if let Some(pw) = env_password {
        if !config.verify_web_password(&pw) {
            config
                .set_web_password(&pw)
                .map_err(|e| format!("Hachage du mot de passe impossible : {e}"))?;
            changed = true;
            used_env = true;
        }
        return Ok(AdminBootstrap {
            changed,
            generated_password: None,
            used_env,
            rotated_insecure_default: insecure_default,
        });
    }

    if changed {
        return Ok(AdminBootstrap {
            changed,
            generated_password: None,
            used_env,
            rotated_insecure_default: insecure_default,
        });
    }

    if !had_password || insecure_default {
        let generated = generate_random_password();
        config
            .set_web_password(&generated)
            .map_err(|e| format!("Hachage du mot de passe impossible : {e}"))?;
        return Ok(AdminBootstrap {
            changed: true,
            generated_password: Some(generated),
            used_env: false,
            rotated_insecure_default: insecure_default,
        });
    }
    Ok(AdminBootstrap::default())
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
            listen_port: 3000,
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

impl Config {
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
        if cfg.default_save_path.trim().is_empty() {
            cfg.default_save_path = default_download_dir().to_string_lossy().to_string();
        }
        cfg.default_save_path = absolutize(&cfg.default_save_path);
        for cat in cfg.categories.values_mut() {
            if !cat.save_path.trim().is_empty() {
                cat.save_path = absolutize(&cat.save_path);
            }
        }
        cfg.max_concurrent_downloads = cfg.max_concurrent_downloads.clamp(1, 20);
        cfg.download_parallelism = cfg.download_parallelism.clamp(1, 8);
        cfg.ad_poll_interval_secs = cfg.ad_poll_interval_secs.clamp(1, 60);
        if cfg.listen_port == 0 {
            cfg.listen_port = 3000;
        }
        cfg
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let data = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        fs::write(&tmp, data)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        }
        fs::rename(tmp, path)
    }

    /// Chemin d'enregistrement effectif pour un torrent.
    pub fn resolve_save_path(&self, category: &str, explicit: &str) -> String {
        let explicit = explicit.trim();
        if !explicit.is_empty() {
            return absolutize(explicit);
        }
        let category = category.trim();
        if !category.is_empty()
            && let Some(cat) = self.categories.get(category)
            && !cat.save_path.trim().is_empty()
        {
            return absolutize(&cat.save_path);
        }
        absolutize(&self.default_save_path)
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

/// Assainit un composant de chemin issu d'un torrent (anti-traversée de répertoire).
pub fn sanitize_component(input: &str) -> String {
    let mut s: String = input
        .chars()
        .map(|c| match c {
            '/' | '\\' | '\0' | '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    s = s.trim().to_string();
    if s.is_empty() || s.chars().all(|c| c == '.') {
        s = "_".to_string();
    }
    if s.len() > 240 {
        s.truncate(240);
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
mod tests {
    use super::*;

    #[test]
    fn sanitize_blocks_traversal_and_separators() {
        assert_eq!(sanitize_component(".."), "_");
        assert_eq!(sanitize_component("."), "_");
        assert_eq!(sanitize_component("a/b\\c"), "a_b_c");
        assert_eq!(sanitize_component("  name  "), "name");
        assert_eq!(sanitize_component("bad:name?"), "bad_name_");
    }

    #[test]
    fn normalizes_extensions_and_tags() {
        assert_eq!(
            normalize_extensions(&[
                ".MKV, mp4".to_string(),
                "mkv".to_string(),
                " srt ".to_string()
            ]),
            vec!["mkv", "mp4", "srt"]
        );
        assert_eq!(normalize_tags("sonarr, auto,sonarr, "), "sonarr, auto");
        assert_eq!(normalize_tags(""), "");
    }
}

#[cfg(test)]
mod config_more_tests {
    use super::*;
    use crate::test_support::TempDir;

    #[test]
    fn defaults_are_sane() {
        let cfg = Config::default();
        assert_eq!(cfg.listen_addr, "127.0.0.1");
        assert_eq!(cfg.listen_port, 3000);
        assert_eq!(cfg.web_username, "admin");
        assert!(cfg.web_password.is_empty());
        assert!(cfg.web_password_hash.is_empty());
        assert!(!cfg.verify_web_password("adminadmin"));
        assert!(!cfg.has_web_password());
        assert!(cfg.alldebrid_token.is_empty());
        assert!(!cfg.default_save_path.is_empty());
        assert_eq!(cfg.max_concurrent_downloads, 2);
        assert_eq!(cfg.download_parallelism, 2);
        assert_eq!(cfg.ad_poll_interval_secs, 3);
        assert!(cfg.allowed_extensions.is_empty());
        assert!(!cfg.exclude_samples);
        assert!(!cfg.add_paused_default);
        assert!(!cfg.auto_retry_unavailable);
        assert_eq!(cfg.auto_retry_interval_secs, 3600);
    }

    #[test]
    fn load_missing_or_invalid_file_returns_defaults() {
        let dir = TempDir::new();
        let missing = dir.child("missing.json");
        let cfg = Config::load(&missing);
        assert_eq!(cfg.listen_port, 3000);

        let invalid = dir.child("invalid.json");
        std::fs::write(&invalid, "{ not json").unwrap();
        let cfg = Config::load(&invalid);
        assert_eq!(cfg.listen_port, 3000);
        assert_eq!(cfg.web_username, "admin");
    }

    #[test]
    fn load_clamps_values_and_resolves_paths() {
        let dir = TempDir::new();
        let path = dir.child("config.json");
        let raw = serde_json::json!({
            "listen_addr": "127.0.0.1",
            "listen_port": 0,
            "default_save_path": "",
            "categories": {
                "tv": {"save_path": "relative/tv"},
                "empty": {"save_path": ""}
            },
            "max_concurrent_downloads": 999,
            "download_parallelism": 0,
            "ad_poll_interval_secs": 0,
            "auto_retry_interval_secs": 1
        });
        std::fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();
        let cfg = Config::load(&path);
        assert_eq!(cfg.listen_port, 3000);
        assert!(cfg.default_save_path.starts_with('/'));
        assert_eq!(cfg.max_concurrent_downloads, 20);
        assert_eq!(cfg.download_parallelism, 1);
        assert_eq!(cfg.ad_poll_interval_secs, 1);
        assert_eq!(cfg.auto_retry_interval_secs, 1);
        assert!(cfg.categories["tv"].save_path.starts_with('/'));
        assert!(cfg.categories["tv"].save_path.ends_with("relative/tv"));
        assert_eq!(cfg.categories["empty"].save_path, "");
    }

    #[test]
    fn save_and_load_roundtrip_with_restricted_permissions() {
        let dir = TempDir::new();
        let path = dir.child("sub/config.json");
        let mut cfg = Config::default();
        cfg.alldebrid_token = "secret".to_string();
        cfg.categories.insert(
            "movies".to_string(),
            CategoryConfig {
                save_path: "/downloads/movies".to_string(),
            },
        );
        cfg.allowed_extensions = vec!["mkv".to_string()];
        cfg.save(&path).unwrap();
        assert!(path.exists());
        assert!(!path.with_extension("json.tmp").exists());

        let loaded = Config::load(&path);
        assert_eq!(loaded.alldebrid_token, "secret");
        assert_eq!(loaded.categories["movies"].save_path, "/downloads/movies");
        assert_eq!(loaded.allowed_extensions, vec!["mkv"]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn resolve_save_path_precedence() {
        let mut cfg = Config::default();
        cfg.default_save_path = "/default".to_string();
        cfg.categories.insert(
            "tv".to_string(),
            CategoryConfig {
                save_path: "/series".to_string(),
            },
        );
        cfg.categories.insert(
            "empty".to_string(),
            CategoryConfig {
                save_path: "   ".to_string(),
            },
        );

        assert_eq!(cfg.resolve_save_path("tv", "/explicit"), "/explicit");
        assert_eq!(cfg.resolve_save_path("tv", "  "), "/series");
        assert_eq!(cfg.resolve_save_path("unknown", ""), "/default");
        assert_eq!(cfg.resolve_save_path("empty", ""), "/default");
        assert_eq!(cfg.resolve_save_path("", ""), "/default");
        // Un chemin explicite relatif est rendu absolu.
        let rel = cfg.resolve_save_path("", "relative/dir");
        assert!(rel.starts_with('/'));
        assert!(rel.ends_with("relative/dir"));
    }

    #[test]
    fn clean_path_and_absolutize_normalize_lexically() {
        assert_eq!(
            clean_path(Path::new("/a/b/../c/./d")),
            PathBuf::from("/a/c/d")
        );
        assert_eq!(clean_path(Path::new("/../../x")), PathBuf::from("/x"));
        let abs = absolutize("some/relative/../path");
        assert!(abs.starts_with('/'));
        assert!(abs.ends_with("some/path"));
        assert_eq!(absolutize("/absolute/path"), "/absolute/path");
    }

    #[test]
    fn password_is_hashed_and_legacy_plaintext_migrates() {
        let mut cfg = Config::default();
        cfg.set_web_password("s3cret!").unwrap();
        assert!(cfg.web_password.is_empty());
        assert!(cfg.web_password_hash.starts_with("$argon2"));
        assert!(!cfg.web_password_hash.contains("s3cret!"));
        assert!(cfg.verify_web_password("s3cret!"));
        assert!(!cfg.verify_web_password("adminadmin"));

        // Ancien fichier avec mot de passe en clair : haché au chargement.
        let dir = TempDir::new();
        let path = dir.child("legacy.json");
        let legacy = serde_json::json!({
            "web_username": "admin",
            "web_password": "legacy-pass"
        });
        std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let loaded = Config::load(&path);
        assert!(loaded.web_password.is_empty());
        assert!(loaded.web_password_hash.starts_with("$argon2"));
        assert!(loaded.verify_web_password("legacy-pass"));
        assert!(!loaded.verify_web_password("adminadmin"));

        // Le fichier sauvegardé ne contient jamais le mot de passe en clair.
        cfg.save(&dir.child("saved.json")).unwrap();
        let raw = std::fs::read_to_string(dir.child("saved.json")).unwrap();
        assert!(!raw.contains("web_password\""));
        assert!(!raw.contains("s3cret!"));
    }

    #[test]
    fn bootstrap_generates_random_password_when_none_configured() {
        let mut cfg = Config::default();
        let res = bootstrap_admin_credentials(&mut cfg, None, None, None).unwrap();
        assert!(res.changed);
        assert!(!res.rotated_insecure_default);
        assert!(!res.used_env);
        let pw = res.generated_password.unwrap();
        assert_eq!(pw.len(), 24);
        assert_ne!(pw, "adminadmin");
        assert!(cfg.verify_web_password(&pw));
        assert!(!cfg.verify_web_password("adminadmin"));
        assert!(cfg.has_web_password());

        // Deux générations donnent des mots de passe différents.
        let mut cfg2 = Config::default();
        let res2 = bootstrap_admin_credentials(&mut cfg2, None, None, None).unwrap();
        assert_ne!(res2.generated_password.as_deref(), Some(pw.as_str()));
    }

    #[test]
    fn bootstrap_uses_env_credentials_and_password_file() {
        let mut cfg = Config::default();
        let res =
            bootstrap_admin_credentials(&mut cfg, Some(" boss "), Some("s3cret!"), None).unwrap();
        assert!(res.changed && res.used_env);
        assert!(res.generated_password.is_none());
        assert_eq!(cfg.web_username, "boss");
        assert!(cfg.verify_web_password("s3cret!"));
        assert!(cfg.web_password.is_empty());

        // Le fichier a priorité sur AD_ADMIN_PASSWORD.
        let dir = TempDir::new();
        let file = dir.child("secret.txt");
        std::fs::write(&file, "file-secret\n").unwrap();
        let mut cfg = Config::default();
        let res = bootstrap_admin_credentials(
            &mut cfg,
            Some("ops"),
            Some("ignored"),
            Some(file.to_string_lossy().as_ref()),
        )
        .unwrap();
        assert!(res.used_env);
        assert!(cfg.verify_web_password("file-secret"));
        assert!(!cfg.verify_web_password("ignored"));

        let mut cfg = Config::default();
        let err = bootstrap_admin_credentials(
            &mut cfg,
            None,
            None,
            Some(dir.child("missing.txt").to_string_lossy().as_ref()),
        )
        .unwrap_err();
        assert!(err.contains("AD_ADMIN_PASSWORD_FILE"));

        let empty = dir.child("empty.txt");
        std::fs::write(&empty, "\n").unwrap();
        let mut cfg = Config::default();
        assert!(
            bootstrap_admin_credentials(
                &mut cfg,
                None,
                None,
                Some(empty.to_string_lossy().as_ref())
            )
            .is_err()
        );
    }

    #[test]
    fn bootstrap_rotates_legacy_default_and_preserves_custom_password() {
        // Ancien hash adminadmin : rotation automatique forcée.
        let mut legacy = Config::default();
        legacy.set_web_password("adminadmin").unwrap();
        let res = bootstrap_admin_credentials(&mut legacy, None, None, None).unwrap();
        assert!(res.changed);
        assert!(res.rotated_insecure_default);
        let pw = res.generated_password.unwrap();
        assert!(!legacy.verify_web_password("adminadmin"));
        assert!(legacy.verify_web_password(&pw));

        // Ancien hash adminadmin + secret d'environnement : le secret l'emporte.
        let mut legacy = Config::default();
        legacy.set_web_password("adminadmin").unwrap();
        let res = bootstrap_admin_credentials(&mut legacy, Some("root"), Some("env-secret"), None)
            .unwrap();
        assert!(res.changed && res.used_env && res.rotated_insecure_default);
        assert_eq!(legacy.web_username, "root");
        assert!(legacy.verify_web_password("env-secret"));
        assert!(!legacy.verify_web_password("adminadmin"));

        // Mot de passe personnalisé + nouvel env : l'environnement est la
        // source de vérité à chaque démarrage et met à jour la config.
        let mut custom = Config::default();
        custom.set_web_password("mon-mot-de-passe").unwrap();
        let res = bootstrap_admin_credentials(&mut custom, Some("newadmin"), Some("other"), None)
            .unwrap();
        assert!(res.changed && res.used_env);
        assert_eq!(custom.web_username, "newadmin");
        assert!(custom.verify_web_password("other"));
        assert!(!custom.verify_web_password("mon-mot-de-passe"));

        // Même environnement : aucun changement (pas de réécriture inutile).
        let res = bootstrap_admin_credentials(&mut custom, Some("newadmin"), Some("other"), None)
            .unwrap();
        assert_eq!(res, AdminBootstrap::default());

        // Sans variable d'environnement : le mot de passe personnalisé est conservé.
        let mut custom = Config::default();
        custom.set_web_password("mon-mot-de-passe").unwrap();
        let res = bootstrap_admin_credentials(&mut custom, None, None, None).unwrap();
        assert_eq!(res, AdminBootstrap::default());
        assert!(custom.verify_web_password("mon-mot-de-passe"));
    }

    #[test]
    fn constant_time_eq_and_empty_password_behaviour() {
        assert!(constant_time_eq("abc", "abc"));
        assert!(!constant_time_eq("abc", "abd"));
        assert!(!constant_time_eq("abc", "ab"));
        let mut cfg = Config::default();
        cfg.web_password_hash.clear();
        assert!(!cfg.has_web_password());
        assert!(!cfg.verify_web_password(""));
        cfg.web_password = "legacy".into();
        assert!(cfg.has_web_password());
        assert!(cfg.verify_web_password("legacy"));
        assert!(!cfg.verify_web_password("other"));
    }

    #[test]
    fn safe_join_rejects_traversal_and_absolute_paths() {
        let base = Path::new("/downloads/show");
        assert_eq!(
            safe_join(base, "Season 01/ep1.mkv"),
            Some(PathBuf::from("/downloads/show/Season 01/ep1.mkv"))
        );
        assert_eq!(
            safe_join(base, "./ep.mkv"),
            Some(PathBuf::from("/downloads/show/ep.mkv"))
        );
        assert_eq!(safe_join(base, "../outside.mkv"), None);
        assert_eq!(safe_join(base, "a/../../outside"), None);
        assert_eq!(safe_join(base, "/etc/passwd"), None);
        assert_eq!(safe_join(base, ""), None);
        assert_eq!(safe_join(base, "."), None);
    }
}
