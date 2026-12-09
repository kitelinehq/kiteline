# Configuration and background service

## Where things live

| | macOS | Linux |
|---|---|---|
| Data (password hash, devices, push key, logs) | `~/Library/Application Support/Kiteline` | `~/.local/share/kiteline` |
| Config | `<data>/config.toml` | same |
| Service | `~/Library/LaunchAgents/dev.kiteline.agent.plist` | `~/.config/systemd/user/kiteline.service` |

Override the data folder with `KITELINE_HOME`.

`config.toml` (all optional):

```toml
port = 4390              # 127.0.0.1 listener
lan = false              # also serve HTTPS on the LAN
lan_port = 4391
scan_interval_secs = 3
history_days = 30        # hide older history (0 = all)
push_extra_hosts = []    # extra Web Push service hosts the server may send to (matched on a dot boundary)
allowed_hosts = []       # extra names the app may be opened on (your own reverse proxy); others get 421
```

## Background service

To keep Kiteline running in the background, and to start it when you log in:

```sh
kl install            # launchd on macOS, systemd --user on Linux
kl status
kl doctor             # explains any problem and how to fix it
```

On a headless Linux server, `kl install` also tells you to turn on lingering once
(`sudo loginctl enable-linger $USER`) so the service survives logout and reboot.

To upgrade, pull and run the same `cargo install` again, then `kl install` to restart the
background service on the new version.
