//! Proxy share-link parser. Supports all 6 protocols:
//! - ss://     (SIP002, legacy base64, plain-text, JSON userinfo)
//! - socks5://
//! - http://
//! - vless://
//! - trojan://
//! - hysteria2:// / hy2://

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};

#[cfg(test)]
use base64::Engine as _;

/// Parsed proxy server from a share link
#[derive(Debug, Clone)]
pub struct ParsedProxy {
    pub name: String,
    pub server: String,
    pub port: u16,
    pub password: String,
    pub method: String,
    pub plugin: String,
    pub plugin_opts: String,
    pub proxy_type: String,
    pub username: String,
    pub vless_uuid: String,
    pub vless_opts: String,
}

// ============================================================
// Supported methods
// ============================================================

const SUPPORTED_METHODS: &[&str] = &[
    "aes-256-gcm",
    "aes-128-gcm",
    "chacha20-ietf-poly1305",
    "xchacha20-ietf-poly1305",
    "2022-blake3-aes-128-gcm",
    "2022-blake3-aes-256-gcm",
    "2022-blake3-chacha20-poly1305",
    "none",
];

fn is_supported_method(m: &str) -> bool {
    SUPPORTED_METHODS.contains(&m)
}

// ============================================================
// Base64 helpers
// ============================================================

fn try_base64_decode(s: &str) -> Option<String> {
    if s.is_empty() {
        return None;
    }
    let normalized = s.replace('-', "+").replace('_', "/");
    let padded = match normalized.len() % 4 {
        0 => normalized,
        n => normalized + &"=".repeat(4 - n),
    };
    match BASE64.decode(&padded) {
        Ok(bytes) => String::from_utf8(bytes).ok(),
        Err(_) => None,
    }
}

// ============================================================
// Host parsing: server:port or [ipv6]:port
// ============================================================

fn parse_host_port(addr: &str) -> Option<(String, u16)> {
    if addr.is_empty() {
        return None;
    }

    let (server, port_str) = if addr.starts_with('[') {
        // IPv6: [::1]:443
        let end = addr.find(']')?;
        let srv = &addr[1..end];
        let rest = &addr[end + 1..];
        let port = if rest.starts_with(':') {
            &rest[1..]
        } else {
            return None;
        };
        (srv.to_string(), port.to_string())
    } else {
        // IPv4 or hostname: host:port
        match addr.rfind(':') {
            Some(idx) => {
                let srv = &addr[..idx];
                let port = &addr[idx + 1..];
                (srv.to_string(), port.to_string())
            }
            None => return None,
        }
    };

    let port: u16 = port_str.parse().ok()?;
    if port == 0 {
        return None;
    }
    Some((server, port))
}

// ============================================================
// Userinfo parsing for SS: method:password[:plugin[:plugin_opts]]
// ============================================================

struct SSUserinfo {
    method: String,
    password: String,
    plugin: String,
    plugin_opts: String,
}

