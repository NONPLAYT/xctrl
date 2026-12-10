//! Rendering a user's endpoints into whatever their client speaks.

mod clash;
mod happ;
mod links;
pub mod routing;
mod xray;

use std::collections::BTreeMap;

pub use links::uri;
use serde_json::Value;

use crate::config::{Config, User};
use crate::detect::Format;

/// One connectable proxy: a user's key resolved against one node inbound.
#[derive(Clone, Debug)]
pub struct Endpoint {
    pub node: String,
    pub flag: String,
    pub suffix: Option<String>,
    pub scheme: String,
    /// Resolved IP when available, otherwise the FQDN.
    pub address: String,
    pub port: u16,
    pub uuid: String,
    pub params: BTreeMap<String, String>,
}

impl Endpoint {
    /// Node name plus suffix, e.g. `stockholm ⚡ udp`.
    pub fn name(&self) -> String {
        match &self.suffix {
            Some(suffix) => format!("{} {suffix}", self.node),
            None => self.node.clone(),
        }
    }

    /// Flag and name; doubles as the proxy name in every dialect, so it must be unique.
    pub fn label(&self) -> String {
        if self.flag.is_empty() {
            self.name()
        } else {
            format!("{} {}", self.flag, self.name())
        }
    }

    /// Protocol and transport for display, e.g. `vless · xhttp`.
    pub fn kind(&self) -> String {
        match self.param("type") {
            "" => self.scheme.clone(),
            net => format!("{} · {net}", self.scheme),
        }
    }

    pub fn param(&self, key: &str) -> &str {
        self.params.get(key).map(String::as_str).unwrap_or_default()
    }

    pub fn is_reality(&self) -> bool {
        self.param("security") == "reality"
    }

    pub fn is_tls(&self) -> bool {
        matches!(self.param("security"), "tls" | "reality")
    }

    /// Transport network; xray reads a missing `type` as tcp.
    pub fn network(&self) -> &str {
        match self.param("type") {
            "" => "tcp",
            net => net,
        }
    }

    pub fn sni(&self) -> &str {
        match self.param("sni") {
            "" => &self.address,
            sni => sni,
        }
    }

    /// The xhttp `extra` object, parsed.
    pub fn extra(&self) -> Option<Value> {
        serde_json::from_str(self.param("extra")).ok()
    }
}

/// One endpoint per inbound serving the user's group. The first of `client`
/// (app, format or platform name) with a configured fingerprint swaps the link's `fp`.
pub fn build_endpoints(
    cfg: &Config,
    user: &User,
    client: &[&str],
    address_of: impl Fn(&str) -> Option<String>,
) -> Vec<Endpoint> {
    let fp = client.iter().find_map(|c| cfg.fingerprints.get(*c));
    cfg.inbounds_for(&user.group)
        .filter_map(|(node, inbound)| {
            let mut params = inbound.link.params.clone();
            if let (Some(fp), Some(slot)) = (fp, params.get_mut("fp")) {
                slot.clone_from(fp);
            }
            Some(Endpoint {
                node: node.name.clone(),
                flag: node.flag.clone(),
                suffix: inbound.suffix.clone(),
                scheme: inbound.link.scheme.clone(),
                address: address_of(&node.name)?,
                port: inbound.link.port,
                uuid: user.uuid.clone(),
                params,
            })
        })
        .collect()
}

pub struct Rendered {
    pub body: Vec<u8>,
    pub content_type: &'static str,
}

pub fn render(cfg: &Config, format: Format, eps: &[Endpoint]) -> Rendered {
    match format {
        Format::Links => links::render(eps),
        // Incy takes its routing from the `autorouting` header instead.
        Format::Base64 | Format::Incy => links::render_base64(eps),
        Format::Happ => happ::render(
            cfg.routing
                .happ
                .as_ref()
                .map(|p| routing::profile(p, cfg.rendered_at)),
            eps,
        ),
        Format::Clash => clash::render(eps, cfg.clash.as_ref()),
        Format::Xray => xray::render(eps),
    }
}

