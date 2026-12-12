# AuroraBox CLI

基于 **Rust + Vue 3** 的 sing-box 代理管理工具，带 Web 管理面板，专为**无桌面 Linux / 服务器 / 软路由 / NAS** 设计。

> 内嵌 sing-box 引擎 · 多实例并行 · 多节点测速 · 系统代理 · Web 登录保护 · 在线自更新 · Docker 多架构镜像

---

## 功能特性

- **纯 Rust 后端**（axum）+ **Vue 3 前端**（内嵌，无需 Node/Tauri/浏览器联网）
- **内嵌 sing-box**：可执行文件内置引擎，首次运行自动释放，无需单独安装
- **代理模式**：`rule` 分流 / `global` 全局 / `tun` 虚拟网卡（需 root）
- **多实例并行**：同时运行多个 sing-box，每个实例独立 HTTP+SOCKS 端口（10808 起自动分配），不同程序走不同节点
- **节点测速 / 连通性测试**：单节点或全部节点测延迟（无需启动主引擎，自动使用临时引擎）
- **系统代理**：macOS（networksetup）/ Linux GNOME（gsettings）自动设置与恢复，可开关
- **实时流量**：上下行速率 + 累计流量（基于 clash API）
- **多协议导入**：`ss` / `socks5` / `http` / `vless` / `trojan` / `hysteria2(hy2)` / `vmess`，支持 v2rayN 导出格式与 base64 订阅原文
- **Web 登录保护**：用户名 + 密码（Bearer Token），可在面板内配置
- **离线规则集**：内置 CN 分流规则（`.srs`），无需联网下载
- **在线更新**：面板内一键更新 sing-box 引擎与 AuroraBox 程序（支持直连 / 本地端口 / 指定节点下载，sha256 校验）
- **多平台发布**：Linux / macOS / Windows，Docker `linux/amd64` + `linux/arm64`

---

## 安装

### 方式一：下载发行版二进制（推荐）