fn parse_ss_userinfo(userinfo: &str) -> Option<SSUserinfo> {
    if userinfo.is_empty() {
        return None;
    }

    // Try JSON userinfo
    if userinfo.starts_with('{') {
        if let Ok(obj) = serde_json::from_str::<serde_json::Value>(userinfo) {
            let method = obj
                .get("method")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_lowercase();
            let password = obj
                .get("password")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let plugin = obj
                .get("plugin")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let plugin_opts = obj
                .get("plugin_opts")
                .or_else(|| obj.get("pluginOpts"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if is_supported_method(&method) {
                return Some(SSUserinfo {
                    method,
                    password,
                    plugin,
                    plugin_opts,
                });
            }
        }
        return None;
    }

    let parts: Vec<&str> = userinfo.split(':').collect();
    if parts.len() < 2 {
        return None;
    }

    let method = parts[0].to_lowercase();
    if !is_supported_method(&method) {
        return None;
    }

    let is_2022 = method.starts_with("2022-");
    let password = if is_2022 {
        // 2022 ciphers: parts[2] is uPSK, not plugin
        parts[1..].join(":")
    } else {
        parts[1].to_string()
    };
    let plugin = if is_2022 || parts.len() < 3 {
        String::new()
    } else {
        parts[2].to_string()
    };
    let plugin_opts = if is_2022 || parts.len() < 4 {
        String::new()
    } else {
        parts[3..].join(":")
    };

    Some(SSUserinfo {
        method,
        password,
        plugin,
        plugin_opts,
    })
}

// ============================================================
// ss:// parser
// ============================================================

pub fn parse_ss_link(link: &str) -> Option<ParsedProxy> {
    let trimmed = link.trim();
    let raw = trimmed.strip_prefix("ss://")?;
    if raw.is_empty() {
        return None;
    }

    let (pre_fragment, fragment) = split_fragment(raw);

    // Legacy: entire payload is base64 (no @ sign)
    if !pre_fragment.contains('@') {
        if let Some(decoded) = try_base64_decode(pre_fragment) {
            return parse_decoded_ss_payload(&decoded, fragment);
        }
        return None;
    }

    // SIP002: userinfo@host:port
    let at_idx = pre_fragment.rfind('@')?;
    let userinfo_raw = &pre_fragment[..at_idx];
    let host_raw = &pre_fragment[at_idx + 1..];

    let (host_part, name_from_host) = split_fragment(host_raw);
    let name = if name_from_host.is_empty() {
        fragment.to_string()
    } else {
        name_from_host.to_string()
    };

    let (server, port) = parse_host_port(host_part)?;
    let userinfo = try_base64_decode(userinfo_raw).unwrap_or_else(|| userinfo_raw.to_string());
    let userinfo = userinfo.strip_prefix("ss://").unwrap_or(&userinfo);
    let ui = parse_ss_userinfo(userinfo)?;

    let name = if name.is_empty() {
        format!("{}:{}", server, port)
    } else {
        decode_uri_component(&name)
    };

    Some(ParsedProxy {
        name,
        server,
        port,
        password: ui.password,
        method: ui.method,
        plugin: ui.plugin,
        plugin_opts: ui.plugin_opts,
        proxy_type: "ss".to_string(),
        username: String::new(),
        vless_uuid: String::new(),
        vless_opts: String::new(),
    })
}

fn parse_decoded_ss_payload(decoded: &str, fragment: &str) -> Option<ParsedProxy> {
    let payload = decoded.strip_prefix("ss://").unwrap_or(decoded);
    let at_idx = payload.rfind('@')?;
    let userinfo = &payload[..at_idx];
    let mut host_part = &payload[at_idx + 1..];
    let mut name = String::new();

    if let Some(hash_idx) = host_part.find('#') {
        if fragment.is_empty() {
            name = host_part[hash_idx + 1..].to_string();
        }
        host_part = &host_part[..hash_idx];
    }

    if !fragment.is_empty() && name.is_empty() {
        name = fragment.to_string();
    }

    let (server, port) = parse_host_port(host_part)?;
    let ui = parse_ss_userinfo(userinfo)?;

    let name = if name.is_empty() {
        format!("{}:{}", server, port)
    } else {
        decode_uri_component(&name)
    };

    Some(ParsedProxy {
        name,
        server,
        port,
        password: ui.password,
        method: ui.method,
        plugin: ui.plugin,
        plugin_opts: ui.plugin_opts,
        proxy_type: "ss".to_string(),
        username: String::new(),
        vless_uuid: String::new(),
        vless_opts: String::new(),
    })
}

// ============================================================
// Simple proxy parsers: socks5:// and http://
// ============================================================

pub fn parse_socks5_link(link: &str) -> Option<ParsedProxy> {
    let trimmed = link.trim();
    let raw = trimmed
        .strip_prefix("socks5://")
        .or_else(|| trimmed.strip_prefix("socks://"))?;
    parse_simple_proxy_link(raw, "socks5")
}

pub fn parse_http_link(link: &str) -> Option<ParsedProxy> {
    let trimmed = link.trim();
    let raw = trimmed.strip_prefix("http://")?;
    parse_simple_proxy_link(raw, "http")
}

fn parse_simple_proxy_link(raw: &str, proxy_type: &str) -> Option<ParsedProxy> {
    let (remaining, name) = split_fragment(raw);

    let (username, password, host_str) = if let Some(at_idx) = remaining.rfind('@') {
        let userinfo = &remaining[..at_idx];
        let host = &remaining[at_idx + 1..];
        if let Some(colon_idx) = userinfo.find(':') {
            (
                decode_uri_component(&userinfo[..colon_idx]),
                decode_uri_component(&userinfo[colon_idx + 1..]),
                host,
            )
        } else {
            (decode_uri_component(userinfo), String::new(), host)
        }
    } else {
        (String::new(), String::new(), remaining)
    };

    let (server, port) = parse_host_port(host_str)?;
    let name = if name.is_empty() {
        format!("{}:{}", server, port)
    } else {
        decode_uri_component(&name)
    };

    Some(ParsedProxy {
        name,
        server,
        port,
        password,
        method: String::new(),
        plugin: String::new(),
        plugin_opts: String::new(),
        proxy_type: proxy_type.to_string(),
        username,
        vless_uuid: String::new(),
        vless_opts: String::new(),
    })
}

// ============================================================
// vless://, trojan://, hysteria2:// parsers
// ============================================================

pub fn parse_vless_link(link: &str) -> Option<ParsedProxy> {
    let trimmed = link.trim();
    let rest = trimmed.strip_prefix("vless://")?;
    let at_idx = rest.rfind('@')?;
    let uuid = decode_uri_component(&rest[..at_idx]);
    if uuid.trim().is_empty() {
        return None;
    }
    parse_vless_style_host(&rest[at_idx + 1..], &uuid, "vless")
}

pub fn parse_trojan_link(link: &str) -> Option<ParsedProxy> {
    let trimmed = link.trim();
    let rest = trimmed.strip_prefix("trojan://")?;
    let at_idx = rest.rfind('@')?;
    let password = decode_uri_component(&rest[..at_idx]);
    if password.trim().is_empty() {
        return None;
    }
    parse_vless_style_host(&rest[at_idx + 1..], &password, "trojan")
}

pub fn parse_hysteria2_link(link: &str) -> Option<ParsedProxy> {
    let trimmed = link.trim();

    let rest = if let Some(r) = trimmed.strip_prefix("hysteria2://") {
        r
    } else if let Some(r) = trimmed.strip_prefix("hy2://") {
        r
    } else {
        return None;
    };

    let (addr_part, name) = split_fragment(rest);
    let (addr, query_str) = if let Some(q_idx) = addr_part.find('?') {
        (&addr_part[..q_idx], &addr_part[q_idx + 1..])
    } else {
        (addr_part, "")
    };

    // v2rayN may export hy2 links WITHOUT "@password" (auth via obfs only),
    // so the whole prefix is just host:port. Handle both forms.
    let (username, password, host_part) = match addr.rfind('@') {
        Some(at_idx) => {
            let userpass = &addr[..at_idx];
            let host = &addr[at_idx + 1..];
            let (u, p) = if let Some(colon_idx) = userpass.find(':') {
                (
                    decode_uri_component(&userpass[..colon_idx]),
                    decode_uri_component(&userpass[colon_idx + 1..]),
                )
            } else {
                (String::new(), decode_uri_component(userpass))
            };
            (u, p, host)
        }
        None => (String::new(), String::new(), addr),
    };

    let (server, port) = parse_host_port(host_part)?;

    // Parse query params
    let mut opts = serde_json::Map::new();
    if !query_str.is_empty() {
        for pair in query_str.split('&') {
            if let Some(eq) = pair.find('=') {
                let k = urlencoding::decode(&pair[..eq])
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| pair[..eq].to_string());
                let v = urlencoding::decode(&pair[eq + 1..])
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| pair[eq + 1..].to_string());
                opts.insert(k, serde_json::Value::String(v));
            }
        }
    }

    let vless_opts = if opts.is_empty() {
        String::new()
    } else {
        serde_json::to_string(&opts).unwrap_or_default()
    };

    let name = if name.is_empty() {
        format!("{}:{}", server, port)
    } else {
        decode_uri_component(&name)
    };

    Some(ParsedProxy {
        name,
        server,
        port,
        password,
        method: String::new(),
        plugin: String::new(),
        plugin_opts: String::new(),
        proxy_type: "hysteria2".to_string(),
        username,
        vless_uuid: String::new(),
        vless_opts,
    })
}

