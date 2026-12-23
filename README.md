# AllDebrid Downloader

[![CI](https://github.com/julienfroidefond/alldebrid-downloader/actions/workflows/ci.yml/badge.svg)](https://github.com/julienfroidefond/alldebrid-downloader/actions/workflows/ci.yml)
[![Security scan](https://github.com/julienfroidefond/alldebrid-downloader/actions/workflows/security.yml/badge.svg)](https://github.com/julienfroidefond/alldebrid-downloader/actions/workflows/security.yml)

Client de téléchargement de torrents **via AllDebrid**, écrit en Rust, qui expose une **API Web qBittorrent v2** pour être utilisé comme client de téléchargement par **Sonarr, Radarr, Lidarr** (et tout autre outil compatible qBittorrent).

Un seul binaire embarque le serveur HTTP, le moteur de téléchargement, la persistance et l'interface web.

---

## Fonctionnalités

- **Compatible API qBittorrent v2** : `auth/login`, `app/version`, `app/webapiVersion`, `app/preferences`, `app/setPreferences`, `torrents/info`, `torrents/add` (magnets, infohash, fichiers `.torrent`, URLs), `torrents/delete`, `torrents/pause`, `torrents/resume`, `torrents/files`, `torrents/properties`, `torrents/trackers`, `torrents/categories` (+ création / édition / suppression), `transfer/info`, `sync/maindata`.
- **AllDebrid** : envoi des magnets (`/magnet/upload`) et fichiers `.torrent` (`/magnet/upload/file`), suivi via `/v4.1/magnet/status`, récupération de l'arborescence (`/magnet/files`), déverrouillage des liens (`/link/unlock`, y compris liens retardés), suppression et relance des magnets.
- **Disponibilité des torrents** :
  - `Disponible` : le torrent est prêt côté AllDebrid (cache/cloud).
  - `Préparation AllDebrid` : AllDebrid télécharge le torrent sur ses serveurs (progression et nombre de pairs affichés).
  - `Indisponible` : aucun pair / non téléchargé dans le délai / introuvable (expiré ou supprimé) — avec message explicite et bouton **Réessayer**.
  - **Relance automatique** optionnelle des torrents indisponibles à intervalle configurable.
- **Téléchargement** : téléchargement direct des liens déverrouillés vers le disque, reprise après pause/redémarrage via requêtes HTTP `Range` (fichiers `.part`), plusieurs fichiers en parallèle par torrent, limite de torrents simultanés avec file d'attente, calcul de vitesse et d'ETA.
- **Filtres de fichiers** : liste d'extensions autorisées (ex. `mkv, mp4, srt`), exclusion des fichiers « sample », avec repli sur tous les fichiers si aucun ne correspond.
- **Catégories** : nom → dossier de destination, créables depuis l'interface ou l'API qBittorrent (`tv`, `movies`, …).
- **Réglages** : jeton API AllDebrid ou **connexion par code PIN**, dossier par défaut, concurrence, intervalle de suivi AllDebrid, filtres, pause par défaut, relance auto, port/écoute, identifiants web.
- **Interface web** (embarquée, aucune ressource externe) :
  - **Téléchargements** : débit en direct avec courbe des 15 dernières minutes, fin estimée de la file, répartition par étape (chez AllDebrid → vers le disque → terminé), espace disque avec projection de la file ; liste triable sur plusieurs critères ordonnés (priorité, nom, taille, date, progression, vitesse, ETA, catégorie, seeders) avec barre de progression en deux temps (préparation AllDebrid puis transfert local), ETA, fichiers, relance groupée des erreurs, nettoyage des terminés.
  - **Ajout rapide** : collez un magnet n'importe où sur la page, déposez des `.torrent` sur la fenêtre, ou `N` pour ouvrir le formulaire (plusieurs liens et fichiers à la fois, catégories en un clic).
  - **Statistiques** : volume récupéré et nombre de téléchargements terminés (avec comparaison à la période précédente), délai médian, débit moyen et pointe, temps passé par étape, répartition par catégorie, rythme par jour/heure, file d'attente dans le temps, derniers terminés. L'historique des téléchargements terminés est conservé même après suppression des torrents.
  - **Réglages** : liaison AllDebrid par code PIN, test de connexion, état premium, éditeur de catégories, extensions, valeurs à saisir dans Sonarr/Radarr à copier en un clic, barre d'enregistrement des modifications.
  - **Journal** : suivi en direct, filtres par niveau, recherche, regroupement par jour.
  - Raccourcis : `1`–`4` pour naviguer, `/` pour rechercher, `N` pour ajouter. Responsive (barre de navigation en bas sur mobile), animations respectant `prefers-reduced-motion`.
- **Journal d'activité** : 500 derniers événements consultables dans l'interface.

---

## Démarrage rapide

Prérequis : Rust ≥ 1.89 (édition 2024, testé avec Rust 1.100).

```bash
cp .env.example .env
# Éditer .env : AD_ADMIN_USERNAME et AD_ADMIN_PASSWORD (secret long et aléatoire)
cargo build --release
./target/release/alldebrid-downloader
```

Ou directement :

```bash
cargo run --release
```

### Identifiants administrateur obligatoires

Il n'y a **aucun compte par défaut** et aucun mot de passe n'est généré. Le fichier `.env` à la racine (chargé automatiquement, ignoré par git et par l'image Docker) doit fournir les identifiants :

```dotenv
AD_ADMIN_USERNAME=admin
AD_ADMIN_PASSWORD=un-secret-long-et-aleatoire
# ou, en production / Docker secret :
# AD_ADMIN_PASSWORD_FILE=/run/secrets/alldebrid_admin_password
```

- `AD_ADMIN_USERNAME` et `AD_ADMIN_PASSWORD` (ou `AD_ADMIN_PASSWORD_FILE`, prioritaire) sont obligatoires à chaque démarrage.
- Si l'un de ces paramètres manque, l'application s'arrête avec une erreur qui indique les variables à définir. La configuration persistée ne sert jamais de compte de secours.
- Le mot de passe est haché en Argon2id et stocké dans `data/data.sqlite` (jamais en clair).
- Ces variables sont la source de vérité : modifiez `.env` puis redémarrez pour changer les identifiants. Si elles diffèrent des identifiants enregistrés, **toutes les sessions ouvertes sont révoquées** au démarrage.
- Les identifiants fournis par l'environnement sont **verrouillés** : ils ne sont modifiables ni dans **Réglages** (champs grisés, refus HTTP 409), ni via `setPreferences` de l'API qBittorrent (champ `web_ui_username` ignoré et journalisé).

Par défaut :

- Interface web & API : **http://localhost:3000**
- Dossier de données : `./data` (`data.sqlite`, avec export JSON de compatibilité pendant la migration)
- Dossier de téléchargement par défaut : `./downloads`
- Écoute locale par défaut (`127.0.0.1`) : pour un accès depuis le réseau ou un autre conteneur, mettez `listen_addr` à `0.0.0.0` dans les réglages ou définissez `AD_LISTEN_ADDR=0.0.0.0` (déjà fait dans l'image Docker).

Au premier lancement, ouvrez l'interface, allez dans **Réglages → Compte AllDebrid**, collez votre jeton API (disponible sur [alldebrid.com/apikeys](https://alldebrid.com/apikeys)) ou utilisez **Code PIN**, puis testez la connexion.

> Un compte AllDebrid **premium** est nécessaire pour l'upload de magnets/torrents. AllDebrid limite le nombre de magnets actifs (30) et l'API est limitée en débit ; l'application interroge les statuts de façon groupée. Au-delà de la limite, les nouveaux torrents sont acceptés, mis en pause localement puis envoyés automatiquement dès qu'un créneau se libère.

### Variable d'environnement

| Variable | Défaut | Description |
|---|---|---|
| `AD_DATA_DIR` | `./data` | Dossier contenant `data.sqlite` et les exports JSON de compatibilité. |
| `AD_ADMIN_USERNAME` | *(obligatoire)* | Identifiant administrateur. L'application refuse de démarrer s'il est absent. |
| `AD_ADMIN_PASSWORD` | *(obligatoire si aucun fichier)* | Mot de passe administrateur. L'application refuse de démarrer si lui et `AD_ADMIN_PASSWORD_FILE` sont absents. |
| `AD_ADMIN_PASSWORD_FILE` | *(aucun)* | Chemin d'un fichier contenant le mot de passe (Docker secret). Prioritaire sur `AD_ADMIN_PASSWORD`. |
| `AD_API_BASE` | `https://api.alldebrid.com` | URL de base de l'API AllDebrid (utile pour un proxy ou des tests). |
| `AD_LISTEN_ADDR` | valeur de `listen_addr` | Surcharge l'adresse d'écoute (adresse IP ; jamais écrite dans la configuration persistée, même après une sauvegarde des réglages). Défaut du fichier : `127.0.0.1`. L'image Docker positionne `0.0.0.0`. Une valeur invalide est ignorée avec un avertissement. |
| `AD_LISTEN_PORT` | valeur de `listen_port` | Surcharge le port d'écoute (jamais persistée). Défaut : `3000`. |
| `AD_TRUSTED_PROXIES` | *(aucun)* | Adresses IP ou réseaux CIDR des reverse proxys de confiance, séparés par des virgules (ex. `172.18.0.0/16,10.0.0.5`). Si la connexion vient de l'un d'eux, l'IP du client est lue dans `X-Forwarded-For` (premier saut non fiable en partant de la droite) pour la limitation des tentatives et les journaux ; sinon l'IP de la connexion est utilisée et `X-Forwarded-For` est ignoré. |
| `AD_COOKIE_SECURE` | `auto` | Attribut `Secure` du cookie de session : `auto` (si `X-Forwarded-Proto: https`), `always` ou `never`. |

---

## Branchement dans Sonarr / Radarr / Lidarr

1. Dans l'application : **Réglages → Catégories**, ajoutez par exemple `tv` → `/downloads/tv` pour Sonarr, `movies` → `/downloads/movies` pour Radarr. Le nom de la catégorie doit être **identique** à celui configuré dans Sonarr/Radarr. Si aucun dossier n'est renseigné, l'application utilise automatiquement un sous-dossier du dossier par défaut (`/downloads/tv`, `/downloads/movies`, etc.).
2. Dans Sonarr/Radarr : **Settings → Download Clients → Add → qBittorrent**.
   - Host : adresse du serveur (ex. `localhost` ou nom du conteneur)
   - Port : `3000` (ou votre port configuré)
   - Username / Password : ceux de l'application
   - Category : `tv` / `movies`
3. Testez : l'API répond `v4.6.7` / Web API `2.9.3`.

Comportement côté qBittorrent :

- Un torrent est ajouté avec l'état `downloading`/`queuedDL` (préparation AllDebrid puis téléchargement local), `pausedDL` en pause, `uploading` avec `progress = 1` une fois terminé, et `error` si indisponible ou en erreur.
- `Content path` suit les conventions qBittorrent : fichier unique à la racine du dossier de destination, dossier commun pour une arborescence, sinon sous-dossier au nom du torrent.
- La suppression avec `deleteFiles=true` supprime les fichiers téléchargés (et les `.part`) et retire le magnet du compte AllDebrid.
- Il n'y a **pas de partage (seeding)** : AllDebrid fournit les fichiers, le téléchargement local est à sens unique.

---

## Fonctionnement interne

1. **Ajout** : le magnet (ou fichier `.torrent`) est envoyé à AllDebrid. La réponse indique si le torrent est déjà disponible (`ready`) ou en préparation, avec un `id` AllDebrid.
2. **Suivi** : un gestionnaire en tâche de fond interroge périodiquement `/v4.1/magnet/status`. Les codes d'erreur AllDebrid sont traduits :
   - `0..3` : en préparation (file, téléchargement, compression, upload) ;
   - `4` : prêt ;
   - `7`, `11`, `14`, `15` : disponible nulle part / aucun pair / supprimé / tracker injoignable → **Indisponible** ;
   - `5`, `6`, `8`, `9`, `10`, `12`, `13` : autre erreur AllDebrid.
3. **Fichiers** : une fois prêt, `/magnet/files` donne l'arborescence et les liens de fichiers ; les filtres d'extensions / sample sont appliqués, et les chemins sont déterminés.
4. **Téléchargement** : chaque fichier est déverrouillé via `/link/unlock` (avec gestion des IDs retardés et nouvelles tentatives sur erreurs temporaires), puis téléchargé en streaming vers `<destination>.part`, repris avec `Range` s'il existe déjà, et renommé à la fin. Les liens sont redéverrouillés à chaque reprise.
5. **Persistance** : la configuration, les torrents et l'historique statistique sont stockés dans `data/data.sqlite`. Les anciens `config.json` / `torrents.json` sont importés automatiquement et restent temporairement exportés pour compatibilité. Au redémarrage, les téléchargements en cours repassent en file et reprennent là où ils en étaient.

---

## Docker

L'image est construite et publiée sur Docker Hub par GitHub Actions (`deploy.yml`) :
`julienfroidefond32/alldebrid-downloader:latest` (et `:version` à chaque release).

```bash
cp .env.example .env
# Éditer .env : AD_ADMIN_USERNAME et AD_ADMIN_PASSWORD
docker pull julienfroidefond32/alldebrid-downloader:latest
docker run -d \
  --name alldebrid-downloader \
  --env-file .env \
  -p 3000:3000 \
  -v ./data:/data \
  -v /chemin/vers/downloads:/downloads \
  -e AD_DATA_DIR=/data \
  julienfroidefond32/alldebrid-downloader:latest
```

Ou en local :

```bash
docker build -t alldebrid-downloader .
docker run -d \
  --name alldebrid-downloader \
  --env-file .env \
  -p 3000:3000 \
  -v ./data:/data \
  -v /chemin/vers/downloads:/downloads \
  -e AD_DATA_DIR=/data \
  alldebrid-downloader
```

Le montage explicite de `./data:/data` est indispensable : il conserve la base
`data.sqlite` quand le conteneur est recréé. Le Dockerfile ne déclare pas de
volume anonyme afin d'éviter qu'un nouveau volume vide soit créé lors d'un
nouveau `docker run`.

Avec un Docker secret (recommandé en production) :

```bash
printf '%s' 'un-secret-long-et-aleatoire' > ./admin_password.txt
docker run -d \
  --name alldebrid-downloader \
  -e AD_ADMIN_USERNAME=admin \
  -e AD_ADMIN_PASSWORD_FILE=/run/secrets/admin_password \
  --mount type=bind,source="$(pwd)/admin_password.txt",target=/run/secrets/admin_password,readonly \
  -p 3000:3000 \
  -v ./data:/data \
  -v /chemin/vers/downloads:/downloads \
  julienfroidefond32/alldebrid-downloader:latest
```

Exemple `docker-compose.yml` :

```yaml
services:
  alldebrid-downloader:
    image: julienfroidefond32/alldebrid-downloader:latest
    # ou build: .
    env_file:
      - .env
    ports:
      - "3000:3000"
    volumes:
      - ./data:/data
      - /chemin/vers/downloads:/downloads
    environment:
      AD_DATA_DIR: /data
    restart: unless-stopped
```

Un volume nommé convient aussi si les données ne doivent pas être stockées dans
le répertoire du projet :

```yaml
services:
  alldebrid-downloader:
    image: julienfroidefond32/alldebrid-downloader:latest
    volumes:
      - alldebrid-data:/data
      - /chemin/vers/downloads:/downloads
    environment:
      AD_DATA_DIR: /data

volumes:
  alldebrid-data:
```

Ne pas utiliser `docker compose down -v` avec cette configuration : l'option
supprime le volume nommé et donc la base.

`.env` n'est jamais copié dans l'image (`.dockerignore`) ni commité (`.gitignore`). Ne mettez jamais le mot de passe dans un `ARG`/`ENV` du `Dockerfile`.

L'image s'exécute avec un **utilisateur non-root** (UID/GID `1000`). Les dossiers montés sur `/data` et `/downloads` doivent lui être accessibles en écriture ; pour une installation existante (fichiers créés par root), exécutez une fois sur l'hôte :

```bash
sudo chown -R 1000:1000 ./data /chemin/vers/downloads
```

`docker stop` déclenche un arrêt propre (SIGTERM intercepté, état des torrents écrit sur disque).

Pensez à configurer le dossier de téléchargement par défaut sur `/downloads` (ou les catégories vers `/downloads/tv`, `/downloads/movies`) pour que Sonarr/Radarr voient les mêmes chemins que le conteneur. L'image définit `AD_LISTEN_ADDR=0.0.0.0` pour que le port publié soit accessible (le fichier de config par défaut, hors Docker, écoute sur `127.0.0.1`).

---

## Configuration (`data/data.sqlite`)

Tous les réglages sont modifiables depuis l'interface. Le fichier est écrit avec des permissions restreintes (`600` sur Unix). Principaux champs :

| Champ | Description |
|---|---|
| `listen_addr`, `listen_port` | Adresse IP/port d'écoute (redémarrage requis après modification). Défaut : `127.0.0.1:3000`. Une adresse qui n'est pas une IP est refusée ; une valeur persistée invalide est remplacée au démarrage par `127.0.0.1` avec un avertissement. |
| `web_username`, `web_password_hash` | Identifiants de l'interface et de l'API qBittorrent. Le mot de passe est stocké sous forme de hash Argon2id (jamais en clair). |
| `alldebrid_token` | Jeton API AllDebrid (en clair dans le fichier, protégé par permissions `600`). |
| `default_save_path` | Dossier de destination par défaut. |
| `categories` | `{ "nom": { "save_path": "..." } }`. |
| `max_concurrent_downloads` | Torrents téléchargés simultanément (1–20). |
| `download_parallelism` | Fichiers téléchargés en parallèle par torrent (1–8). |
| `ad_poll_interval_secs` | Intervalle de suivi AllDebrid (1–60 s). |
| `allowed_extensions` | Extensions autorisées sans point (vide = tout). |
| `exclude_samples` | Ignore les fichiers contenant `sample`. |
| `add_paused_default` | Ajoute les nouveaux torrents en pause. |
| `auto_retry_unavailable`, `auto_retry_interval_secs` | Relance automatique des torrents indisponibles. |

---

## Sécurité

- **Identifiants obligatoires** : aucun compte par défaut et aucun mot de passe généré. `AD_ADMIN_USERNAME` et `AD_ADMIN_PASSWORD` (ou `AD_ADMIN_PASSWORD_FILE`) doivent être fournis au démarrage ; sinon l'application s'arrête explicitement.
- **Écoute locale par défaut** : le serveur écoute sur `127.0.0.1:3000` et n'est donc pas exposé au réseau sans action explicite (`listen_addr` dans les réglages ou `AD_LISTEN_ADDR=0.0.0.0`). L'image Docker utilise `0.0.0.0` pour que le port publié fonctionne ; ne publiez ce port que sur un réseau de confiance ou derrière un reverse proxy.
- **Mots de passe** : hachage **Argon2id** (vérifications exécutées hors des workers async, 3 au plus en parallèle), comparaison à temps constant, migration automatique et effacement des anciens mots de passe en clair au chargement. Un nouveau mot de passe défini dans l'interface doit faire au moins 8 caractères et exige le mot de passe actuel. Changer l'identifiant ou le mot de passe révoque toutes les autres sessions. Le secret `.env` est appliqué à chaque démarrage et n'est jamais écrit en clair dans SQLite ; protégez `.env` (`chmod 600`) et ne le commitez pas.
- **Sessions** : cookie `SID` aléatoire (256 bits), `HttpOnly`, `SameSite=Lax` (y compris à la déconnexion), `Secure` selon `AD_COOKIE_SECURE`. Seule l'empreinte SHA-256 du jeton est stockée en base. Une session expire après 30 jours (absolu) ou 7 jours sans activité ; les sessions expirées sont purgées toutes les heures. HSTS (`Strict-Transport-Security`) est envoyé lorsque la requête arrive en HTTPS (`X-Forwarded-Proto: https`). L'API accepte aussi HTTP Basic, soumis à la même limitation que la connexion.
- **Anti-bruteforce** : par couple IP + identifiant (IP réelle derrière un proxy listé dans `AD_TRUSTED_PROXIES`), sur `/api/v2/auth/login` comme sur l'authentification HTTP Basic (y compris `/api/ui/me`). Après 5 échecs en 10 min, verrouillage de 60 s ; ensuite chaque nouvel échec reverrouille pour une durée doublée (120 s, 240 s… plafonné à 1 h). Seuls une connexion réussie ou 24 h sans échec réinitialisent le compteur. Les échecs sont journalisés de façon échantillonnée (1 par minute et par clé, 20 par minute au total).
- **CSRF** : les requêtes mutantes (`POST`/`PUT`/`PATCH`/`DELETE`) avec un en-tête `Origin`, `Referer` ou `Sec-Fetch-Site` non même-origine sont refusées (les clients sans navigateur comme Sonarr/Radarr ne sont pas impactés).
- **En-têtes HTTP** : `Content-Security-Policy` strict, `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, `Permissions-Policy`, `Cross-Origin-Opener-Policy`, et `Cache-Control: no-store` sur l'API.
- **SSRF** : le téléchargement de `.torrent` par URL n'accepte que `http(s)`, refuse les identifiants dans l'URL, les adresses privées/loopback/lien-local/CGNAT/multicast/IPv6 locales, site-local (`fec0::/10`) et de transition (6to4 `2002::/16`, Teredo `2001::/32`) (résolution DNS épinglée pour éviter le rebinding, variables `HTTP(S)_PROXY` ignorées), limite les redirections à 3 et la taille à 16 Mio.
- **Chemins de fichiers** : noms de fichiers et dossiers assainis, rejet de toute traversée (`..`, chemins absolus) à l'écriture comme à la suppression ; les suppressions sont confinées au dossier de destination du torrent.
- **Corps des requêtes** : limite par défaut (2 Mio) et 16 Mio pour l'ajout de `.torrent`.
- **Fichiers sensibles** : `data/data.sqlite` en permission `600`, dossier de données en `700` sur Unix. Le jeton AllDebrid reste en clair dans SQLite (comme dans la plupart des clients auto-hébergés) : protégez le dossier de données.
- **Journaux** : les caractères de contrôle sont neutralisés et les messages tronqués (pas d'injection ANSI/HTML).
- **Interface** : toutes les données venant d'AllDebrid ou des torrents sont échappées HTML côté client.
- Pour une exposition sur Internet, placez l'application derrière un reverse proxy HTTPS (Caddy, Traefik, Nginx…).

---

## Développement

```bash
npm ci --prefix frontend
npm run check --prefix frontend
npm run build --prefix frontend
cargo check
cargo test
```

Le frontend est une application React + TypeScript construite avec Vite. Le build frontend doit
être exécuté avant `cargo check` ou `cargo run` : Rust embarque `frontend/dist/index.html` et
`frontend/dist/react-app.js` dans le binaire. Le Dockerfile et la CI effectuent automatiquement
ces étapes.

### Tests

La suite compte **109 tests** (unitaires et d'intégration) sans aucun accès réseau réel : un serveur AllDebrid simulé (axum) et le routeur complet de l'application sont utilisés via `tower::ServiceExt::oneshot`.

Couverture mesurée avec `llvm-cov` sur `cargo test` : **~93,4 % des lignes** au global (~95,4 % hors `main.rs`, qui ne contient que le câblage de démarrage). Les modules couverts :

| Module | Couverture lignes |
|---|---|
| `model.rs`, `web.rs` | 100 % |
| `auth.rs`, `qbittorrent.rs` | ~97,9–98,4 % |
| `config.rs`, `api.rs` | ~97,5–97,7 % |
| `state.rs` | ~96,9 % |
| `ops.rs` | ~95,6 % |
| `manager.rs` | ~93,2 % |
| `downloader.rs` | ~90,8 % |
| `alldebrid.rs` | ~87,0 % |

Ce qui est testé notamment : parsing des magnets (hex/base32), planification des chemins, filtres de fichiers, CRUD catégories, toutes les routes qBittorrent (auth, préférences, ajout multipart magnets/.torrent, info/filtres/tri/pagination, pause/reprise, suppression, fichiers/propriétés/trackers, transfert/sync), réglages et PIN, tableau de bord, téléchargements réels contre le serveur simulé (fichier unique, multi-fichiers, reprise `Range`, `.part`, flux tronqué, erreurs HTTP/déverrouillage, annulation), suivi AllDebrid (codes de statut, indisponibilité, repli sur statut individuel, relance auto), persistance/rechargement de l'état et **sécurité** (hachage Argon2id + migration, anti-bruteforce, révocation de sessions, CSRF, en-têtes de sécurité, SSRF et classification IP, traversée de chemins, permissions `600`, neutralisation des journaux).

Structure :

| Fichier | Rôle |
|---|---|
| `src/main.rs` | Démarrage, routes axum, arrêt propre. |
| `src/config.rs` | Configuration, chargement/sauvegarde, assainissement des chemins. |
| `src/model.rs` | Modèles `Torrent`, `TorrentFile`, états et disponibilité. |
| `src/alldebrid.rs` | Client API AllDebrid v4/v4.1 (magnets, fichiers, unlock, PIN, user). |
| `src/ops.rs` | Ajout, suppression, pause/reprise, relance, parsing magnet, sélection de fichiers. |
| `src/manager.rs` | Boucle de fond : suivi AllDebrid, file d'attente, vitesses, relance auto. |
| `src/downloader.rs` | Téléchargement HTTP avec reprise `Range`, parallélisme, annulation. |
| `src/qbittorrent.rs` | Compatibilité API Web qBittorrent v2. |
| `src/api.rs` | API JSON de l'interface web. |
| `src/auth.rs` | Sessions et authentification (cookie / Basic). |
| `src/state.rs` | État partagé, persistance, journaux, sessions. |
| `src/web.rs` + `assets/` | Interface web embarquée dans le binaire. |

---

## Limites connues

- Pas de seeding ni de ratio : AllDebrid n'expose pas le torrent sur le réseau pair-à-pair local.
- Pas de sélection manuelle des fichiers depuis l'interface (filtrage par extensions / sample uniquement).
- Un seul compte AllDebrid et un seul utilisateur web.
- Les magnets actifs côté AllDebrid peuvent expirer ou être supprimés : l'application les signale comme introuvables/indisponibles et permet de réessayer.
- En cas de vérification email demandée par AllDebrid (`AUTH_BLOCKED`), l'erreur est affichée dans les réglages/journaux ; il faut valider la connexion depuis le site AllDebrid avant de retester.