/// Stand-in for a cut-off user, so their client shows why instead of failing silently.
pub fn blocked_endpoint(support_url: &str) -> Endpoint {
    Endpoint {
        node: format!("blocked — {support_url}"),
        flag: "⚠️".into(),
        suffix: None,
        scheme: "vless".into(),
        address: "127.0.0.1".into(),
        port: 1,
        uuid: "00000000-0000-0000-0000-000000000000".into(),
        params: BTreeMap::from([("security".to_string(), "none".to_string())]),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn params(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    /// Documentation-reserved values only: nothing here may resemble a real deployment.
    pub fn sample() -> Endpoint {
        Endpoint {
            node: "stockholm".into(),
            flag: "🇸🇪".into(),
            suffix: None,
            scheme: "vless".into(),
            address: "203.0.113.7".into(),
            port: 443,
            uuid: "00000000-0000-0000-0000-000000000001".into(),
            params: params(&[
                ("security", "reality"),
                ("sni", "example.test"),
                ("pbk", "testpbk"),
                ("sid", "testsid"),
                ("fp", "firefox"),
                ("type", "xhttp"),
                ("mode", "packet-up"),
                ("path", "/static/media"),
                (
                    "extra",
                    r#"{"xmux":{"maxConcurrency":"2-4","cMaxReuseTimes":"32-64"}}"#,
                ),
            ]),
        }
    }

    pub fn sample_hysteria() -> Endpoint {
        Endpoint {
            suffix: Some("udp".into()),
            scheme: "hysteria2".into(),
            params: params(&[
                ("sni", "example.test"),
                ("up", "50"),
                ("down", "100"),
                ("mtu", "1300"),
            ]),
            ..sample()
        }
    }

    /// The config exactly as the Nix side renders it, so a contract break fails here.
    pub(crate) fn sample_config() -> Config {
        serde_json::from_str(
            r#"{
              "support_url": "https://example.test/support",
              "sub_domain": "sub.example.test",
              "title": "relay for {user}",
              "token": "testadmintoken",
              "state_dir": "/var/lib/xctrl",
              "serve_listen": "127.0.0.1:3001",
              "agent_listen": "127.0.0.1:10086",
              "admin_listen": "127.0.0.1:10087",
              "controller_api": "http://127.0.0.1:10087",
              "mihomo": { "api": "127.0.0.1:9090", "secret": "testsecret",
                          "base": { "listeners": [ { "name": "vless-main" },
                                                   { "name": "hysteria-main" } ] } },
              "api_path": "/xctrl",
              "quota": { "reset_day": 29, "reset_hour": 1, "reset_minute": 0,
                         "reset_utc_offset_hours": 3 },
              "routing": {
                "happ": { "Name": "Test", "RouteOrder": "block-proxy-direct" },
                "incy": { "Name": "Test", "DirectSites": ["geosite:private"] }
              },
              "fingerprints": { "apple": "safari", "clash": "chrome", "flclash": "safari" },
              "app_headers": { "rabbit-hole": { "display-mode": "single" } },
              "clash": {
                "selector": "TEST",
                "auto": "auto",
                "groups": [ { "name": "TEST-UDP", "scheme": "hysteria2" } ],
                "profile": "mode: rule\nrules:\n  - MATCH,TEST"
              },
              "groups": [
                { "name": "main",    "limit": "1T"   },
                { "name": "friends", "limit": "200G" }
              ],
              "nodes": [
                {
                  "name": "stockholm", "flag": "🇸🇪", "fqdn": "stockholm.example.test",
                  "api": "http://127.0.0.1:10086",
                  "inbounds": [
                    { "group": "main", "tag": "vless-main",
                      "link": { "scheme": "vless", "port": 443,
                                "params": { "security": "reality", "type": "xhttp",
                                            "mode": "packet-up", "path": "/static/media",
                                            "fp": "firefox",
                                            "extra": "{\"xmux\":{\"maxConcurrency\":\"2-4\"}}" } } },
                    { "group": "main", "tag": "hysteria-main", "suffix": "udp",
                      "link": { "scheme": "hysteria2", "port": 443,
                                "params": { "sni": "stockholm.example.test",
                                            "up": "50", "down": "100", "mtu": "1300" } } }
                  ]
                },
                {
                  "name": "asgard", "flag": "🇳🇴", "fqdn": "asgard.example.test",
                  "inbounds": [
                    { "group": "friends", "tag": "vless-friends",
                      "link": { "scheme": "vless", "port": 443, "params": {} } }
                  ]
                }
              ],
              "users": [
                { "name": "me",    "group": "main",    "uuid": "00000000-0000-0000-0000-000000000001",
                  "sub_token": "tok-me", "admin": true },
                { "name": "buddy", "group": "friends", "uuid": "00000000-0000-0000-0000-000000000002",
                  "sub_token": "tok-buddy", "limit": "500G", "expires": "2027-03-24" },
                { "name": "guest", "group": "friends", "uuid": "00000000-0000-0000-0000-000000000003",
                  "sub_token": "tok-guest", "limit": "unlimited" }
              ],
              "node": "stockholm"
            }"#,
        )
        .expect("sample config must match the Config contract")
    }

    #[test]
    fn a_user_only_sees_nodes_of_their_group() {
        let cfg = sample_config();
        let address_of = |node: &str| Some(format!("{node}.example.test"));

        let mine = build_endpoints(&cfg, cfg.user("me").unwrap(), &[], address_of);
        assert_eq!(mine.len(), 2);
        assert_eq!(mine[0].label(), "🇸🇪 stockholm");
        assert_eq!(mine[0].kind(), "vless · xhttp");
        assert_eq!(mine[1].label(), "🇸🇪 stockholm udp");
        assert_eq!(mine[1].kind(), "hysteria2");

        let theirs = build_endpoints(&cfg, cfg.user("buddy").unwrap(), &[], address_of);
        assert_eq!(theirs.len(), 1);
        assert_eq!(theirs[0].node, "asgard");

        assert!(build_endpoints(&cfg, cfg.user("me").unwrap(), &[], |_| None).is_empty());
    }

    #[test]
    fn the_client_picks_the_fingerprint_where_a_link_has_one() {
        let cfg = sample_config();
        let me = cfg.user("me").unwrap();
        let fp = |client: &[&str]| {
            build_endpoints(&cfg, me, client, |n| Some(n.into()))
                .iter()
                .map(|ep| ep.param("fp").to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(fp(&["happ", "happ", "apple"]), ["safari", ""]);
        // The app beats the format, which beats the platform.
        assert_eq!(fp(&["flclash", "clash", ""]), ["safari", ""]);
        assert_eq!(fp(&["mihomo", "clash", "apple"]), ["chrome", ""]);
        assert_eq!(fp(&[]), ["firefox", ""]);
    }

    #[test]
    fn limits_resolve_user_then_group_then_unlimited() {
        let cfg = sample_config();
        assert_eq!(cfg.limit_of(cfg.user("buddy").unwrap()), Some(500 << 30));
        assert_eq!(cfg.limit_of(cfg.user("me").unwrap()), Some(1 << 40));
        assert_eq!(cfg.limit_of(cfg.user("guest").unwrap()), None);
    }
}
