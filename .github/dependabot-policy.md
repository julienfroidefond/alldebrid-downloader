# Politique de mises à jour (Dependabot)

Même politique que `stripstream-librarian` (`.github/dependabot.yml`) :

- **majeurs** : jamais groupés → une PR par paquet, à traiter manuellement ;
- **mineurs pré-1.0** (`0.x → 0.y`, Cargo) : **hors groupe** eux aussi → une PR
  individuelle par bump. Un `0.x → 0.y` casse l'API (Cargo traite le mineur d'une 0.x comme
  un majeur), il ne doit donc jamais être noyé dans un lot de patchs. La liste des
  dépendances directes concernées vit dans les `exclude-patterns` du groupe
  `rust-non-major` de `.github/dependabot.yml` : **ajouter toute nouvelle dépendance
  directe en `0.x`** (Cargo). Les patchs pré-1.0 restent dans un lot ;
- **autres non-majeurs** : groupés par écosystème (`rust-non-major`, `ci-non-major`,
  `docker-images`) ;
- **digests d'images** (`FROM image:tag@sha256:…`, tags non semver comme
  `rust:1-bookworm`) : Dependabot ne renseigne alors **aucun** `updateType`. Ces bumps
  sont éligibles à l'auto-merge **si le diff ne bouge que le digest** : uniquement des
  lignes `image@sha256:` et le même `repo:tag` des deux côtés. Un changement de tag
  reste manuel ;
- écosystèmes surveillés : `cargo`, `github-actions`, `docker` (Dockerfile racine).

Les Dependabot alerts et les security updates sont activés côté repo (PR de sécurité
automatiques).

## Auto-merge

`.github/workflows/dependabot-automerge.yml` merge automatiquement les PR Dependabot qui
respectent la politique ci-dessus : patchs et mineurs uniquement, **jamais** un
`0.x → 0.y` (cassant par convention Cargo, donc traité comme un majeur), et les bumps de
digest d'image quand le diff ne change que le digest. Un majeur reste ouvert pour revue
manuelle.

La décision vit dans `.github/scripts/dependabot-eligibility.jq`, testé par
`.github/scripts/dependabot-eligibility.test.sh` (job `Dependabot policy` de `ci.yml`) :
un filtre jq faux soit bloquerait tous les bumps, soit mergerait un cassant.

Prérequis, sans lesquels l'automatisation ne protège rien :

- le check `Rust (fmt · clippy · test)` est **requis** sur la branche protégée.
  `ci.yml` se déclenche donc sur *toutes* les PR, avec le filtre de chemins dans un job
  interne : un workflow non déclenché laisserait le check en « Expected » et bloquerait
  la PR, alors qu'un job skippé par `if:` compte comme un succès ;
- le secret `AUTOMERGE_TOKEN` (PAT fine-grained, `Contents: write` + `Pull requests:
  write`) est indispensable : un merge effectué avec le `GITHUB_TOKEN` ne déclenche pas
  `deploy.yml`, donc `main` avancerait sans bump de version ni image publiée.

Le workflow n'utilise pas l'auto-merge natif de GitHub (la mutation
`enablePullRequestAutoMerge` n'est pas accessible aux PAT fine-grained) : il attend
lui-même le check requis, approuve la PR (le ruleset exige une approbation
supplémentaire pour un push non attribué, et Dependabot en est un), puis lance
`gh pr merge --squash --delete-branch`, jusqu'à 60 minutes. Un nouveau push sur la PR
relance l'attente.

## Secrets à configurer sur le dépôt

| Secret | Usage |
|---|---|
| `AUTOMERGE_TOKEN` | PAT fine-grained `Contents: write` + `Pull requests: write` pour merger les PR Dependabot et déclencher `deploy.yml`. |
| `DEPLOY_KEY` | Clé de déploiement SSH (écriture) déclarée comme bypass actor du ruleset « Protect main », utilisée par `deploy.yml` pour pousser le commit de bump de version et le tag. |
| `DOCKERHUB_USERNAME`, `DOCKERHUB_TOKEN` | Identifiants Docker Hub (token avec écriture) pour pousser `julienfroidefond32/alldebrid-downloader`. |
| `OPENCODE_API_KEY` | Optionnel, pour le workflow `opencode.yml`. |

Les Dependabot alerts, security updates et le secret scanning sont activés côté repo.
