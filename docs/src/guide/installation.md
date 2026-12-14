# Installation

## Packages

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

## Quick Start

1. Install boxyncd with one of the methods above.

2. Authenticate with Box.com:

   ```bash
   boxyncd auth
   ```

3. Configure your sync roots in `~/.config/boxyncd/config.toml`
   (boxyncd will offer to create the file if it doesn't exist).

4. Start syncing:

   ```bash
   boxyncd start
   ```

## Systemd Service

On Linux, to run boxyncd as a systemd user service (on illumos the same command sets up an SMF service; on macOS it is not available):

```bash
boxyncd service install
```

This will:

1. Write a unit file to `~/.config/systemd/user/boxyncd.service`
2. Run `systemctl --user daemon-reload`
3. Enable and start the service

To remove the service:

```bash
boxyncd service uninstall
```

View logs:

```bash
boxyncd service log
```

### Lingering

For boxyncd to start at boot and keep running after you log out, enable lingering:

```bash
sudo loginctl enable-linger $USER
```
