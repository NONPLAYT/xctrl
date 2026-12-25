use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use chrono::{DateTime, Utc};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, RwLock};

use crate::config::Config;
use crate::remote;
use crate::state::{self, Ledger, Traffic, Usage};
use crate::stats::{self, History};

const LEDGER_FILE: &str = "ledger.json";
const POLL: Duration = Duration::from_secs(60);

pub struct Controller {
    pub cfg: Config,
    pub client: Client,
    pub ledger: RwLock<Ledger>,
    /// Display only, like `history`.
    pub nodes: RwLock<BTreeMap<String, Usage>>,
    pub history: RwLock<History>,
    /// Two polls at once could absorb a node's counters out of order and count twice.
    cycling: Mutex<()>,
    /// Serialises pushes, so one that read an older cut-off set cannot land last.
    pushing: Mutex<()>,
}

impl Controller {
    pub fn new(cfg: Config) -> Result<Arc<Self>> {
        let ledger: Ledger = state::load(&cfg.state_dir, LEDGER_FILE)?;
        Ok(Arc::new(Self {
            client: remote::client()?,
            ledger: RwLock::new(ledger),
            nodes: RwLock::new(BTreeMap::new()),
            history: RwLock::new(state::load(&cfg.state_dir, stats::HISTORY_FILE)?),
            cycling: Mutex::new(()),
            pushing: Mutex::new(()),
            cfg,
        }))
    }

    /// Collect, roll the period over if due, enforce, push.
    pub async fn cycle(&self) -> Result<()> {
        {
            let _cycling = self.cycling.lock().await;
            self.collect().await;
            self.settle().await?;
        }
        self.push().await;
        Ok(())
    }

    /// Pulls counters from every node; a node that is down just does not advance.
    async fn collect(&self) {
        let now = Utc::now();
        let mut collected = Vec::new();
        for node in &self.cfg.nodes {
            match remote::fetch_usage(&self.client, &self.cfg, node).await {
                Ok(usage) => {
                    let rises = self.ledger.write().await.absorb(&node.name, &usage);
                    collected.push((node.name.as_str(), rises));
                    self.nodes.write().await.insert(node.name.clone(), usage);
                }
                Err(e) => {
                    eprintln!("traffic {}: {e:#}", node.name);
                    // Or everyone last seen there would stay online until it is back.
                    self.nodes.write().await.remove(&node.name);
                }
            }
        }
        // History is insight, not accounting: failing to save it must not stop enforcement.
        let mut history = self.history.write().await;
        for (node, rises) in &collected {
            history.record(node, rises, now);
        }
        history.compact(&self.cfg.quota, now);
        if let Err(e) = state::save(&self.cfg.state_dir, stats::HISTORY_FILE, &*history) {
            eprintln!("save history: {e:#}");
        }
    }

    /// Applies the period reset and quota rules.
    async fn settle(&self) -> Result<()> {
        let now = Utc::now();
        let mut ledger = self.ledger.write().await;

        if ledger.reset_at.is_none() {
            // First run adopts the current period rather than wiping counters.
            ledger.reset_at = Some(self.cfg.quota.period_start(now));
        } else if self.cfg.quota.is_due(ledger.reset_at, now) {
            eprintln!("quota period rolled over, clearing counters");
            ledger.spent.clear();
            ledger.limited.clear();
            ledger.reset_at = Some(self.cfg.quota.period_start(now));
        }

        enforce(&mut ledger, &self.cfg, now);
        ledger.updated_at = Some(now);
        state::save(&self.cfg.state_dir, LEDGER_FILE, &*ledger)
    }

    /// Pushes the whole cut-off set every cycle, so a node that missed one converges.
    pub async fn push(&self) {
        let _pushing = self.pushing.lock().await;
        let cut_off = self.ledger.read().await.cut_off();
        for node in &self.cfg.nodes {
            if let Err(e) =
                remote::post_json(&self.client, &self.cfg, node, "/cutoff", &cut_off).await
            {
                eprintln!("cutoff {}: {e:#}", node.name);
            }
        }
    }

    pub async fn set_blocked(&self, user: &str, blocked: bool) -> Result<()> {
        let u = self
            .cfg
            .user(user)
            .ok_or_else(|| anyhow::anyhow!("no such user: {user}"))?;
        anyhow::ensure!(!(blocked && u.admin), "cannot block admin: {user}");
        {
            let mut ledger = self.ledger.write().await;
            if blocked {
                ledger.blocked.insert(user.to_string());
            } else {
                ledger.blocked.remove(user);
            }
            state::save(&self.cfg.state_dir, LEDGER_FILE, &*ledger)?;
        }
        self.push().await;
        Ok(())
    }