fn parse_vless_style_host(
    host_full: &str,
    credential: &str,
    proxy_type: &str,
) -> Option<ParsedProxy> {
    let (addr_part, name) = split_fragment(host_full);

    let (addr, query_str) = if let Some(q_idx) = addr_part.find('?') {
        (&addr_part[..q_idx], &addr_part[q_idx + 1..])
    } else {
        (addr_part, "")
    };

    let (server, port) = parse_host_port(addr)?;

    // Parse query params (keys and values are percent-decoded)
    let mut opts = serde_json::Map::new();
    if !query_str.is_empty() {
        for pair in query_str.split('&') {
            if let Some(eq) = pair.find('=') {
                let k = urlencoding::decode(&pair[..eq])
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| pair[..eq].to_string());
                let v = urlencoding::decode(&pair[eq + 1..])
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| pair[eq + 1..].to_string());
                opts.insert(k, serde_json::Value::String(v));
            }
        }
    }

    let vless_opts = if opts.is_empty() {
        String::new()
    } else {
        serde_json::to_string(&opts).unwrap_or_default()
    };

    let name = if name.is_empty() {
        format!("{}:{}", server, port)
    } else {
        decode_uri_component(&name)
    };

    Some(ParsedProxy {
        name,
        server,
        port,
        password: if proxy_type == "trojan" {
            credential.to_string()
        } else {
            String::new()
        },
        method: String::new(),
        plugin: String::new(),
        plugin_opts: String::new(),
        proxy_type: proxy_type.to_string(),
        username: String::new(),
        vless_uuid: if proxy_type == "vless" {
            credential.to_string()
        } else {
            String::new()
        },
        vless_opts,
    })
}

