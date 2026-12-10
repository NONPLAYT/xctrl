use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::{Client, Method, RequestBuilder, StatusCode};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::config;

/// Who may use one listener, named after the inbound tag it carries.
pub struct Roster<'a> {
    pub tag: &'a str,
    pub scheme: &'a str,
    /// Username and uuid; the uuid doubles as the hysteria2 password.
    pub users: Vec<(&'a str, &'a str)>,
}

#[derive(Deserialize)]
pub struct Connection {
    pub id: String,
    pub upload: u64,
    pub download: u64,
    pub metadata: Metadata,
}

#[derive(Deserialize)]
pub struct Metadata {
    #[serde(rename = "inboundName", default)]
    pub inbound: String,
    #[serde(rename = "inboundUser", default)]
    pub user: String,
}

#[derive(Deserialize)]
struct Snapshot {
    // Go encodes an empty slice as null.
    connections: Option<Vec<Connection>>,
}

#[derive(Clone)]
pub struct Mihomo {
    client: Client,
    api: String,
    secret: String,
}

impl Mihomo {
    pub fn new(cfg: &config::Mihomo) -> Result<Self> {
        Ok(Self {
            client: Client::builder().timeout(Duration::from_secs(10)).build()?,
            api: format!("http://{}", cfg.api.trim_end_matches('/')),
            secret: cfg.secret.clone(),
        })
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.api))
            .bearer_auth(&self.secret)
    }

    pub async fn alive(&self) -> bool {
        self.request(Method::GET, "/version")
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
    }

    /// Whether mihomo still runs the config `render` named `marker`.
    pub async fn runs(&self, marker: &str) -> Result<bool> {
        let r = self
            .request(Method::GET, &format!("/proxies/{marker}"))
            .send()
            .await
            .context("query mihomo proxies")?;
        match r.status() {
            StatusCode::NOT_FOUND => Ok(false),
            s if s.is_success() => Ok(true),
            s => bail!("mihomo answered {s} for proxy {marker}"),
        }
    }

    /// Replaces the running config; `force` keeps listeners whose settings did not change.
    pub async fn apply(&self, config: &Value) -> Result<()> {
        let body = json!({ "payload": serde_json::to_string(config)? });
        let r = self
            .request(Method::PUT, "/configs?force=true")
            .json(&body)
            .send()
            .await
            .context("push config to mihomo")?;
        let status = r.status();
        if status.is_success() {
            return Ok(());
        }
        let text = r.text().await.unwrap_or_default();
        bail!("mihomo rejected the config ({status}): {text}")
    }

    pub async fn connections(&self) -> Result<Vec<Connection>> {
        let snapshot: Snapshot = self
            .request(Method::GET, "/connections")
            .send()
            .await
            .context("list mihomo connections")?
            .error_for_status()?
            .json()
            .await
            .context("parse mihomo connections")?;
        Ok(snapshot.connections.unwrap_or_default())
    }

    pub async fn close(&self, id: &str) -> Result<()> {
        self.request(Method::DELETE, &format!("/connections/{id}"))
            .send()
            .await
            .with_context(|| format!("close connection {id}"))?
            .error_for_status()?;
        Ok(())
    }
}

/// The base config with every roster's users filled in, plus the marker that names it.
pub fn render(base: &Value, rosters: &[Roster]) -> Result<(String, Value)> {
    let mut config = base.clone();
    let listeners = config
        .get_mut("listeners")
        .and_then(Value::as_array_mut)
        .context("mihomo base config has no listeners")?;
    for roster in rosters {
        let listener = listeners
            .iter_mut()
            .find(|l| l["name"] == roster.tag)
            .with_context(|| format!("mihomo base config has no listener {}", roster.tag))?;
        listener["users"] = users(roster)?;
    }

    let mut hasher = DefaultHasher::new();
    serde_json::to_string(&config)?.hash(&mut hasher);
    let marker = format!("xctrl-{:016x}", hasher.finish());

    // mihomo cannot list a listener's users, so an unused proxy named after the
    // rendered config is how a later sync tells it was restarted or reloaded.
    config
        .as_object_mut()
        .context("mihomo base config is not an object")?
        .entry("proxies")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .context("mihomo base config proxies is not a list")?
        .push(json!({ "name": marker, "type": "direct" }));
    Ok((marker, config))
}

fn users(roster: &Roster) -> Result<Value> {
    Ok(match roster.scheme {
        "vless" => roster
            .users
            .iter()
            .map(|(name, uuid)| json!({ "username": name, "uuid": uuid }))
            .collect(),
        "hysteria2" => Value::Object(
            roster
                .users
                .iter()
                .map(|(name, uuid)| (name.to_string(), json!(uuid)))
                .collect::<Map<_, _>>(),
        ),
        other => bail!("no mihomo user format known for scheme {other}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Value {
        json!({
            "rules": ["MATCH,DIRECT"],
            "listeners": [
                { "name": "vless-main", "type": "vless", "port": 443 },
                { "name": "hysteria-main", "type": "hysteria2", "port": 443 }
            ]
        })
    }

    fn rosters<'a>(users: Vec<(&'a str, &'a str)>) -> Vec<Roster<'a>> {
        vec![
            Roster {
                tag: "vless-main",
                scheme: "vless",
                users: users.clone(),
            },
            Roster {
                tag: "hysteria-main",
                scheme: "hysteria2",
                users,
            },
        ]
    }

    #[test]
    fn each_listener_gets_users_in_its_own_shape() {
        let (_, config) = render(&base(), &rosters(vec![("me", "uuid-1")])).unwrap();
        assert_eq!(
            config["listeners"][0]["users"],
            json!([{ "username": "me", "uuid": "uuid-1" }])
        );
        assert_eq!(config["listeners"][1]["users"], json!({ "me": "uuid-1" }));
    }

    #[test]
    fn the_marker_changes_with_the_roster_and_is_shipped_as_a_proxy() {
        let (a, config) = render(&base(), &rosters(vec![("me", "uuid-1")])).unwrap();
        let (b, _) = render(&base(), &rosters(vec![])).unwrap();
        let (again, _) = render(&base(), &rosters(vec![("me", "uuid-1")])).unwrap();
        assert_ne!(a, b);
        assert_eq!(a, again);
        assert_eq!(config["proxies"][0]["name"], a.as_str());
    }

    #[test]
    fn a_tag_without_a_listener_is_an_error_not_a_silent_skip() {
        let mut r = rosters(vec![]);
        r[0].tag = "vless-other";
        assert!(render(&base(), &r).is_err());
    }
}
