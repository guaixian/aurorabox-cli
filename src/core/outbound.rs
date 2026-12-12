use serde_json::{json, Value};

use crate::db::models::ProxyServer;

/// Build a sing-box outbound JSON object from a ProxyServer DB record.
/// This is a direct port of `buildOutboundJSON` from the TypeScript frontend.
pub fn build_outbound(server: &ProxyServer) -> anyhow::Result<Value> {
    let ptype = server.proxy_type.as_str();
    let tag = format!("{}-{}", ptype, &server.identifier[..server.identifier.len().min(8)]);

    let mut base = json!({
        "tag": tag,
        "server": server.server_address,
        "server_port": server.server_port,
        "domain_resolver": "system",
    });

    match ptype {
        "hysteria2" => {
            base["type"] = json!("hysteria2");
            base["password"] = json!(server.password);

            let opts = parse_opts(&server.vless_opts);
            let sni = opts
                .get("sni")
                .cloned()
                .unwrap_or_else(|| server.server_address.clone());

            let insecure = opts
                .get("insecure")
                .map(|v| v == "1" || v == "true")
                .or_else(|| opts.get("allowInsecure").map(|v| v == "1" || v == "true"))
                .unwrap_or(false);

            base["tls"] = json!({
                "enabled": true,
                "server_name": sni,
                "insecure": insecure
            });

            // obfs: salamander with obfs-password (v2rayN style) or plain "obfs" key
            let obfs_type = opts.get("obfs").cloned().unwrap_or_default();
            if !obfs_type.is_empty() && obfs_type != "none" {
                if let Some(obfs_pw) = opts
                    .get("obfs-password")
                    .or_else(|| opts.get("obfsPassword"))
                    .or_else(|| opts.get("obfs_password"))
                {
                    base["obfs"] = json!({
                        "type": obfs_type,
                        "password": obfs_pw
                    });
                }
            }

            // up_mbps / down_mbps
            if let Some(up) = opts.get("upmbps").or_else(|| opts.get("up")).and_then(|v| v.parse::<u32>().ok()) {
                base["up_mbps"] = json!(up);
            }
            if let Some(down) = opts.get("downmbps").or_else(|| opts.get("down")).and_then(|v| v.parse::<u32>().ok()) {
                base["down_mbps"] = json!(down);
            }

            // ECH config (v2rayN `ech=` is raw base64; sing-box expects PEM)
            if let Some(ech) = opts.get("ech") {
                if !ech.is_empty() {
                    let pem = wrap_ech_pem(ech);
                    if let Some(tls_obj) = base["tls"].as_object_mut() {
                        tls_obj.insert("ech".to_string(), json!({ "enabled": true, "config": pem }));
                    }
                }
            }
        }

        "vmess" => {
            base["type"] = json!("vmess");
            base["uuid"] = json!(server.vless_uuid);
            base["security"] = json!(if server.encryption_method.is_empty() {
                "auto".to_string()
            } else {
                server.encryption_method.clone()
            });
            base["alter_id"] = json!(0);

            let opts = parse_opts(&server.vless_opts);
            apply_tls_and_transport(&mut base, &opts, &server.server_address);
        }

        "vless" => {
            base["type"] = json!("vless");
            base["uuid"] = json!(server.vless_uuid);

            let opts = parse_opts(&server.vless_opts);
            let sec = opts.get("security").map(|s| s.as_str()).unwrap_or("none");

            if sec != "none" && !sec.is_empty() {
                let sni = opts
                    .get("sni")
                    .cloned()
                    .unwrap_or_else(|| server.server_address.clone());
                let mut tls = json!({
                    "enabled": true,
                    "server_name": sni
                });

                if sec == "reality" {
                    tls["reality"] = json!({
                        "enabled": true,
                        "public_key": opts.get("publicKey").or_else(|| opts.get("pbk")).cloned().unwrap_or_default(),
                        "short_id": opts.get("shortId").or_else(|| opts.get("sid")).cloned().unwrap_or_default()
                    });
                    // Reality REQUIRES uTLS. Default to the "chrome" fingerprint
                    // when the link doesn't specify one.
                    let fp = opts
                        .get("fp")
                        .or_else(|| opts.get("fingerprint"))
                        .filter(|s| !s.is_empty())
                        .cloned()
                        .unwrap_or_else(|| "chrome".to_string());
                    tls["utls"] = json!({ "enabled": true, "fingerprint": fp });
                } else if let Some(fp) = opts.get("fp").or_else(|| opts.get("fingerprint")) {
                    if !fp.is_empty() {
                        tls["utls"] = json!({ "enabled": true, "fingerprint": fp });
                    }
                }

                let insecure = opts
                    .get("insecure")
                    .or_else(|| opts.get("allowInsecure"))
                    .map(|v| v == "1" || v == "true")
                    .unwrap_or(false);
                if insecure {
                    tls["insecure"] = json!(true);
                }

                base["tls"] = tls;
            }

            if let Some(flow) = opts.get("flow") {
                if !flow.is_empty() {
                    base["flow"] = json!(flow);
                }
            }

            apply_transport(&mut base, &opts);
        }

        "trojan" => {
            base["type"] = json!("trojan");
            base["password"] = json!(server.password);

            let opts = parse_opts(&server.vless_opts);
            let sec = opts.get("security").map(|s| s.as_str()).unwrap_or("tls");
            // trojan defaults to TLS
            if sec != "none" {
                let sni = opts
                    .get("sni")
                    .cloned()
                    .unwrap_or_else(|| server.server_address.clone());
                let insecure = opts
                    .get("insecure")
                    .or_else(|| opts.get("allowInsecure"))
                    .map(|v| v == "1" || v == "true")
                    .unwrap_or(false);
                base["tls"] = json!({
                    "enabled": true,
                    "server_name": sni,
                    "insecure": insecure
                });
            }
            apply_transport(&mut base, &opts);
        }

        "socks5" => {
            base["type"] = json!("socks");
            base["version"] = json!("5");
            if !server.username.is_empty() {
                base["username"] = json!(server.username);
            }
            if !server.password.is_empty() {
                base["password"] = json!(server.password);
            }
        }

        "http" => {
            base["type"] = json!("http");
            if !server.username.is_empty() {
                base["username"] = json!(server.username);
            }
            if !server.password.is_empty() {
                base["password"] = json!(server.password);
            }
        }

        // Default: shadowsocks
        _ => {
            base["type"] = json!("shadowsocks");
            base["method"] = json!(server.encryption_method);
            base["password"] = json!(server.password);

            // Plugin support
            if !server.plugin.is_empty() {
                base["plugin"] = json!(server.plugin);
                if !server.plugin_opts.is_empty() {
                    base["plugin_opts"] = json!(server.plugin_opts);
                }
            }
        }
    }

    Ok(base)
}

