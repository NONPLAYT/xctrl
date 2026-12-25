use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Write};
use std::path::Path;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Traffic {
    pub up: u64,
    pub down: u64,
}

impl Traffic {
    pub fn total(&self) -> u64 {
        self.up + self.down
    }

    pub fn since(&self, previous: &Traffic) -> Traffic {
        Traffic {
            up: self.up.saturating_sub(previous.up),
            down: self.down.saturating_sub(previous.down),
        }
    }

    pub fn add(&mut self, other: Traffic) {
        self.up += other.up;
        self.down += other.down;
    }
}

/// One node's lifetime counters, kept by its agent across mihomo restarts.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Usage {
    pub users: BTreeMap<String, Traffic>,
    /// Last time each user moved any bytes, used to derive `online`.
    #[serde(default)]
    pub seen: BTreeMap<String, u64>,
    #[serde(default)]
    pub online: Vec<String>,
    pub collected_at: u64,
}

/// The controller's view: period traffic summed across nodes, plus who is cut off.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Ledger {
    /// Bytes spent this period per user; split by direction because clients show it so.
    #[serde(default)]
    pub spent: BTreeMap<String, Traffic>,
    #[serde(default)]
    pub baseline: BTreeMap<String, Traffic>,
    /// Cut off by hand.
    #[serde(default)]
    pub blocked: BTreeSet<String>,
    /// Cut off automatically for exhausting the quota; cleared on reset.
    #[serde(default)]
    pub limited: BTreeSet<String>,
    /// Cut off for passing their expiry date; unlike `limited`, survives a reset.
    #[serde(default)]
    pub expired: BTreeSet<String>,
    /// Start of the period the counters belong to.
    #[serde(default)]
    pub reset_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub updated_at: Option<DateTime<Utc>>,
}

impl Ledger {
    pub fn is_cut_off(&self, user: &str) -> bool {
        self.blocked.contains(user) || self.limited.contains(user) || self.expired.contains(user)
    }

    pub fn cut_off(&self) -> BTreeSet<String> {
        self.blocked
            .iter()
            .chain(&self.limited)
            .chain(&self.expired)
            .cloned()
            .collect()
    }

    /// Folds one node's cumulative counters into the period totals and returns
    /// the rises. A counter that went down (agent lost state) re-baselines.
    pub fn absorb(&mut self, node: &str, usage: &Usage) -> Vec<(String, Traffic)> {
        let prefix = format!("{node}/");
        // On a node polled before, a user without a baseline is new since the last poll.
        let known = self.baseline.keys().any(|k| k.starts_with(&prefix));
        let mut added = Vec::new();
        for (user, traffic) in &usage.users {
            let previous = self.baseline.insert(format!("{prefix}{user}"), *traffic);
            if previous.is_none() && !known {
                continue;
            }
            let rise = traffic.since(&previous.unwrap_or_default());
            if rise.total() > 0 {
                self.spent.entry(user.clone()).or_default().add(rise);
                added.push((user.clone(), rise));
            }
        }
        added
    }

    pub fn spent_by(&self, user: &str) -> Traffic {
        self.spent.get(user).copied().unwrap_or_default()
    }

    /// Starts a user's period over and returns what they had spent. The baseline
    /// stays, because the nodes keep counting from where they were.
    pub fn reset(&mut self, user: &str) -> Traffic {
        self.limited.remove(user);
        self.spent.remove(user).unwrap_or_default()
    }
}

/// Only a missing file is an empty state: taking an unreadable one for empty
/// would overwrite it on the next save.
pub fn load<T: DeserializeOwned + Default>(dir: &Path, name: &str) -> Result<T> {
    let path = dir.join(name);
    let data = match std::fs::read(&path) {
        Ok(data) => data,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
    };
    serde_json::from_slice(&data).with_context(|| format!("parse {}", path.display()))
}

