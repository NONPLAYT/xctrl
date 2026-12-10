use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};
use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Map, Value};

/// The contract with the operator's flake, rendered whole by Nix.
#[derive(Clone, Deserialize)]
pub struct Config {
    pub support_url: String,
    pub sub_domain: String,
    /// Profile name clients display; `{user}` stands in for the username.
    pub title: String,
    /// Shared bearer token guarding every agent and admin endpoint.
    pub token: String,
    /// The node this host runs, if any.
    #[serde(default)]
    pub node: Option<String>,
    pub state_dir: PathBuf,
    pub serve_listen: String,
    pub agent_listen: String,
    pub admin_listen: String,
    pub controller_api: String,
    /// The local mihomo, set only on a node.
    #[serde(default)]
    pub mihomo: Option<Mihomo>,
    /// Where the agent API hangs off a node's public vhost.
    pub api_path: String,
    pub quota: Quota,
    #[serde(default)]
    pub routing: Routing,
    /// uTLS fingerprint per client platform, overriding a link's `fp`.
    #[serde(default)]
    pub fingerprints: BTreeMap<String, String>,
    #[serde(default)]
    pub clash: Option<ClashProfile>,
    /// Extra subscription response headers per app, as `detect::app` names it.
    #[serde(default)]
    pub app_headers: BTreeMap<String, BTreeMap<String, String>>,
    pub groups: Vec<Group>,
    pub nodes: Vec<Node>,
    pub users: Vec<User>,
    /// When the config was rendered; stamps `LastUpdated` on routing profiles.
    #[serde(skip)]
    pub rendered_at: i64,
}

#[derive(Clone, Deserialize)]
pub struct Mihomo {
    /// The external controller, `host:port`.
    pub api: String,
    pub secret: String,
    /// The whole config minus users; each listener is named after its inbound tag.
    pub base: Value,
}

/// Routing profiles in the Happ/Incy schema, one per client.
#[derive(Clone, Default, Deserialize)]
pub struct Routing {
    #[serde(default)]
    pub happ: Option<Map<String, Value>>,
    #[serde(default)]
    pub incy: Option<Map<String, Value>>,
}

#[derive(Clone, Deserialize)]
pub struct ClashProfile {
    /// Selector the profile's rules point at.
    pub selector: String,
    /// url-test group offered first inside the selector.
    #[serde(default)]
    pub auto: Option<String>,
    /// Extra selectors holding only the endpoints of one scheme.
    #[serde(default)]
    pub groups: Vec<ClashGroup>,
    pub profile: String,
}

#[derive(Clone, Deserialize)]
pub struct ClashGroup {
    pub name: String,
    pub scheme: String,
}

/// A tenant: its own inbounds, reality keys and default quota.
#[derive(Clone, Deserialize)]
pub struct Group {
    pub name: String,
    #[serde(default)]
    pub limit: Option<Limit>,
}

#[derive(Clone, Deserialize)]
pub struct Node {
    pub name: String,
    pub flag: String,
    pub fqdn: String,
    /// Direct agent URL, set only for the node running on this very host.
    #[serde(default)]
    pub api: Option<String>,
    pub inbounds: Vec<Inbound>,
}

/// One mihomo listener, dedicated to exactly one group.
#[derive(Clone, Deserialize)]
pub struct Inbound {
    pub group: String,
    pub tag: String,
    /// Appended to the label so two inbounds of one node stay apart in a client.
    #[serde(default)]
    pub suffix: Option<String>,
    pub link: Link,
}

#[derive(Clone, Deserialize)]
pub struct Link {
    pub scheme: String,
    pub port: u16,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
}

#[derive(Clone, Deserialize)]
pub struct User {
    pub name: String,
    pub group: String,
    pub uuid: String,
    pub sub_token: String,
    /// Absent inherits the group default; `"unlimited"` opts out of it.
    #[serde(default)]
    pub limit: Option<Limit>,
    /// Last day the account works, in the quota offset.
    #[serde(default)]
    pub expires: Option<NaiveDate>,
    #[serde(default)]
    pub admin: bool,
}

