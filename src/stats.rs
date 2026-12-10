//! Traffic history for `xctrl stats`. Nothing here
//! feeds a decision: quotas run on the ledger alone.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::config::Quota;
use crate::state::Traffic;

pub const HISTORY_FILE: &str = "history.json";

const HOUR: i64 = 3600;
pub const HOURLY_KEEP: Duration = Duration::days(14);
const DAILY_KEEP: Duration = Duration::days(400);

/// Traffic within one time slot, per user and per node.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Bucket {
    #[serde(default)]
    pub users: BTreeMap<String, Traffic>,
    #[serde(default)]
    pub nodes: BTreeMap<String, Traffic>,
}

impl Bucket {
    fn merge(&mut self, other: &Bucket) {
        for (user, t) in &other.users {
            self.users.entry(user.clone()).or_default().add(*t);
        }
        for (node, t) in &other.nodes {
            self.nodes.entry(node.clone()).or_default().add(*t);
        }
    }

    pub fn user(&self, name: &str) -> Traffic {
        self.users.get(name).copied().unwrap_or_default()
    }

    pub fn total(&self) -> Traffic {
        let mut sum = Traffic::default();
        for t in self.nodes.values() {
            sum.add(*t);
        }
        sum
    }
}

/// Recent hours as they are, older ones folded into days in the quota offset.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct History {
    /// Keyed by the unix time the hour starts at.
    #[serde(default)]
    pub hourly: BTreeMap<i64, Bucket>,
    /// Days that have aged out of `hourly`, keyed by local date.
    #[serde(default)]
    pub daily: BTreeMap<NaiveDate, Bucket>,
}

fn hour_of(at: DateTime<Utc>) -> i64 {
    at.timestamp().div_euclid(HOUR) * HOUR
}

pub fn hour_start(key: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(key, 0).unwrap_or_default()
}

impl History {
    /// Attributes one node's rises to the hour they were collected in.
    pub fn record(&mut self, node: &str, rises: &[(String, Traffic)], now: DateTime<Utc>) {
        if rises.is_empty() {
            return;
        }
        let bucket = self.hourly.entry(hour_of(now)).or_default();
        for (user, t) in rises {
            bucket.users.entry(user.clone()).or_default().add(*t);
            bucket.nodes.entry(node.to_string()).or_default().add(*t);
        }
    }

    /// Folds hours past [`HOURLY_KEEP`] into days and drops days past retention.
    pub fn compact(&mut self, quota: &Quota, now: DateTime<Utc>) {
        let cutoff = hour_of(now - HOURLY_KEEP);
        let keep = self.hourly.split_off(&cutoff);
        let old = std::mem::replace(&mut self.hourly, keep);
        for (key, bucket) in old {
            let day = quota.local_date(hour_start(key));
            self.daily.entry(day).or_default().merge(&bucket);
        }
        let oldest = quota.local_date(now - DAILY_KEEP);
        self.daily = self.daily.split_off(&oldest);
    }

    /// Everything since `from`; only meaningful within [`HOURLY_KEEP`].
    pub fn since(&self, from: DateTime<Utc>) -> Bucket {
        let mut sum = Bucket::default();
        for bucket in self.hourly.range(hour_of(from)..).map(|(_, b)| b) {
            sum.merge(bucket);
        }
        sum
    }

