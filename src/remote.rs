use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use reqwest::{Client, Method, Response, StatusCode};

use crate::config::{Config, Node};
use crate::state::Usage;

const DOH: &[&str] = &["https://1.1.1.1/dns-query", "https://8.8.8.8/resolve"];

const RESTART_WAIT: Duration = Duration::from_secs(30);

pub fn client() -> Result<Client> {
    Ok(Client::builder().timeout(Duration::from_secs(10)).build()?)
}

/// The local node directly, the rest under `api_path` on their cover vhost.
fn url(node: &Node, api_path: &str, path: &str) -> String {
    match &node.api {
        Some(base) => format!("{}{path}", base.trim_end_matches('/')),
        None => format!(
            "https://{}{}{path}",
            node.fqdn,
            api_path.trim_end_matches('/')
        ),
    }
}

pub async fn request(
    client: &Client,
    cfg: &Config,
    node: &Node,
    method: Method,
    path: &str,
    body: Option<String>,
) -> Result<Response> {
    let mut req = client
        .request(method, url(node, &cfg.api_path, path))
        .bearer_auth(&cfg.token);
    if let Some(b) = body {
        req = req.body(b).header("content-type", "application/json");
    }
    req.send()
        .await
        .with_context(|| format!("reaching {}", node.name))
}

pub async fn post_json<T: serde::Serialize>(
    client: &Client,
    cfg: &Config,
    node: &Node,
    path: &str,
    body: &T,
) -> Result<()> {
    let payload = serde_json::to_string(body)?;
    let r = request(client, cfg, node, Method::POST, path, Some(payload)).await?;
    let status = r.status();
    if status.is_success() {
        return Ok(());
    }
    let text = r.text().await.unwrap_or_default();
    anyhow::bail!("{} returned {status}: {text}", node.name)
}

pub async fn fetch_usage(client: &Client, cfg: &Config, node: &Node) -> Result<Usage> {
    let r = request(client, cfg, node, Method::GET, "/traffic", None).await?;
    Ok(r.error_for_status()?.json().await?)
}

pub async fn is_up(client: &Client, cfg: &Config, node: &Node) -> bool {
    matches!(
        request(client, cfg, node, Method::GET, "/health", None).await,
        Ok(r) if r.status().is_success()
    )
}

/// Which run of the agent answers, whether or not its mihomo is alive.
async fn instance(client: &Client, cfg: &Config, node: &Node) -> Result<String> {
    let r = request(client, cfg, node, Method::GET, "/health", None).await?;
    let status = r.status();
    anyhow::ensure!(
        status.is_success() || status == StatusCode::SERVICE_UNAVAILABLE,
        "{} returned {status}",
        node.name
    );
    Ok(r.text().await?)
}

/// Restarts mihomo and the agent on a node and waits until users are back on it.
pub async fn restart(client: &Client, cfg: &Config, node: &Node) -> Result<()> {
    let before = instance(client, cfg, node).await?;
    let r = request(client, cfg, node, Method::POST, "/restart", None).await?;
    let status = r.status();
    anyhow::ensure!(status.is_success(), "{} returned {status}", node.name);

    let deadline = Instant::now() + RESTART_WAIT;
    let mut last = anyhow::anyhow!("the agent never restarted");
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_secs(1)).await;
        // A proxy in front answers for a dead agent, but never with a new instance and a sync.
        match instance(client, cfg, node).await {
            Ok(now) if now == before => continue,
            Ok(_) => {}
            Err(e) => {
                last = e;
                continue;
            }
        }
        match request(client, cfg, node, Method::POST, "/sync", None).await {
            Ok(r) if r.status().is_success() => return Ok(()),
            Ok(r) => last = anyhow::anyhow!("sync returned {}", r.status()),
            Err(e) => last = e,
        }
    }
    Err(last.context(format!("not back after {}s", RESTART_WAIT.as_secs())))
}

/// An A record over DoH, trying each resolver in turn.
pub async fn doh_resolve(client: &Client, name: &str) -> Result<String> {
    let mut last = None;
    for base in DOH {
        let attempt = async {
            let r = client
                .get(format!("{base}?name={name}&type=A"))
                .header("accept", "application/dns-json")
                .send()
                .await?
                .error_for_status()?;
            let v: serde_json::Value = r.json().await?;
            v["Answer"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|a| a["type"].as_i64() == Some(1))
                .filter_map(|a| a["data"].as_str())
                .next()
                .map(str::to_string)
                .context("no A records")
        }
        .await;
        match attempt {
            Ok(ip) => return Ok(ip),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("no resolvers configured")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(api: Option<&str>) -> Node {
        serde_json::from_value(serde_json::json!({
            "name": "asgard", "flag": "", "fqdn": "asgard.example.test",
            "api": api, "inbounds": []
        }))
        .unwrap()
    }

    #[test]
    fn only_a_remote_node_is_reached_under_the_api_path() {
        assert_eq!(
            url(&node(None), "/xctrl", "/traffic"),
            "https://asgard.example.test/xctrl/traffic"
        );
        assert_eq!(
            url(&node(Some("http://127.0.0.1:10086")), "/xctrl", "/traffic"),
            "http://127.0.0.1:10086/traffic"
        );
    }
}