// ============================================================
// Auto-detect and batch parse
// ============================================================

/// Auto-detect protocol from a share link and parse it
pub fn parse_proxy_link(link: &str) -> Option<ParsedProxy> {
    let trimmed = link.trim();
    if trimmed.starts_with("hysteria2://") || trimmed.starts_with("hy2://") {
        parse_hysteria2_link(trimmed)
    } else if trimmed.starts_with("vmess://") {
        parse_vmess_link(trimmed)
    } else if trimmed.starts_with("trojan://") {
        parse_trojan_link(trimmed)
    } else if trimmed.starts_with("vless://") {
        parse_vless_link(trimmed)
    } else if trimmed.starts_with("ss://") {
        parse_ss_link(trimmed)
    } else if trimmed.starts_with("socks5://") || trimmed.starts_with("socks://") {
        parse_socks5_link(trimmed)
    } else if trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
        parse_http_link(trimmed)
    } else {
        None
    }
}

/// Parse a vmess:// link (v2rayN base64-JSON format) into a VLESS-style entry.
/// Stored as proxy_type "vmess" so the outbound builder can emit a sing-box
/// vmess outbound.
pub fn parse_vmess_link(link: &str) -> Option<ParsedProxy> {
    let trimmed = link.trim();
    let raw = trimmed.strip_prefix("vmess://")?;
    let decoded = try_base64_decode(raw)?;
    let obj: serde_json::Value = serde_json::from_str(&decoded).ok()?;

    let server = obj.get("add").and_then(|v| v.as_str())?.to_string();
    let port = obj
        .get("port")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
        })? as u16;
    if port == 0 {
        return None;
    }
    let uuid = obj.get("id").and_then(|v| v.as_str())?.to_string();
    if uuid.trim().is_empty() {
        return None;
    }

    let mut opts = serde_json::Map::new();
    let insert = |map: &mut serde_json::Map<String, serde_json::Value>, k: &str, v: serde_json::Value| {
        if !v.is_null() && v != serde_json::Value::String(String::new()) {
            map.insert(k.to_string(), v);
        }
    };
    insert(&mut opts, "security", obj.get("scy").or_else(|| obj.get("security")).cloned().unwrap_or(serde_json::Value::String("auto".into())));
    insert(&mut opts, "type", obj.get("net").cloned().unwrap_or(serde_json::Value::String("tcp".into())));
    insert(&mut opts, "path", obj.get("path").cloned().unwrap_or(serde_json::Value::Null));
    insert(&mut opts, "host", obj.get("host").cloned().unwrap_or(serde_json::Value::Null));
    insert(&mut opts, "sni", obj.get("sni").cloned().unwrap_or(serde_json::Value::Null));
    insert(&mut opts, "alpn", obj.get("alpn").cloned().unwrap_or(serde_json::Value::Null));
    insert(&mut opts, "flow", obj.get("flow").cloned().unwrap_or(serde_json::Value::Null));
    let tls = obj.get("tls").and_then(|v| v.as_str()).unwrap_or("");
    if !tls.is_empty() && tls != "none" {
        opts.insert("security".to_string(), serde_json::Value::String("tls".to_string()));
    }

    let name = obj
        .get("ps")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("{}:{}", server, port));

    Some(ParsedProxy {
        name,
        server,
        port,
        password: String::new(),
        method: obj
            .get("scy")
            .or_else(|| obj.get("security"))
            .and_then(|v| v.as_str())
            .unwrap_or("auto")
            .to_string(),
        plugin: String::new(),
        plugin_opts: String::new(),
        proxy_type: "vmess".to_string(),
        username: String::new(),
        vless_uuid: uuid,
        vless_opts: serde_json::to_string(&opts).unwrap_or_default(),
    })
}