/// Monthly reset at a fixed UTC offset, so every host agrees on the boundary.
#[derive(Clone, Deserialize)]
pub struct Quota {
    /// Day of month, clamped to the last day of shorter months.
    pub reset_day: u32,
    pub reset_hour: u32,
    pub reset_minute: u32,
    pub reset_utc_offset_hours: i32,
}

#[derive(Clone, Copy)]
pub enum Limit {
    Unlimited,
    Bytes(u64),
}

impl Config {
    pub fn user(&self, name: &str) -> Option<&User> {
        self.users.iter().find(|u| u.name == name)
    }

    pub fn user_by_token(&self, token: &str) -> Option<&User> {
        self.users.iter().find(|u| u.sub_token == token)
    }

    pub fn local(&self) -> Result<&Node> {
        let node = self.node.as_deref().context("config has no node")?;
        self.nodes
            .iter()
            .find(|n| n.name == node)
            .with_context(|| format!("no node entry for {node}"))
    }

    /// Own limit, else the group default, else unlimited.
    pub fn limit_of(&self, user: &User) -> Option<u64> {
        let group = || self.groups.iter().find(|g| g.name == user.group)?.limit;
        match user.limit.or_else(group)? {
            Limit::Unlimited => None,
            Limit::Bytes(n) => Some(n),
        }
    }

    pub fn users_of(&self, group: &str) -> impl Iterator<Item = &User> {
        self.users.iter().filter(move |u| u.group == group)
    }

    pub fn inbounds_for(&self, group: &str) -> impl Iterator<Item = (&Node, &Inbound)> {
        self.nodes.iter().flat_map(move |n| {
            n.inbounds
                .iter()
                .filter(move |i| i.group == group)
                .map(move |i| (n, i))
        })
    }
}

pub fn load(path: &str) -> Result<Config> {
    let data = std::fs::read(path).with_context(|| format!("read config {path}"))?;
    let mut cfg: Config =
        serde_json::from_slice(&data).with_context(|| format!("parse config {path}"))?;
    cfg.rendered_at = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64);
    Ok(cfg)
}

impl<'de> Deserialize<'de> for Limit {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Num(u64),
            Text(String),
        }
        match Repr::deserialize(d)? {
            Repr::Num(n) => Ok(Limit::Bytes(n)),
            Repr::Text(s) if s == "unlimited" => Ok(Limit::Unlimited),
            Repr::Text(s) => parse_size(&s)
                .map(Limit::Bytes)
                .map_err(serde::de::Error::custom),
        }
    }
}

/// `1024`, `512M`, `1.5T`: binary units.
pub fn parse_size(s: &str) -> Result<u64, String> {
    let s = s.trim();
    let (num, shift) = match s.chars().last().map(|c| c.to_ascii_uppercase()) {
        Some('K') => (&s[..s.len() - 1], 10),
        Some('M') => (&s[..s.len() - 1], 20),
        Some('G') => (&s[..s.len() - 1], 30),
        Some('T') => (&s[..s.len() - 1], 40),
        Some('0'..='9') => (s, 0),
        _ => return Err(format!("bad size {s:?}")),
    };
    let value: f64 = num.trim().parse().map_err(|_| format!("bad size {s:?}"))?;
    if value < 0.0 {
        return Err(format!("negative size {s:?}"));
    }
    Ok((value * (1u64 << shift) as f64) as u64)
}

#[cfg(test)]
mod tests {
    use super::{Limit, parse_size};

    #[test]
    fn parses_binary_units() {
        assert_eq!(parse_size("1024").unwrap(), 1024);
        assert_eq!(parse_size("200G").unwrap(), 200 * (1 << 30));
        assert_eq!(parse_size("1.5T").unwrap(), 1649267441664);
        assert!(parse_size("").is_err());
        assert!(parse_size("12X").is_err());
    }

    #[test]
    fn a_user_limit_can_opt_out_of_the_group_default() {
        let parse = |s: &str| serde_json::from_str::<Limit>(s).unwrap();
        assert!(matches!(parse(r#""unlimited""#), Limit::Unlimited));
        assert!(matches!(parse(r#""150G""#), Limit::Bytes(n) if n == 150 * (1 << 30)));
    }
}