/// Apply TLS + transport for vmess (security defaults to tls when sni present).
fn apply_tls_and_transport(base: &mut Value, opts: &std::collections::HashMap<String, String>, server_addr: &str) {
    let sec = opts.get("security").map(|s| s.as_str()).unwrap_or("");
    let sni = opts.get("sni").cloned().unwrap_or_default();
    if sec == "tls" || (!sni.is_empty() && sec != "none") {
        base["tls"] = json!({
            "enabled": true,
            "server_name": if sni.is_empty() { server_addr.to_string() } else { sni }
        });
    }
    apply_transport(base, opts);
}

/// Apply transport options (ws/grpc/http2/httpupgrade) to an outbound.
fn apply_transport(base: &mut Value, opts: &std::collections::HashMap<String, String>) {
    if let Some(transport_type) = opts.get("type") {
        if !transport_type.is_empty() && transport_type != "tcp" {
            let mut transport = json!({ "type": transport_type });
            if let Some(path) = opts.get("path") {
                if !path.is_empty() {
                    transport["path"] = json!(path);
                }
            }
            let host = opts
                .get("host")
                .or_else(|| opts.get("sni"))
                .cloned()
                .unwrap_or_default();
            if !host.is_empty() {
                match transport_type.as_str() {
                    "ws" | "httpupgrade" => {
                        transport["headers"] = json!({ "Host": host });
                    }
                    _ => {
                        transport["host"] = json!([host]);
                    }
                }
            }
            if let Some(service_name) = opts.get("serviceName") {
                if !service_name.is_empty() {
                    transport["service_name"] = json!(service_name);
                }
            }
            base["transport"] = transport;
        }
    }
}

/// Wrap a raw base64 ECH config list into a PEM block
/// (sing-box requires `-----BEGIN ECH CONFIGS-----` PEM format).
fn wrap_ech_pem(raw_b64: &str) -> String {
    use base64::Engine as _;
    let normalized = raw_b64.replace('-', "+").replace('_', "/");
    let padded = match normalized.len() % 4 {
        0 => normalized,
        n => normalized + &"=".repeat(4 - n),
    };
    let der = base64::engine::general_purpose::STANDARD.decode(&padded).unwrap_or_default();
    let mut b64_out = base64::engine::general_purpose::STANDARD.encode(&der);
    // wrap at 64 chars
    let mut wrapped = String::with_capacity(b64_out.len() + b64_out.len() / 64 + 64);
    wrapped.push_str("-----BEGIN ECH CONFIGS-----\n");
    while b64_out.len() > 64 {
        let (head, tail) = b64_out.split_at(64);
        wrapped.push_str(head);
        wrapped.push('\n');
        b64_out = tail.to_string();
    }
    wrapped.push_str(&b64_out);
    wrapped.push_str("\n-----END ECH CONFIGS-----");
    wrapped
}