/// Parse a block of text into ParsedProxy array.
/// Auto-detects protocol per line. Deduplicates by server:port.
/// Also handles base64-encoded subscription bodies (a single base64 blob
/// containing one share link per line after decoding).
pub fn parse_share_links(text: &str) -> Vec<ParsedProxy> {
    let mut results: Vec<ParsedProxy> = Vec::new();

    let push = |parsed: ParsedProxy, results: &mut Vec<ParsedProxy>| {
        let is_dup = results
            .iter()
            .any(|r| r.server == parsed.server && r.port == parsed.port);
        if !is_dup {
            results.push(parsed);
        }
    };

    let mut parsed_any = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(parsed) = parse_proxy_link(trimmed) {
            push(parsed, &mut results);
            parsed_any = true;
        }
    }

    // Not a single valid link: try decoding the whole input as base64
    // (common for subscription URLs that return a base64 node list).
    if !parsed_any {
        let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        if let Some(decoded) = try_base64_decode(&compact) {
            for line in decoded.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Some(parsed) = parse_proxy_link(trimmed) {
                    push(parsed, &mut results);
                }
            }
        }
    }

    results
}

// ============================================================
// Helpers
// ============================================================

fn split_fragment(s: &str) -> (&str, &str) {
    match s.find('#') {
        Some(idx) => (&s[..idx], &s[idx + 1..]),
        None => (s, ""),
    }
}