    /// Starts a user's period over, lifting a cut-off for an exhausted quota.
    pub async fn reset(&self, user: &str) -> Result<Reset> {
        anyhow::ensure!(self.cfg.user(user).is_some(), "no such user: {user}");
        let done = {
            let _cycling = self.cycling.lock().await;
            // What the nodes have not reported yet belongs to before the reset.
            self.collect().await;
            let mut ledger = self.ledger.write().await;
            let cleared = ledger.reset(user);
            state::save(&self.cfg.state_dir, LEDGER_FILE, &*ledger)?;
            Reset {
                cleared,
                blocked: ledger.blocked.contains(user),
                expired: ledger.expired.contains(user),
            }
        };
        eprintln!("{user}: traffic reset, was {}", done.cleared.total());
        self.push().await;
        Ok(done)
    }

    pub async fn spent_by(&self, user: &str) -> Traffic {
        self.ledger.read().await.spent_by(user)
    }
}

/// What a reset cleared, and the cut-offs it does not lift.
#[derive(Serialize, Deserialize)]
pub struct Reset {
    pub cleared: Traffic,
    pub blocked: bool,
    pub expired: bool,
}

/// Cuts off whoever ran out of quota or time, and lets back in whoever no longer is.
fn enforce(ledger: &mut Ledger, cfg: &Config, now: DateTime<Utc>) {
    for user in &cfg.users {
        // Locking yourself out of your own fleet is worse than overshooting a quota.
        let expired = !user.admin
            && user
                .expires
                .is_some_and(|date| cfg.quota.is_expired(date, now));
        if expired {
            if ledger.expired.insert(user.name.clone()) {
                eprintln!("{} expired", user.name);
            }
        } else if ledger.expired.remove(&user.name) {
            eprintln!("{} is valid again", user.name);
        }

        let used = ledger.spent_by(&user.name).total();
        let exhausted = cfg
            .limit_of(user)
            .filter(|limit| !user.admin && used >= *limit);
        if let Some(limit) = exhausted {
            if ledger.limited.insert(user.name.clone()) {
                eprintln!("{} exhausted quota ({used} of {limit} bytes)", user.name);
            }
        } else if ledger.limited.remove(&user.name) {
            eprintln!("{} is back under quota", user.name);
        }
    }
}

pub async fn run_poller(controller: Arc<Controller>) {
    controller.push().await;
    let mut ticker = tokio::time::interval(POLL);
    loop {
        ticker.tick().await;
        if let Err(e) = controller.cycle().await {
            eprintln!("cycle: {e:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Limit;
    use crate::subgen::tests::sample_config;

    fn spent(user: &str, bytes: u64) -> Ledger {
        let mut ledger = Ledger::default();
        ledger
            .spent
            .insert(user.into(), Traffic { up: 0, down: bytes });
        ledger
    }

    #[test]
    fn dropping_the_limit_lets_a_limited_user_back_in() {
        let mut cfg = sample_config();
        let now = "2027-01-01T00:00:00Z".parse().unwrap();
        let mut ledger = spent("buddy", 500 << 30);
        enforce(&mut ledger, &cfg, now);
        assert!(ledger.limited.contains("buddy"));

        let buddy = cfg.users.iter_mut().find(|u| u.name == "buddy").unwrap();
        buddy.limit = Some(Limit::Unlimited);
        enforce(&mut ledger, &cfg, now);
        assert!(!ledger.is_cut_off("buddy"));
    }

    #[test]
    fn becoming_an_admin_lifts_quota_and_expiry() {
        let mut cfg = sample_config();
        let now = "2028-01-01T00:00:00Z".parse().unwrap();
        let mut ledger = spent("buddy", 500 << 30);
        enforce(&mut ledger, &cfg, now);
        assert!(ledger.limited.contains("buddy") && ledger.expired.contains("buddy"));

        let buddy = cfg.users.iter_mut().find(|u| u.name == "buddy").unwrap();
        buddy.admin = true;
        enforce(&mut ledger, &cfg, now);
        assert!(!ledger.is_cut_off("buddy"));
    }
}