/// Parse vless_opts JSON string into a key-value map
fn parse_opts(raw: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    if raw.is_empty() {
        return map;
    }
    if let Ok(obj) = serde_json::from_str::<Value>(raw) {
        if let Some(obj_map) = obj.as_object() {
            for (k, v) in obj_map {
                map.insert(k.clone(), match v {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    Value::Bool(b) => b.to_string(),
                    _ => v.to_string(),
                });
            }
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hy2_server(opts: &str) -> ProxyServer {
        let now = chrono::Utc::now().timestamp();
        ProxyServer {
            id: 0,
            identifier: "hy2test01".to_string(),
            name: "hy2-master".to_string(),
            server_address: "vps.joywiki.cc".to_string(),
            server_port: 32319,
            password: "37b2qgfimrxxoast".to_string(),
            encryption_method: String::new(),
            plugin: String::new(),
            plugin_opts: String::new(),
            is_active: 0,
            created_at: now,
            updated_at: now,
            proxy_type: "hysteria2".to_string(),
            username: String::new(),
            vless_uuid: String::new(),
            vless_opts: opts.to_string(),
        }
    }

    #[test]
    fn test_hy2_outbound_with_obfs() {
        let opts = r#"{"sni":"vps.joywiki.cc","obfs":"salamander","obfs-password":"kre6eglpz912lvhh"}"#;
        let ob = build_outbound(&hy2_server(opts)).unwrap();
        assert_eq!(ob["type"], "hysteria2");
        assert_eq!(ob["password"], "37b2qgfimrxxoast");
        assert_eq!(ob["server_port"], 32319);
        assert_eq!(ob["tls"]["server_name"], "vps.joywiki.cc");
        assert_eq!(ob["obfs"]["type"], "salamander");
        assert_eq!(ob["obfs"]["password"], "kre6eglpz912lvhh");
    }

    #[test]
    fn test_hy2_outbound_no_obfs_password_key() {
        // plain "obfs" only — must NOT emit an obfs block without password
        let opts = r#"{"sni":"x.com","obfs":"salamander"}"#;
        let ob = build_outbound(&hy2_server(opts)).unwrap();
        assert!(ob.get("obfs").is_none() || ob["obfs"].get("password").is_some());
    }

    #[test]
    fn test_hy2_outbound_ech_and_insecure() {
        let opts = r#"{"sni":"vps.joywiki.cc","insecure":"1","ech":"AAAB"}"#;
        let ob = build_outbound(&hy2_server(opts)).unwrap();
        assert_eq!(ob["tls"]["insecure"], true);
        assert_eq!(ob["tls"]["ech"]["enabled"], true);
    }

    #[test]
    fn test_vmess_outbound_ws_tls() {
        let now = chrono::Utc::now().timestamp();
        let server = ProxyServer {
            id: 0,
            identifier: "vmtest001".to_string(),
            name: "vm".to_string(),
            server_address: "vm.example.com".to_string(),
            server_port: 443,
            password: String::new(),
            encryption_method: "auto".to_string(),
            plugin: String::new(),
            plugin_opts: String::new(),
            is_active: 0,
            created_at: now,
            updated_at: now,
            proxy_type: "vmess".to_string(),
            username: String::new(),
            vless_uuid: "uuid-1".to_string(),
            vless_opts: r#"{"type":"ws","path":"/ws","host":"vm.example.com","security":"tls","sni":"sni.example.com"}"#.to_string(),
        };
        let ob = build_outbound(&server).unwrap();
        assert_eq!(ob["type"], "vmess");
        assert_eq!(ob["uuid"], "uuid-1");
        assert_eq!(ob["security"], "auto");
        assert_eq!(ob["tls"]["enabled"], true);
        assert_eq!(ob["transport"]["type"], "ws");
        assert_eq!(ob["transport"]["headers"]["Host"], "vm.example.com");
    }

    #[test]
    fn test_trojan_outbound_default_tls() {
        let now = chrono::Utc::now().timestamp();
        let server = ProxyServer {
            id: 0,
            identifier: "tjtest001".to_string(),
            name: "tj".to_string(),
            server_address: "tj.example.com".to_string(),
            server_port: 443,
            password: "pw".to_string(),
            encryption_method: String::new(),
            plugin: String::new(),
            plugin_opts: String::new(),
            is_active: 0,
            created_at: now,
            updated_at: now,
            proxy_type: "trojan".to_string(),
            username: String::new(),
            vless_uuid: String::new(),
            vless_opts: String::new(),
        };
        let ob = build_outbound(&server).unwrap();
        assert_eq!(ob["type"], "trojan");
        assert_eq!(ob["tls"]["enabled"], true);
        assert_eq!(ob["tls"]["server_name"], "tj.example.com");
    }
}