pub fn save<T: Serialize>(dir: &Path, name: &str, value: &T) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{name}.tmp"));
    let mut file = std::fs::File::create(&tmp)?;
    file.write_all(&serde_json::to_vec(value)?)?;
    file.sync_all()?;
    std::fs::rename(tmp, dir.join(name))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn added(rises: Vec<(String, Traffic)>) -> u64 {
        rises.iter().map(|(_, t)| t.total()).sum()
    }

    fn usage(pairs: &[(&str, u64, u64)]) -> Usage {
        Usage {
            users: pairs
                .iter()
                .map(|(user, up, down)| {
                    (
                        user.to_string(),
                        Traffic {
                            up: *up,
                            down: *down,
                        },
                    )
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn first_sight_pins_the_baseline_without_counting() {
        let mut ledger = Ledger::default();
        // The agent has been up far longer than this ledger; its history is
        // not traffic spent in the current period.
        assert_eq!(
            added(ledger.absorb("stockholm", &usage(&[("me", 40, 60)]))),
            0
        );
        assert_eq!(ledger.spent_by("me").total(), 0);
    }

    #[test]
    fn absorbs_only_the_rise() {
        let mut ledger = Ledger::default();
        ledger.absorb("stockholm", &usage(&[("me", 40, 60)]));
        // The node's counters are cumulative, so only the rise is period spend.
        assert_eq!(
            added(ledger.absorb("stockholm", &usage(&[("me", 50, 80)]))),
            30
        );
        assert_eq!(ledger.spent_by("me").up, 10);
        assert_eq!(ledger.spent_by("me").down, 20);
    }

    #[test]
    fn a_restarted_agent_does_not_double_count() {
        let mut ledger = Ledger::default();
        ledger.absorb("stockholm", &usage(&[("me", 0, 0)]));
        ledger.absorb("stockholm", &usage(&[("me", 100, 400)]));
        // The agent lost its state file and starts counting from zero again.
        assert_eq!(
            added(ledger.absorb("stockholm", &usage(&[("me", 5, 15)]))),
            0
        );
        assert_eq!(ledger.spent_by("me").total(), 500);
        // The baseline followed it down, so the next rise is counted normally.
        assert_eq!(
            added(ledger.absorb("stockholm", &usage(&[("me", 10, 35)]))),
            25
        );
        assert_eq!(ledger.spent_by("me").total(), 525);
    }

    #[test]
    fn a_period_reset_does_not_recount_the_node_history() {
        let mut ledger = Ledger::default();
        ledger.absorb("stockholm", &usage(&[("me", 0, 0)]));
        ledger.absorb("stockholm", &usage(&[("me", 100, 900)]));
        assert_eq!(ledger.spent_by("me").total(), 1000);
        // The period rolls over: the totals are cleared, the baseline is not,
        // because the node keeps counting from where it was.
        ledger.spent.clear();
        ledger.absorb("stockholm", &usage(&[("me", 110, 940)]));
        assert_eq!(ledger.spent_by("me").total(), 50);
    }

    #[test]
    fn a_new_user_on_a_known_node_counts_from_the_first_byte() {
        let mut ledger = Ledger::default();
        ledger.absorb("stockholm", &usage(&[("me", 40, 60)]));
        ledger.absorb("stockholm", &usage(&[("me", 40, 60), ("buddy", 3, 4)]));
        assert_eq!(ledger.spent_by("buddy").total(), 7);
        assert_eq!(ledger.spent_by("me").total(), 0);
    }

    #[test]
    fn a_reset_clears_one_user_and_only_their_quota_cut_off() {
        let mut ledger = Ledger::default();
        ledger.absorb("stockholm", &usage(&[("me", 0, 0), ("buddy", 0, 0)]));
        ledger.absorb("stockholm", &usage(&[("me", 10, 90), ("buddy", 1, 1)]));
        for set in [
            &mut ledger.limited,
            &mut ledger.blocked,
            &mut ledger.expired,
        ] {
            set.insert("me".into());
        }

        assert_eq!(ledger.reset("me"), Traffic { up: 10, down: 90 });
        assert!(!ledger.limited.contains("me"));
        assert!(ledger.blocked.contains("me") && ledger.expired.contains("me"));
        assert_eq!(ledger.spent_by("buddy").total(), 2);

        // The node's history from before the reset is not charged again.
        ledger.absorb("stockholm", &usage(&[("me", 11, 92), ("buddy", 1, 1)]));
        assert_eq!(ledger.spent_by("me").total(), 3);
    }

    #[test]
    fn only_a_missing_state_file_loads_as_empty() {
        let dir = std::env::temp_dir().join(format!("xctrl-state-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(load::<Ledger>(&dir, "ledger.json").is_ok());

        let mut ledger = Ledger::default();
        ledger.blocked.insert("me".into());
        save(&dir, "ledger.json", &ledger).unwrap();
        let back: Ledger = load(&dir, "ledger.json").unwrap();
        assert!(back.blocked.contains("me"));

        std::fs::write(dir.join("ledger.json"), b"{\"blocked\":[").unwrap();
        assert!(load::<Ledger>(&dir, "ledger.json").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nodes_are_counted_separately_but_summed_per_user() {
        let mut ledger = Ledger::default();
        ledger.absorb("stockholm", &usage(&[("me", 0, 0)]));
        ledger.absorb("asgard", &usage(&[("me", 0, 0)]));
        ledger.absorb("stockholm", &usage(&[("me", 40, 60)]));
        ledger.absorb("asgard", &usage(&[("me", 30, 40)]));
        assert_eq!(ledger.spent_by("me").total(), 170);
    }

    #[test]
    fn cut_off_merges_manual_quota_and_expiry() {
        let mut ledger = Ledger::default();
        ledger.blocked.insert("a".into());
        ledger.limited.insert("b".into());
        ledger.limited.insert("a".into());
        ledger.expired.insert("c".into());
        assert!(ledger.is_cut_off("a"));
        assert!(ledger.is_cut_off("b"));
        assert!(ledger.is_cut_off("c"));
        assert!(!ledger.is_cut_off("d"));
        assert_eq!(ledger.cut_off().len(), 3);
    }
}