前往 [Releases](https://github.com/guaixian/aurorabox-cli/releases/latest) 下载对应平台：

| 平台 | 架构 | 文件 |
|------|------|------|
| Linux | x86_64 | `aurorabox-linux-amd64.tar.gz`（musl 静态，任意发行版） |
| Linux | ARM64 | `aurorabox-linux-arm64.tar.gz` |
| macOS | Intel | `aurorabox-macos-amd64.tar.gz` |
| macOS | Apple Silicon | `aurorabox-macos-arm64.tar.gz` |
| Windows | x86_64 | `aurorabox-windows-amd64.zip` |

```bash
# Linux / macOS
tar xzf aurorabox-linux-amd64.tar.gz
sudo mv aurorabox /usr/local/bin/
aurorabox --version
```

无需另外安装 sing-box —— 引擎已内嵌，首次运行自动释放到 `~/.local/share/aurorabox/bin/`。

### 方式二：Docker（多架构）

```bash
docker run -d --name aurorabox \
  -p 8080:8080 \
  -e AURORABOX_WEB_USER=admin \
  -e AURORABOX_WEB_PASSWORD=你的密码 \
  -v aurorabox-data:/root/.config/aurorabox \
  ghcr.io/guaixian/aurorabox-cli:latest
```

打开 `http://服务器IP:8080` 即可。镜像支持 `linux/amd64` 与 `linux/arm64`。

### 方式三：源码构建

```bash
# 内嵌 sing-box：把对应平台的 sing-box 放到项目根目录（或指定 SING_BOX_BINARY）
cp /path/to/sing-box ./sing-box
cargo build --release

# 构建时也可自动下载（支持代理环境变量）
HTTPS_PROXY=http://127.0.0.1:10808 cargo build --release
```

产物：`target/release/aurorabox`

---

## 快速开始（命令行）

```bash
# 导入节点（v2rayN 导出的 hy2/vmess/vless 等分享链接均可，支持多行/base64 订阅）
aurorabox import 'hysteria2://password@host:443?sni=host&obfs=salamander&obfs-password=xxx#我的节点'
aurorabox import --file links.txt

# 查看节点
aurorabox list proxies

# 启动主引擎（rule 分流；--daemon 后台运行）
aurorabox start --mode rule --daemon
# 代理地址：http://127.0.0.1:6789  socks5://127.0.0.1:6789

# 状态 / 停止 / 重启 / 重载
aurorabox status
aurorabox stop
aurorabox restart
aurorabox reload

# 启动 Web 面板
aurorabox web --port 8080            # 默认仅本机
aurorabox web --host 0.0.0.0         # 允许局域网访问

# 多实例：同时运行多个节点
aurorabox instances add node-b --proxy <节点ID>   # 端口自动从 10808 分配
aurorabox instances start node-b --daemon
aurorabox instances list
aurorabox instances stop node-b
```

---

## Web 管理面板

5+1 个页面：

| 页面 | 功能 |
|------|------|
| **概览** | 引擎电源开关（Rules / Global / TUN）、运行状态、实时上下行、节点列表（含延迟）、多实例摘要、日志 |
| **服务器** | 导入分享链接、节点列表、**单节点测速 / 全部测速**、设为当前、删除 |
| **多实例** | 创建 / 启动 / 停止 / 删除实例，复制代理地址 |
| **连通性** | 对本地转发端口做 HTTP / SOCKS5 连通性测试（主引擎 + 所有实例 + 自定义端口） |
| **日志** | 实时日志（自动刷新可暂停）、下载 |
| **设置** | 代理模式/端口、允许局域网、自动系统代理、延迟测试地址、自动启动引擎、清除系统代理、重启引擎、**Web 登录保护**、关于信息 |

### Web 登录保护

两种方式开启：

1. **环境变量**（推荐 Docker）
   ```bash
   AURORABOX_WEB_USER=admin AURORABOX_WEB_PASSWORD=secret aurorabox web
   ```
2. **面板内配置**：设置 → 安全 → 开启「Web 登录保护」，设置用户名与密码（立即生效）

启用后 `/api/*` 需要 Token，静态登录页保持可访问；Token 有效期 7 天，支持退出登录。

---

## 命令行命令总览

| 命令 | 说明 |
|------|------|
| `start --mode rule\|global\|tun [--daemon]` | 启动引擎 |
| `stop` / `restart` / `reload` | 停止 / 重启 / 重载（sing-box 无热重载，reload 即重启） |
| `status` | 引擎与实例状态（JSON） |
| `add proxy <proto>` | 手动添加节点（ss/socks5/http/trojan/vless/hysteria2） |
| `add sub <url>` | 添加订阅 |
| `import [链接...] [--file f]` | 导入分享链接 / 订阅内容 |
| `list proxies\|subscriptions\|groups` | 列表 |
| `remove proxy\|subscription\|group <id>` | 删除 |
| `generate --mode ... [-o file]` | 生成 sing-box 配置（dry-run） |
| `install [--version x] [--dir d]` | 安装 sing-box（已内嵌时直接释放） |
| `web [--port 8080] [--host 0.0.0.0]` | 启动 Web 面板 |
| `instances add\|list\|start\|stop\|remove` | 多实例管理 |

---

## REST API 摘要

| 方法 | 路径 | 说明 |
|------|------|------|
| GET | `/api/status` | 引擎状态（`kind`: idle/starting/running/stopping/failed） |
| POST | `/api/start` | 启动 `{"mode":"rule","port":6789,"system_proxy":true}` |
| POST | `/api/stop` / `/api/reload` / `/api/engine/restart` | 停止 / 重载 / 重启 |
| GET/POST/DELETE | `/api/proxies` | 节点增删查 |
| POST | `/api/proxies/import` | 导入分享链接 `{"text":"..."}` |
| POST | `/api/proxies/activate` | 设为当前节点 |
| POST | `/api/proxies/test` | 节点测速 `{"identifiers":[...],"url":...,"timeout_ms":5000}` |
| GET/POST/DELETE | `/api/instances` | 多实例增删查 |
| POST | `/api/instances/start\|stop` | 启停实例 |
| GET | `/api/test/ports` / POST `/api/test/local` | 本地端口连通性测试 |
| GET | `/api/logs` / `/api/traffic` | 日志 / 实时流量 |
| GET/POST | `/api/settings` | 面板设置 |
| POST | `/api/login` / `/api/logout` | 登录 / 登出 |
| GET | `/api/system` | 平台信息与 root 状态 |

---

## 数据与配置

| 路径 | 说明 |
|------|------|
| `~/.config/aurorabox/data.db` | SQLite 数据库（节点/订阅） |
| `~/.config/aurorabox/settings.json` | 面板设置 |
| `~/.config/aurorabox/config.json` | 主引擎配置 |
| `~/.config/aurorabox/config-<port>.json` | 多实例配置 |
| `~/.config/aurorabox/run/instances.json` | 运行实例 pidfile |
| `~/.local/share/aurorabox/bin/sing-box` | 释放/安装的引擎二进制 |
| `~/.local/share/aurorabox/rulesets/` | 释放的本地规则集 |

---

## 多平台说明

- **Linux**：amd64 / arm64，musl 静态二进制，不受 glibc 版本限制；系统代理支持 GNOME（gsettings）
- **macOS**：Intel / Apple Silicon；系统代理走 networksetup（HTTP/HTTPS/SOCKS）
- **Windows**：x64
- **Docker**：`linux/amd64`、`linux/arm64`
- **Android**：无官方安装包；可在 **Termux** 中使用 `aurorabox-linux-arm64.tar.gz`（静态二进制）
- **iOS**：不支持 —— 系统禁止后台常驻代理服务，本项目为本地服务 + Web 面板形态

---

## 进程守护（推荐 supervisor / systemd）

在线更新需要替换正在运行的程序文件。为避免「Text file busy」以及与 supervisor 的重启冲突，推荐用 **core 守护模式**：

```bash
aurorabox core --host 0.0.0.0 --port 8080
```

进程结构：

```
supervisor / systemd
   └── aurorabox core        （稳定进程，不建议在线替换）
          └── aurorabox web  （主服务，可被在线更新替换）
                 └── sing-box（代理引擎，独立会话，跨重启存活）
```

- core 监控主服务，异常退出自动拉起（指数退避），收到 SIGTERM/SIGINT 时会先停掉主服务再退出
- 面板「更新 AuroraBox 程序」替换的是 **web** 二进制；重启时 web 退出 → core 用新版本自动拉起
- 代理引擎（sing-box）写文件日志、独立会话，**web/core 重启不影响正在运行的代理**

supervisor 配置示例（`/etc/supervisor/conf.d/aurorabox.conf`）：

```ini
[program:aurorabox]
command=/usr/local/bin/aurorabox core --host 0.0.0.0 --port 8080
autostart=true
autorestart=true
startsecs=3
stopsignal=TERM
stopasgroup=true
killasgroup=true
environment=AURORABOX_WEB_USER="admin",AURORABOX_WEB_PASSWORD="your-password"
stdout_logfile=/var/log/aurorabox.log
redirect_stderr=true
```

systemd 示例：

```ini
[Service]
ExecStart=/usr/local/bin/aurorabox core --host 0.0.0.0 --port 8080
Restart=always
RestartSec=3
KillMode=mixed
```

> 使用 core 模式后，更新程序**不需要停止 supervisor**；只有升级 core 自身时才需要短暂重启 supervisor。

## 在线更新

在面板「设置 → 引擎」中可以：

- **sing-box 引擎更新**：检查并安装 sing-box 最新官方版本（会校验新版本可运行后替换）
- **AuroraBox 程序更新**：从本项目 Releases 下载最新版并替换当前程序（sha256 校验），更新后可一键重启服务生效
- **更新下载方式**：直连 / 本地转发端口 / 指定节点（自动启动临时引擎下载），适合不能直连 GitHub 的网络

> 手动更新的引擎会优先于内嵌版本（写入 `.prefer-cached` 标记），旧版本自动备份为 `sing-box.bak`。

## 常见问题

**TUN 模式启动失败？** TUN 需要 root 权限：`sudo ./aurorabox web`。非 root 时面板会给出提示。

**端口被占用（PORT_OCCUPIED）？** 6789（或自定义端口）被其他程序占用。到「设置」更换端口，或先停掉占用进程。

**全局模式不生效？** 切换模式后引擎需要重启。面板在引擎运行中切换模式会提示自动重启；CLI 用 `aurorabox restart`。

**系统代理没设置？** 仅 `rule`/`global` 模式且「自动设置系统代理」开启时才设置；`--no-system-proxy` 可禁用。停止引擎会自动恢复。

**如何完全离线构建？** 把对应平台的 sing-box 放到项目根目录（`./sing-box` 或 `./sing-box.exe`）后执行 `cargo build --release`，构建不再联网。

---

## 许可证

与原 AuroraBox 项目一致。
