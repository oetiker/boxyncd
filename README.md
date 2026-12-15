# boxyncd

[![CI](https://github.com/oposs/boxyncd/actions/workflows/ci.yml/badge.svg)](https://github.com/oposs/boxyncd/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/oposs/boxyncd)](https://github.com/oposs/boxyncd/releases/latest)
[![License](https://img.shields.io/github/license/oposs/boxyncd)](LICENSE)

Bidirectional Box.com file sync daemon for Linux and illumos.

boxyncd keeps local folders in sync with Box.com folders. It compares both sides with the state of the last sync, so a change on either side is carried over and a file changed on both sides gets a conflict copy.

## Install

### Debian and Ubuntu

```sh
sudo install -d -m 0755 /etc/apt/keyrings
sudo curl -fsSL -o /etc/apt/keyrings/gitea-oposs.asc https://gitea.oetiker.ch/api/packages/oposs/debian/repository.key
echo "deb [signed-by=/etc/apt/keyrings/gitea-oposs.asc] https://gitea.oetiker.ch/api/packages/oposs/debian stable main" | sudo tee /etc/apt/sources.list.d/oposs.list
sudo apt update && sudo apt install boxyncd
```

### Fedora, RHEL, Rocky and Alma

```sh
sudo curl -fsSL -o /etc/yum.repos.d/oposs.repo https://gitea.oetiker.ch/api/packages/oposs/rpm.repo
sudo dnf install boxyncd
```

### Homebrew (macOS and Linux)

```sh
brew tap oposs/boxyncd https://github.com/oposs/boxyncd
brew trust --formula oposs/boxyncd/boxyncd
brew install boxyncd
```

### mise

```sh
mise use -g github:oposs/boxyncd
```

### Direct download

Archives for Linux (x86_64, aarch64), macOS (x86_64, Apple Silicon) and illumos (x86_64) are on the [latest release](https://github.com/oposs/boxyncd/releases/latest).

## Quick start

1. Create a config file at `~/.config/boxyncd/config.toml` (see the [example](config/boxyncd.example.toml)), or let `boxyncd` write one from its template.
2. Log in to Box: `boxyncd auth`
3. Check the setup: `boxyncd dry-run`
4. Install and start the service: `boxyncd service install`

On macOS the daemon runs, but `boxyncd service` does not exist there; start `boxyncd start` from your own service manager.

## Features

- Sync between local folders and Box.com folders in both directions, with several sync roots.
- Local changes are picked up through inotify, Box changes through the Box event stream, and a periodic full sync catches anything missed.
- When both sides changed a file, the local version keeps the name and the Box version is saved as a conflict copy.
- `include` and `exclude` patterns per sync root, and a filter file in which the users of a shared folder choose what syncs.
- A sync root whose local folder vanishes is suspended instead of deleting everything on Box.
- `boxyncd service install` sets up a systemd user service on Linux and an SMF service on illumos.

## Documentation

- The manual: [docs/manual.md](docs/manual.md), installed as `man boxyncd`.
- The guide: [oposs.github.io/boxyncd](https://oposs.github.io/boxyncd), with [installation](https://oposs.github.io/boxyncd/dev/guide/installation.html), [configuration](https://oposs.github.io/boxyncd/dev/guide/configuration.html) and [usage](https://oposs.github.io/boxyncd/dev/guide/usage.html).

## Building from source

Requires Rust 1.94 or later.

```bash
git clone https://github.com/oposs/boxyncd.git
cd boxyncd
make release
cp target/release/boxyncd ~/.local/bin/
```

A build from source has no built-in Box app credentials; set `client_id` and `client_secret` under `[auth]` (see the [configuration guide](https://oposs.github.io/boxyncd/dev/guide/configuration.html#custom-box-app-optional)), or put `BOX_CLIENT_ID` and `BOX_CLIENT_SECRET` in a `.env` file before building.

## License

MIT License, see [LICENSE](LICENSE).
