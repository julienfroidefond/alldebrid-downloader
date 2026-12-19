# CI / CD internals

Reference for the GitHub Actions pipelines (same conventions as `stripstream-librarian`).

## Workflows

| Workflow | Trigger | Role |
|----------|---------|------|
| `ci.yml` | every pull request, push to `main` (cache warm-up only) | `cargo fmt` / `clippy` / `cargo nextest`, `Rust (fmt · clippy · test)` check, Dependabot policy tests |
| `dependabot-automerge.yml` | Dependabot pull requests | merges patch/minor, non-0.x-minor and digest-only image bumps |
| `deploy.yml` | push to `main`, manual | change detection, version bump + tag, image build/push to Docker Hub |
| `codeql.yml` | push to `main`, weekly | CodeQL analysis per language, path-filtered |
| `security.yml` | weekly cron, manual | Trivy scan of the published image (fixable CRITICAL/HIGH) |
| `opencode.yml` | `ai` label, `/oc` mentions | OpenCode agent (optional) |

The merge to `main` is deliberately **not re-validated**, so `Rust (fmt · clippy · test)`
must stay a **required** check on the protected branch (ruleset « Protect main »).
Direct pushes to `main` bypass the gate — use a PR or `workflow_dispatch`.

Required checks are the reason `ci.yml` triggers on every PR without `on.pull_request.paths`:
a workflow filtered out at trigger level never reports and its required check stays
"Expected" forever. The path filter lives in the `changes` job; a job skipped by `if:`
counts as a successful required check, and the `gate` job accepts `skipped` when no Rust
file changed.

## Rust gate (`ci.yml`)

- `lint`: `cargo fmt --all -- --check` + `cargo clippy --all-targets -- -D warnings`
- `test`: `cargo nextest run` on PRs, `cargo nextest run --no-run` on `main` (cache warm-up)
- `gate`: aggregates and carries the stable required check name `Rust (fmt · clippy · test)`

`Swatinem/rust-cache@v2` saves only on `main` (`save-if: ${{ github.ref == 'refs/heads/main' }}`,
wrapped in `${{ }}`), with separate `shared-key`s for `lint` and `test`. Saving needs
`actions: write` in `permissions:`.

## Dependabot auto-merge

`dependabot-automerge.yml` runs on `pull_request_target`, restricted to `dependabot[bot]`,
checks out the base commit (never PR code), and applies
`.github/scripts/dependabot-eligibility.jq` (tested by the `Dependabot policy` job).
It polls required checks, approves and merges with `AUTOMERGE_TOKEN` (a fine-grained PAT
is required so the merge triggers `deploy.yml`). Policy details: `.github/dependabot-policy.md`.

## Images & versioning (`deploy.yml`)

On push to `main` that touches application files (`src/`, `assets/`, `Cargo.toml`,
`Cargo.lock`, `Dockerfile`, `.dockerignore`, `deploy.yml`) or on manual dispatch:

1. bumps the patch version in `Cargo.toml` (or `minor`/`major`, or `none` manually),
2. commits `chore: bump version to X`, tags `vX`, pushes both to `main`
   (via `DEPLOY_KEY` when set, bypass actor of the ruleset; otherwise the workflow token),
3. builds and pushes `docker.io/julienfroidefond32/alldebrid-downloader:latest` and `:X`
   with registry build cache and `APT_CACHE_BUST` to refresh Debian packages,
4. skips the run triggered by its own version-bump commit.

The first push (no parent) and manual runs always build. No deploy job is configured here
(the app is not part of the `docker-stack` stack).

## CodeQL (`codeql.yml`)

Advanced setup, one job per language (`rust`, `javascript-typescript`, `actions`) gated on
the changed surfaces, weekly full run, `build-mode: none`. Default setup must be disabled
at repository level to avoid duplicate analyses.

## Required secrets

| Secret | Usage |
|---|---|
| `AUTOMERGE_TOKEN` | Fine-grained PAT (`Contents: write`, `Pull requests: write`) for Dependabot merges that trigger `deploy.yml`. |
| `DEPLOY_KEY` | SSH write deploy key, bypass actor of the « Protect main » ruleset, for pushing version bumps/tags. |
| `DOCKERHUB_USERNAME` / `DOCKERHUB_TOKEN` | Push to Docker Hub (`julienfroidefond32/alldebrid-downloader`). |
| `OPENCODE_API_KEY` | Optional, `opencode.yml`. |
