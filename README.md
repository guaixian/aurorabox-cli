# AuroraBox CLI

A command-line sing-box proxy manager with optional web UI, extracted from the [AuroraBox](https://github.com/OneOhCloud/AuroraBox) desktop application.

## Features

- **Proxy Engine**: Start/stop/reload sing-box with rule-based, global, or TUN mode
- **Config Generation**: Auto-generate sing-box `config.json` from templates + proxy servers (rule-sets served from embedded local `.srs` files — works offline)
- **Database Management**: Add/remove/list proxy servers, subscriptions, and proxy groups
- **Share-link Import**: `ss://`, `ss` legacy/base64, `socks5://`, `http://`, `vless://`, `trojan://`, `hysteria2://`/`hy2://` (incl. v2rayN exports without password), `vmess://`, and base64-encoded subscription bodies
- **System Proxy**: Starting the engine (rule/global) points the OS proxy at the local port automatically — macOS (networksetup) and Linux (GNOME gsettings) — and restores it on stop (`--no-system-proxy` / UI toggle to opt out)
- **Live Traffic**: Real-time up/down speed from the sing-box clash API
- **Per-Node Test**: Latency/connectivity test (HTTP 204) for each node via the clash API, in the servers page
- **Web Server**: Pure-Rust axum + Vue 3 web UI (embedded, works fully offline; no Tauri/Node needed)
- **Web Login**: Optional username/password protection for the panel (env vars or Settings → 安全)
- **Embedded Engine**: sing-box is embedded into the binary where available (auto-extracted on first run)
- **Docker**: Multi-arch image (`linux/amd64`, `linux/arm64`) published to GHCR
- **Connectivity Test**: Test HTTP and SOCKS5 through any local forwarding port from the web panel
- **Multi-Instance**: Run several sing-box proxies at once, each with its own HTTP+SOCKS mixed port (web panel at `/multi` or `aurorabox instances ...`)
- **Single Binary**: No external dependencies except sing-box itself

## Architecture

```
┌─────────────────────────────────────┐
│  CLI (clap)                         │
├─────────────────────────────────────┤
│  Service Layer (axum, optional)     │  ← REST API + embedded frontend
├─────────────────────────────────────┤
│  Proxy Layer (std::process)         │  ← sing-box process lifecycle
├─────────────────────────────────────┤
│  Core Layer (serde_json)            │  ← Config template merging
├─────────────────────────────────────┤
│  Database Layer (rusqlite/SQLite)   │  ← Proxy/subscription storage
└─────────────────────────────────────┘
```

Three layers, pluggable:
- **Core**: Generates sing-box config.json from templates + user data
- **Proxy**: Launches/monitors sing-box via `std::process`
- **Service**: Optional axum web server (only when `--web-server` flag)

## Installation

### From Source

```bash
git clone git@github.com:guaixian/aurorabox-cli.git
cd aurorabox-cli
cargo build --release
```

### Install sing-box

```bash
# Auto-download
aurorabox install

# Or manually place sing-box in PATH or ~/.local/share/aurorabox/bin/
```

## Quick Start

```bash
# Add a proxy server
aurorabox add proxy socks5 --name "My Proxy" --server 127.0.0.1 --port 1080
aurorabox add proxy ss --name "SS Node" --server example.com --port 8388 --password "mypass" --method aes-256-gcm

# List proxies
aurorabox list proxies

# Generate config (dry run)
aurorabox generate --mode rule

# Start the proxy engine
aurorabox start --mode rule

# Check status
aurorabox status

# Start with web UI
aurorabox start --mode rule --web-server --port 8080

# Or web-only
aurorabox web --port 8080

# Stop
aurorabox stop
```

## Commands

| Command | Description |
|---------|-------------|
| `start --mode rule\|global\|tun` | Start proxy engine |
| `stop` | Stop proxy engine |
| `reload` | Reload config (SIGHUP) |
| `status` | Show engine state |
| `add sub <url>` | Add subscription |
| `add proxy <proto>` | Add proxy server (ss/socks5/http/trojan/vless/hysteria2) |
| `list subscriptions\|proxies\|groups` | List stored items |
| `remove subscription\|proxy\|group <id>` | Remove item |
| `generate --mode rule\|global\|tun` | Generate config to stdout |
| `install [--version x.y.z]` | Download sing-box binary |
| `web --port 8080` | Start web server |
| `instances add\|remove\|list\|start\|stop` | Manage multi-instance proxies |

## Proxy Protocols

| Protocol | sing-box type | Example |
|----------|--------------|---------|
| `ss` | shadowsocks | `aurorabox add proxy ss --name ... --server ... --port ... --password ... --method aes-256-gcm` |
| `socks5` | socks | `aurorabox add proxy socks5 --name ... --server ... --port ...` |
| `http` | http | `aurorabox add proxy http --name ... --server ... --port ...` |
| `trojan` | trojan | `aurorabox add proxy trojan --name ... --server ... --port ... --password ...` |
| `vless` | vless | `aurorabox add proxy vless --name ... --server ... --port ... --uuid ...` |
| `hysteria2` | hysteria2 | `aurorabox add proxy hysteria2 --name ... --server ... --port ... --password ...` |

## Web API

When running with `--web-server`, the following REST API is available:

| Method | Endpoint | Description |
|--------|----------|-------------|
| GET | `/api/status` | Engine state |
| POST | `/api/start` | Start engine `{"mode": "rule"}` |
| POST | `/api/stop` | Stop engine |
| POST | `/api/reload` | Reload config |
| GET | `/api/subscriptions` | List subscriptions |
| POST | `/api/subscriptions` | Add subscription |
| GET | `/api/proxies` | List proxy servers |
| POST | `/api/proxies` | Add proxy server |
| GET | `/api/groups` | List proxy groups |
| POST | `/api/groups` | Add proxy group |
| GET | `/api/test/ports` | Local forwarding ports (main engine + instances) |
| POST | `/api/test/local` | Test HTTP+SOCKS through a local port `{"port":6789}` |
| GET | `/api/instances` | List multi-instance proxies with runtime status |
| POST | `/api/instances` | Add instance `{"name":"node-b","proxy":"<id>","port":10809}` |
| DELETE | `/api/instances?name=x` | Remove instance (stops it first) |
| POST | `/api/instances/start` | Start instance `{"name":"node-b"}` |
| POST | `/api/instances/stop` | Stop instance `{"name":"node-b"}` |
| GET | `/api/health` | Health check |
| GET | `/multi` | Multi-instance management web panel |

## Multi-Instance Mode

Desktop clients normally allow only one sing-box at a time (everything goes
through `10808`). AuroraBox CLI can run **several sing-box processes at once**,
each listening on its own mixed port (HTTP+SOCKS on the same port), so you can
point different apps at different nodes simultaneously.

### Via the Web Panel

Open the main UI and navigate to <http://127.0.0.1:8080/multi>:

- Create instances (optionally bound to a proxy server / subscription)
- Start/stop each instance independently
- Copy the `http://127.0.0.1:<port>` / `socks5://127.0.0.1:<port>` address

### Via the CLI

```bash
# Import a node (e.g. a v2rayN-exported hysteria2 link)
aurorabox import 'hy2://password@host:443?sni=host&obfs=salamander&obfs-password=xxx#name'

# Find its identifier
aurorabox list proxies

# Create + start an instance pinned to that node (port auto-allocated from 10808)
aurorabox instances add node-b --proxy <identifier>
aurorabox instances start node-b --daemon

# Use it: http://127.0.0.1:10808 or socks5://127.0.0.1:10808

# The main engine stays on 6789 and is unaffected
aurorabox start --mode rule --daemon
aurorabox status      # shows all running instances
aurorabox instances stop node-b
```

Ports are auto-allocated from `10808` upward; each instance also gets a unique
clash API port and cache file. Instance state survives across CLI invocations
via a pidfile (`~/.config/aurorabox/run/instances.json`), so
`aurorabox instances stop` works even for daemons started earlier.

## Configuration

- Config directory: `~/.config/aurorabox/`
- Database: `~/.config/aurorabox/data.db`
- Runtime state (pidfile): `~/.config/aurorabox/run/instances.json`
- sing-box binary: auto-detected from PATH or `~/.local/share/aurorabox/bin/sing-box`
- Set `SING_BOX_PATH` environment variable to override sing-box location

## Build Options

```bash
# Full build with web server
cargo build --release

# Minimal build (no web server, smaller binary)
cargo build --release --no-default-features
```

## Database Compatibility

The SQLite database schema is identical to AuroraBox desktop. Data can be shared between the CLI and desktop versions.

## License

Same as AuroraBox.
