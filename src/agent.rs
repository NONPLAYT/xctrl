//! The node agent: keeps the local mihomo's users matching the config minus the
//! cut-off set the controller pushes, and meters their traffic.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, RwLock};
use tokio::time::{Instant, MissedTickBehavior};

use crate::config::{Config, Inbound};
use crate::mihomo::{Connection, Mihomo, Roster};
use crate::state::{self, Traffic, Usage};

const COLLECT: Duration = Duration::from_secs(60);
/// A restarted mihomo has no users until the next sync, so this bounds the outage.
const SYNC: Duration = Duration::from_secs(2);
/// mihomo only reports open connections, so whatever a connection moves
/// between its last poll and its close is never counted.
const METER: Duration = Duration::from_secs(1);
/// Collecting writes the running total to disk, so back-to-back polls are debounced.
const DEBOUNCE: Duration = Duration::from_secs(3);
/// A user who moved bytes within this window counts as online.
const ONLINE_TTL: u64 = 180;
const CUT_OFF_FILE: &str = "cutoff.json";
const USAGE_FILE: &str = "usage.json";
/// Writing this asks systemd (a path unit in the flake) to restart mihomo and the agent.
const RESTART_FILE: &str = "restart";

struct Agent {
    cfg: Config,
    node: String,
    inbounds: Vec<Inbound>,
    mihomo: Mihomo,
    base: serde_json::Value,
    cut_off: RwLock<BTreeSet<String>>,
    usage: RwLock<Usage>,
    meter: Mutex<Meter>,
    gate: Mutex<Option<Instant>>,
    /// Serialises syncs, so one that read an older cut-off set cannot apply last.
    syncing: Mutex<()>,
    /// Differs between runs of the agent; how the controller sees a restart happen.
    instance: String,
}

#[derive(Default)]
struct Meter {
    /// Bytes each open connection had at the last poll, by connection id;
    /// `None` until the first poll of an agent without saved state.
    open: Option<HashMap<String, Traffic>>,
    /// Bytes metered since the last collect, by user.
    pending: BTreeMap<String, Traffic>,
}

/// `usage.json`. Connections outlive the agent, so the totals are saved with how
/// far into each one they reach.
#[derive(Default, Serialize, Deserialize)]
struct Saved {
    #[serde(flatten)]
    usage: Usage,
    #[serde(default)]
    open: Option<HashMap<String, Traffic>>,
}

impl Meter {
    /// Adds what the connections moved since the last poll and returns the id
    /// and user of those whose user may no longer be there.
    fn observe(
        &mut self,
        connections: Vec<Connection>,
        allowed: &HashMap<&str, BTreeSet<&str>>,
    ) -> Vec<(String, String)> {
        let previous = self.open.take();
        let mut open = HashMap::new();
        let mut stale = Vec::new();
        for c in connections {
            let Some(users) = allowed.get(c.metadata.inbound.as_str()) else {
                continue;
            };
            let now = Traffic {
                up: c.upload,
                down: c.download,
            };
            if let Some(previous) = &previous {
                let before = previous.get(&c.id).copied().unwrap_or_default();
                self.pending
                    .entry(c.metadata.user.clone())
                    .or_default()
                    .add(now.since(&before));
            }
            if !users.contains(c.metadata.user.as_str()) {
                stale.push((c.id.clone(), c.metadata.user));
            }
            open.insert(c.id, now);
        }
        self.open = Some(open);
        stale
    }
}

pub async fn run(cfg: Config) -> Result<()> {
    let node = cfg.local()?;
    let mihomo = cfg.mihomo.as_ref().context("config has no mihomo block")?;
    let saved: Saved = load_or_default(&cfg, USAGE_FILE);
    let agent = Arc::new(Agent {
        node: node.name.clone(),
        inbounds: node.inbounds.clone(),
        mihomo: Mihomo::new(mihomo)?,
        base: mihomo.base.clone(),
        cut_off: RwLock::new(load_or_default(&cfg, CUT_OFF_FILE)),
        usage: RwLock::new(saved.usage),
        meter: Mutex::new(Meter {
            open: saved.open,
            ..Default::default()
        }),
        gate: Mutex::new(None),
        syncing: Mutex::new(()),
        instance: SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_nanos()
            .to_string(),
        cfg,
    });

    let listen = agent.cfg.agent_listen.clone();
    tokio::spawn(sync_loop(agent.clone()));
    tokio::spawn(collect_loop(agent.clone()));
    tokio::spawn(meter_loop(agent.clone()));

    let guarded = Router::new()
        .route("/traffic", get(traffic))
        .route("/sync", post(force_sync))
        .route("/cutoff", post(set_cut_off))
        .route("/restart", post(restart))
        .route_layer(middleware::from_fn_with_state(agent.clone(), auth));
    let router = Router::new()
        .route("/health", get(health))
        .merge(guarded)
        .with_state(agent);

    let listener = tokio::net::TcpListener::bind(&listen).await?;
    eprintln!("agent listening on {listen}");
    axum::serve(listener, router).await?;
    Ok(())
}