    pub fn days(&self, quota: &Quota) -> BTreeMap<NaiveDate, Bucket> {
        let mut out = self.daily.clone();
        for (key, bucket) in &self.hourly {
            out.entry(quota.local_date(hour_start(*key)))
                .or_default()
                .merge(bucket);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quota() -> Quota {
        Quota {
            reset_day: 1,
            reset_hour: 1,
            reset_minute: 0,
            reset_utc_offset_hours: 3,
        }
    }

    fn utc(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn t(up: u64, down: u64) -> Traffic {
        Traffic { up, down }
    }

    fn rise(user: &str, up: u64, down: u64) -> (String, Traffic) {
        (user.to_string(), t(up, down))
    }

    #[test]
    fn rises_in_one_hour_share_a_bucket() {
        let mut h = History::default();
        h.record(
            "stockholm",
            &[rise("me", 1, 2)],
            utc("2026-03-10T12:05:00Z"),
        );
        h.record(
            "stockholm",
            &[rise("me", 3, 4)],
            utc("2026-03-10T12:59:00Z"),
        );
        h.record(
            "stockholm",
            &[rise("me", 5, 6)],
            utc("2026-03-10T13:00:00Z"),
        );
        assert_eq!(h.hourly.len(), 2);
        let first = &h.hourly[&utc("2026-03-10T12:00:00Z").timestamp()];
        assert_eq!(first.user("me").total(), 10);
    }

    #[test]
    fn nodes_and_users_are_both_summed() {
        let mut h = History::default();
        let now = utc("2026-03-10T12:00:00Z");
        h.record("stockholm", &[rise("a", 1, 1), rise("b", 2, 2)], now);
        h.record("asgard", &[rise("a", 10, 10)], now);
        let b = h.since(now);
        assert_eq!(b.user("a").total(), 22);
        assert_eq!(b.nodes["stockholm"].total(), 6);
        assert_eq!(b.total().total(), 26);
    }

    #[test]
    fn since_starts_at_the_hour_of_the_instant() {
        let mut h = History::default();
        h.record("n", &[rise("me", 0, 100)], utc("2026-03-10T10:30:00Z"));
        h.record("n", &[rise("me", 0, 1)], utc("2026-03-10T11:30:00Z"));
        assert_eq!(h.since(utc("2026-03-10T11:59:00Z")).user("me").down, 1);
        assert_eq!(h.since(utc("2026-03-10T10:59:00Z")).user("me").down, 101);
    }

    #[test]
    fn compaction_folds_old_hours_into_local_days() {
        let mut h = History::default();
        // 22:00 UTC on the 1st is 01:00 on the 2nd at +03:00.
        h.record("n", &[rise("me", 0, 5)], utc("2026-03-01T20:00:00Z"));
        h.record("n", &[rise("me", 0, 7)], utc("2026-03-01T22:00:00Z"));
        let now = utc("2026-03-01T22:00:00Z") + HOURLY_KEEP + Duration::hours(1);
        h.record("n", &[rise("me", 0, 1)], now);
        h.compact(&quota(), now);

        assert_eq!(h.hourly.len(), 1);
        let d = |s: &str| NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
        assert_eq!(h.daily[&d("2026-03-01")].user("me").down, 5);
        assert_eq!(h.daily[&d("2026-03-02")].user("me").down, 7);
        // The merged view still accounts for every byte.
        let all: u64 = h.days(&quota()).values().map(|b| b.user("me").down).sum();
        assert_eq!(all, 13);
    }

    #[test]
    fn compaction_drops_days_past_retention() {
        let mut h = History::default();
        h.record("n", &[rise("me", 1, 1)], utc("2025-01-01T12:00:00Z"));
        let now = utc("2026-06-01T12:00:00Z");
        h.compact(&quota(), now);
        assert!(h.hourly.is_empty());
        assert!(h.daily.is_empty());
    }

    #[test]
    fn history_survives_a_json_round_trip() {
        let mut h = History::default();
        h.record("n", &[rise("me", 1, 2)], utc("2026-03-01T20:00:00Z"));
        h.compact(&quota(), utc("2026-04-01T00:00:00Z"));
        h.record("n", &[rise("me", 3, 4)], utc("2026-04-01T00:00:00Z"));
        let back: History = serde_json::from_slice(&serde_json::to_vec(&h).unwrap()).unwrap();
        assert_eq!(back.daily.len(), 1);
        assert_eq!(back.hourly.len(), 1);
        assert_eq!(back.days(&quota()).len(), 2);
    }
}