fn decode_uri_component(s: &str) -> String {
    urlencoding::decode(s)
        .map(|cow| cow.into_owned())
        .unwrap_or_else(|_| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_socks5() {
        let link = "socks5://127.0.0.1:1080#Test Proxy";
        let parsed = parse_proxy_link(link).expect("Should parse");
        assert_eq!(parsed.proxy_type, "socks5");
        assert_eq!(parsed.server, "127.0.0.1");
        assert_eq!(parsed.port, 1080);
        assert_eq!(parsed.name, "Test Proxy");
    }

    #[test]
    fn test_parse_ss_sip002() {
        let link = "ss://YWVzLTI1Ni1nY206dGVzdHBhc3M@example.com:8388#SS Node";
        let parsed = parse_proxy_link(link).expect("Should parse");
        assert_eq!(parsed.proxy_type, "ss");
        assert_eq!(parsed.server, "example.com");
        assert_eq!(parsed.port, 8388);
        assert_eq!(parsed.method, "aes-256-gcm");
        assert_eq!(parsed.password, "testpass");
    }

    #[test]
    fn test_parse_vless() {
        let link = "vless://my-uuid-here@server.com:443?security=reality&sni=example.com&type=grpc&serviceName=test#VLESS Node";
        let parsed = parse_proxy_link(link).expect("Should parse");
        assert_eq!(parsed.proxy_type, "vless");
        assert_eq!(parsed.vless_uuid, "my-uuid-here");
        assert_eq!(parsed.server, "server.com");
        assert_eq!(parsed.port, 443);
        assert_eq!(parsed.name, "VLESS Node");
    }

    #[test]
    fn test_parse_trojan() {
        let link = "trojan://password123@trojan.example.com:443?sni=example.com#Trojan";
        let parsed = parse_proxy_link(link).expect("Should parse");
        assert_eq!(parsed.proxy_type, "trojan");
        assert_eq!(parsed.password, "password123");
    }

    #[test]
    fn test_parse_hysteria2() {
        let link = "hysteria2://pass@node.com:443?sni=example.com&upmbps=100&downmbps=200#HY2";
        let parsed = parse_proxy_link(link).expect("Should parse");
        assert_eq!(parsed.proxy_type, "hysteria2");
        assert_eq!(parsed.server, "node.com");
        assert_eq!(parsed.port, 443);
    }

    #[test]
    fn test_parse_hysteria2_no_password_v2rayn() {
        // v2rayN exports hy2 links without @password when auth is obfs-only
        let link = "hy2://1.2.3.4:8443?sni=example.com&obfs=salamander&obfs-password=abc123&insecure=1#HY2-NoPass";
        let parsed = parse_proxy_link(link).expect("Should parse");
        assert_eq!(parsed.proxy_type, "hysteria2");
        assert_eq!(parsed.server, "1.2.3.4");
        assert_eq!(parsed.port, 8443);
        assert_eq!(parsed.password, "");
        let opts = parse_opts_map(&parsed.vless_opts);
        assert_eq!(opts.get("obfs-password").map(|s| s.as_str()), Some("abc123"));
        assert_eq!(opts.get("sni").map(|s| s.as_str()), Some("example.com"));
    }

    #[test]
    fn test_parse_hysteria2_percent_encoded_password() {
        let link = "hy2://p%40ss%3Aword@node.com:443?sni=e.com#HY2";
        let parsed = parse_proxy_link(link).expect("Should parse");
        assert_eq!(parsed.password, "p@ss:word");
    }

    #[test]
    fn test_parse_vmess() {
        let json = serde_json::json!({
            "v": "2", "ps": "VM Node", "add": "vm.example.com", "port": "443",
            "id": "3f4d5e6a-7b8c-9d0e-1f2a-3b4c5d6e7f80",
            "scy": "auto", "net": "ws", "path": "/ws", "host": "vm.example.com",
            "tls": "tls", "sni": "sni.example.com"
        })
        .to_string();
        let link = format!("vmess://{}", base64::engine::general_purpose::STANDARD.encode(json));
        let parsed = parse_proxy_link(&link).expect("Should parse");
        assert_eq!(parsed.proxy_type, "vmess");
        assert_eq!(parsed.server, "vm.example.com");
        assert_eq!(parsed.port, 443);
        assert_eq!(parsed.vless_uuid, "3f4d5e6a-7b8c-9d0e-1f2a-3b4c5d6e7f80");
        assert_eq!(parsed.name, "VM Node");
        let opts = parse_opts_map(&parsed.vless_opts);
        assert_eq!(opts.get("type").map(|s| s.as_str()), Some("ws"));
        assert_eq!(opts.get("security").map(|s| s.as_str()), Some("tls"));
    }

    #[test]
    fn test_parse_base64_subscription_body() {
        let body = "hysteria2://pass@h1.com:443?sni=x.com#H1\nvless://uuid-xyz@h2.com:443?security=reality#H2";
        let encoded = base64::engine::general_purpose::STANDARD.encode(body);
        let results = parse_share_links(&encoded);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].proxy_type, "hysteria2");
        assert_eq!(results[1].proxy_type, "vless");
    }

    fn parse_opts_map(raw: &str) -> std::collections::HashMap<String, String> {
        serde_json::from_str::<serde_json::Value>(raw)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .map(|obj| {
                obj.into_iter()
                    .map(|(k, v)| {
                        let s = match v {
                            serde_json::Value::String(s) => s,
                            other => other.to_string(),
                        };
                        (k, s)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn test_batch_import() {
        let text = "socks5://127.0.0.1:1080#Local\nss://YWVzLTI1Ni1nY206dGVzdA@example.com:8388#Remote";
        let results = parse_share_links(text);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].proxy_type, "socks5");
        assert_eq!(results[1].proxy_type, "ss");
    }
}