/// The controller restores what these files hold, so a broken one must not keep the node down.
fn load_or_default<T: serde::de::DeserializeOwned + Default>(cfg: &Config, name: &str) -> T {
    state::load(&cfg.state_dir, name).unwrap_or_else(|e| {
        eprintln!("starting without {name}: {e:#}");
        T::default()
    })
}

async fn auth(State(agent): State<Arc<Agent>>, req: Request, next: Next) -> Response {
    check_bearer(&agent.cfg.token, req, next).await
}

pub async fn check_bearer(token: &str, req: Request, next: Next) -> Response {
    let got = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    if got == Some(token) {
        next.run(req).await
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}

/// The status is the liveness of mihomo, the body names this run of the agent.
async fn health(State(agent): State<Arc<Agent>>) -> Response {
    let status = if agent.mihomo.alive().await {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, agent.instance.clone()).into_response()
}

/// Asks for a restart of mihomo and this agent; the answer leaves before it happens.
async fn restart(State(agent): State<Arc<Agent>>) -> Response {
    if let Err(e) = collect(&agent).await {
        eprintln!("collect before restart: {e:#}");
    }
    match std::fs::write(agent.cfg.state_dir.join(RESTART_FILE), &agent.instance) {
        Ok(()) => StatusCode::ACCEPTED.into_response(),
        Err(e) => {
            eprintln!("request restart: {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
        }
    }
}

async fn traffic(State(agent): State<Arc<Agent>>) -> Json<Usage> {
    collect_debounced(&agent).await;
    Json(agent.usage.read().await.clone())
}

async fn force_sync(State(agent): State<Arc<Agent>>) -> Response {
    report(sync(&agent).await)
}

/// Replaces the cut-off set wholesale, so a lost push cannot leave one user stale.
async fn set_cut_off(
    State(agent): State<Arc<Agent>>,
    Json(users): Json<BTreeSet<String>>,
) -> Response {
    {
        let mut current = agent.cut_off.write().await;
        if *current == users {
            return StatusCode::OK.into_response();
        }
        *current = users;
        if let Err(e) = state::save(&agent.cfg.state_dir, CUT_OFF_FILE, &*current) {
            eprintln!("save cutoff: {e:#}");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    }
    report(sync(&agent).await)
}

fn report(result: Result<()>) -> Response {
    match result {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => {
            eprintln!("sync: {e:#}");
            (StatusCode::BAD_GATEWAY, format!("{e:#}")).into_response()
        }
    }
}

async fn sync_loop(agent: Arc<Agent>) {
    let mut ticker = tokio::time::interval(SYNC);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        if let Err(e) = sync(&agent).await {
            eprintln!("sync: {e:#}");
        }
    }
}

async fn collect_loop(agent: Arc<Agent>) {
    let mut ticker = tokio::time::interval(COLLECT);
    loop {
        ticker.tick().await;
        collect_debounced(&agent).await;
    }
}

async fn meter_loop(agent: Arc<Agent>) {
    let mut ticker = tokio::time::interval(METER);
    loop {
        ticker.tick().await;
        if let Err(e) = meter(&agent).await {
            eprintln!("meter: {e:#}");
        }
    }
}

/// Polls the open connections and closes the ones whose user may no longer be
/// there: a config reload leaves them open.
async fn meter(agent: &Agent) -> Result<()> {
    let allowed = allowed(agent).await;
    let connections = agent.mihomo.connections().await?;
    let stale = agent.meter.lock().await.observe(connections, &allowed);
    for (id, user) in stale {
        agent.mihomo.close(&id).await?;
        eprintln!("{}: closed a connection of {user}", agent.node);
    }
    Ok(())
}

/// Users each of this node's inbounds may carry, by tag.
async fn allowed(agent: &Agent) -> HashMap<&str, BTreeSet<&str>> {
    let cut_off = agent.cut_off.read().await;
    agent
        .inbounds
        .iter()
        .map(|i| {
            let users = agent
                .cfg
                .users_of(&i.group)
                .filter(|u| !cut_off.contains(&u.name))
                .map(|u| u.name.as_str())
                .collect();
            (i.tag.as_str(), users)
        })
        .collect()
}

async fn collect_debounced(agent: &Agent) {
    let mut last = agent.gate.lock().await;
    if last.is_none_or(|t| t.elapsed() >= DEBOUNCE) {
        match collect(agent).await {
            Ok(()) => *last = Some(Instant::now()),
            Err(e) => eprintln!("collect: {e:#}"),
        }
    }
}

/// Drains the meter into the on-disk running total.
async fn collect(agent: &Agent) -> Result<()> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    // Taken first, so concurrent collects save in the order they drained the meter.
    let mut usage = agent.usage.write().await;
    let (pending, open) = {
        let mut meter = agent.meter.lock().await;
        (std::mem::take(&mut meter.pending), meter.open.clone())
    };
    for (user, traffic) in pending {
        if traffic.total() == 0 {
            continue;
        }
        usage.seen.insert(user.clone(), now);
        usage.users.entry(user).or_default().add(traffic);
    }
    usage.online = usage
        .seen
        .iter()
        .filter(|(_, seen)| now.saturating_sub(**seen) <= ONLINE_TTL)
        .map(|(email, _)| email.clone())
        .collect();
    usage.collected_at = now;
    let saved = Saved {
        usage: usage.clone(),
        open,
    };
    state::save(&agent.cfg.state_dir, USAGE_FILE, &saved)
}

/// Pushes the base config with every inbound's allowed users, unless mihomo
/// already runs exactly that.
async fn sync(agent: &Agent) -> Result<()> {
    let _syncing = agent.syncing.lock().await;
    let allowed = allowed(agent).await;
    let rosters: Vec<_> = agent
        .inbounds
        .iter()
        .map(|i| Roster {
            tag: &i.tag,
            scheme: &i.link.scheme,
            users: agent
                .cfg
                .users_of(&i.group)
                .filter(|u| allowed[i.tag.as_str()].contains(u.name.as_str()))
                .map(|u| (u.name.as_str(), u.uuid.as_str()))
                .collect(),
        })
        .collect();
    let (marker, config) = crate::mihomo::render(&agent.base, &rosters)?;
    if agent.mihomo.runs(&marker).await? {
        return Ok(());
    }
    agent.mihomo.apply(&config).await?;
    let counts: Vec<_> = rosters
        .iter()
        .map(|r| format!("{} {}", r.tag, r.users.len()))
        .collect();
    eprintln!("{}: applied {marker} ({})", agent.node, counts.join(", "));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connection(id: &str, user: &str, down: u64) -> Connection {
        serde_json::from_value(serde_json::json!({
            "id": id, "upload": 0, "download": down,
            "metadata": { "inboundName": "vless-main", "inboundUser": user }
        }))
        .unwrap()
    }

    fn allowed() -> HashMap<&'static str, BTreeSet<&'static str>> {
        HashMap::from([("vless-main", BTreeSet::from(["me"]))])
    }

    #[test]
    fn a_restarted_agent_resumes_open_connections_where_it_left_them() {
        let mut meter = Meter {
            open: Some(HashMap::new()),
            ..Default::default()
        };
        meter.observe(vec![connection("a", "me", 1000)], &allowed());
        assert_eq!(meter.pending["me"].down, 1000);

        let saved = Saved {
            usage: Usage::default(),
            open: meter.open,
        };
        let saved: Saved = serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
        let mut meter = Meter {
            open: saved.open,
            ..Default::default()
        };
        meter.observe(
            vec![connection("a", "me", 1200), connection("b", "me", 30)],
            &allowed(),
        );
        assert_eq!(meter.pending["me"].down, 230);
    }

    #[test]
    fn state_saved_without_connections_only_pins_them() {
        let saved: Saved = serde_json::from_str(
            r#"{"users":{"me":{"up":1,"down":2}},"seen":{"me":5},"online":[],"collected_at":5}"#,
        )
        .unwrap();
        assert_eq!(saved.usage.users["me"].total(), 3);
        let mut meter = Meter {
            open: saved.open,
            ..Default::default()
        };
        meter.observe(vec![connection("a", "me", 1000)], &allowed());
        assert!(meter.pending.is_empty());
        meter.observe(vec![connection("a", "me", 1005)], &allowed());
        assert_eq!(meter.pending["me"].down, 5);
    }

    #[test]
    fn a_connection_of_a_cut_off_user_is_metered_and_stale() {
        let mut meter = Meter {
            open: Some(HashMap::new()),
            ..Default::default()
        };
        let stale = meter.observe(vec![connection("a", "gone", 7)], &allowed());
        assert_eq!(stale, [("a".to_string(), "gone".to_string())]);
        assert_eq!(meter.pending["gone"].down, 7);
    }
}
