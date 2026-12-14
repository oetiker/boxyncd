# CLAUDE.md — boxyncd project notes

## Project

Bidirectional Box.com file sync daemon for Linux. Rust 2024 edition (1.85+).

## Build & verify

```bash
cargo fmt               # format code
cargo clippy -- -D warnings  # lint (zero warnings policy)
cargo test              # run all tests
cargo build             # debug build
make release            # release build (runs fmt + clippy first)
```

Always run `cargo clippy -- -D warnings` and `cargo test` before committing.

## Changelog

Update `CHANGES.md` under the `## [Unreleased]` section when making user-visible changes.
Use the appropriate subsection: `### New` for features, `### Changed` for modifications, `### Fixed` for bug fixes.
The release workflow automatically moves unreleased entries into a versioned section.

## Git workflow

Work on a branch and open a pull request; `main` is protected and needs the
`ci-passed` and `changelog-updated` checks. A pull request without a user-visible
change carries the `no-changelog` label.

The release flow pushes release branches and merges release pull requests, so the
remote may have commits you don't have locally. **Always `git pull --rebase` before
pushing.**

## Architecture

- `src/main.rs` — CLI entry point (clap), daemon event loop
- `src/service/` — `boxyncd service install/uninstall/status/log` (systemd on Linux, SMF on illumos; compile-time dispatch, no config needed)
- `src/auth/` — OAuth flow, token management
- `src/box_api/` — Box.com REST API client
- `src/sync/` — three-way merge engine, reconciler, local/remote watchers, up/downloaders
- `src/config.rs` — TOML config loading
- `src/db.rs` — SQLite via sqlx
- `docs/` — mdBook documentation (versioned deployment to GitHub Pages)

## Key design decisions

- `Service` commands are handled before `config::load_config()` — they don't need Box credentials
- `service/systemd.rs` sets `XDG_RUNTIME_DIR` and `DBUS_SESSION_BUS_ADDRESS` so `systemctl --user` works in SSH sessions
- `boxyncd service log` execs into journalctl (replaces the process) via `CommandExt::exec()`
- Conflict resolution: local keeps the original filename, remote is saved as a timestamped conflict copy
- Zero external dependencies for systemd integration — uses `std::process::Command` and `std::os::unix`

## GitHub Actions

CI and releases follow the repo-infra standard (https://github.com/oposs/repo-infra):
the workflows call its pieces at `@v2`. Do not copy or edit a piece; check drift with
`/repo-infra:check`.

- `ci.yml`: ri-ci-rust (fmt, clippy, test), ri-ci-rust-musl, ri-ci-man, plus the
  `release-verdict` and `ci-passed` jobs.
- `changelog.yml`: the `changelog-updated` check.
- `release-pr.yml`: Create release PR (workflow_dispatch).
- `release-build.yml`: archives for five Unix targets (no Windows: Unix-only APIs),
  `.deb`/`.rpm` from `nfpm.yaml`, Homebrew bottle and `Formula/boxyncd.rb`.
  The Box app credentials reach the build through the `BUILD_ENV` secret.
- `release-publish.yml`: tags, uploads the packages to Gitea, publishes the release.
- `docs.yml`: builds the mdBook and deploys versioned docs to GitHub Pages.
- `.github/repo-infra.json`: version files, release assets, Gitea registry, exceptions.

## Manual

`docs/manual.md` is the man page source (`make man` writes `man/boxyncd.1`).
Update it with every change to commands, options or config keys.

## Release process

```bash
gh workflow run release-pr.yml -f release_type=bugfix    # 0.9.0 -> 0.9.1
gh workflow run release-pr.yml -f release_type=feature   # 0.9.0 -> 0.10.0
gh workflow run release-pr.yml -f release_type=major     # 0.9.0 -> 1.0.0
```

Create release PR rolls `[Unreleased]` in `CHANGES.md`, bumps `Cargo.toml` and
`Cargo.lock`, builds and tests the release branch and opens the release pull request.
Merging it runs `release-publish.yml`, which tags `vX.Y.Z` and publishes the release.
