//! Wire types. Field names and formats match the serde form of `UsageEvent`,
//! `SessionUpsert` and `MessageRecord` in TokenBurnTrack's `tbt-core`.

use jiff::Timestamp;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

const MAX_ID_LEN: usize = 1024;
pub const MAX_RECORD_BYTES: usize = 1024 * 1024;

/// One API call. `(harness, dedup_key)` identifies it on every machine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub harness: String,
    pub dedup_key: String,
    pub session_ext_id: String,
    pub ts: Timestamp,
    pub provider: String,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_write_5m_tokens: u64,
    pub cache_write_1h_tokens: u64,
    pub cache_read_tokens: u64,
    pub reasoning_tokens: u64,
    pub reported_cost: Option<Decimal>,
    pub project_path: Option<String>,
    pub git_branch: Option<String>,
    pub raw: Option<Box<RawValue>>,
}

/// Session metadata. `(harness, ext_id)` identifies it on every machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub harness: String,
    pub ext_id: String,
    pub project_path: Option<String>,
    pub title: Option<String>,
    pub git_branch: Option<String>,
    pub harness_version: Option<String>,
    pub started_at: Option<Timestamp>,
    pub ended_at: Option<Timestamp>,
    pub parent_ext_id: Option<String>,
    pub resumed_from_ext_id: Option<String>,
}

/// `MessageRecord` plus the harness, which the app keeps next to the record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub harness: String,
    pub session_ext_id: String,
    pub key: String,
    pub ts: Timestamp,
    pub role: String,
    pub kind: Option<String>,
    pub tool_name: Option<String>,
    pub preview: Option<String>,
    pub event_dedup_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Usage {
    pub harness: String,
    pub session_ext_id: String,
    pub events: Vec<Event>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Push {
    pub sessions: Vec<Session>,
    pub events: Vec<Event>,
    pub messages: Vec<Message>,
    pub usage: Vec<Usage>,
}

impl Push {
    pub fn len(&self) -> usize {
        self.sessions.len() + self.events.len() + self.messages.len() + self.usage.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn validate(&self) -> Result<(), String> {
        let id = |what: &str, i: usize, name: &str, v: &str| {
            if v.is_empty() || v.len() > MAX_ID_LEN {
                return Err(format!(
                    "{what}[{i}].{name} must be 1 to {MAX_ID_LEN} bytes"
                ));
            }
            Ok(())
        };
        for (i, s) in self.sessions.iter().enumerate() {
            check_size("sessions", i, s)?;
            id("sessions", i, "harness", &s.harness)?;
            id("sessions", i, "ext_id", &s.ext_id)?;
        }
        for (i, e) in self.events.iter().enumerate() {
            check_size("events", i, e)?;
            id("events", i, "harness", &e.harness)?;
            id("events", i, "dedup_key", &e.dedup_key)?;
            id("events", i, "session_ext_id", &e.session_ext_id)?;
        }
        for (i, m) in self.messages.iter().enumerate() {
            check_size("messages", i, m)?;
            id("messages", i, "harness", &m.harness)?;
            id("messages", i, "session_ext_id", &m.session_ext_id)?;
            id("messages", i, "key", &m.key)?;
        }
        for (i, u) in self.usage.iter().enumerate() {
            id("usage", i, "harness", &u.harness)?;
            id("usage", i, "session_ext_id", &u.session_ext_id)?;
            if u.events.is_empty() {
                return Err(format!("usage[{i}].events must not be empty"));
            }
            let events = format!("usage[{i}].events");
            for (j, e) in u.events.iter().enumerate() {
                id(&events, j, "dedup_key", &e.dedup_key)?;
                if e.harness != u.harness || e.session_ext_id != u.session_ext_id {
                    return Err(format!("{events}[{j}] belongs to another session"));
                }
            }
        }
        Ok(())
    }
}

impl Usage {
    pub fn replaces(&self, old: &Usage) -> bool {
        (self.total(), self.events.len()) > (old.total(), old.events.len())
    }

    fn total(&self) -> u128 {
        self.events
            .iter()
            .flat_map(|e| {
                [
                    e.input_tokens,
                    e.output_tokens,
                    e.cache_write_5m_tokens,
                    e.cache_write_1h_tokens,
                    e.cache_read_tokens,
                ]
            })
            .map(u128::from)
            .sum()
    }
}

impl Session {
    /// The app's own rule (`tbt-store`'s `upsert_session`): a new value replaces an old
    /// one, a missing value never does, and the time span only grows.
    pub fn merge(self, new: Session) -> Session {
        Session {
            harness: self.harness,
            ext_id: self.ext_id,
            project_path: new
                .project_path
                .filter(|p| !p.is_empty())
                .or(self.project_path),
            title: new.title.or(self.title),
            git_branch: new.git_branch.or(self.git_branch),
            harness_version: new.harness_version.or(self.harness_version),
            started_at: [self.started_at, new.started_at]
                .into_iter()
                .flatten()
                .min(),
            ended_at: self.ended_at.max(new.ended_at),
            parent_ext_id: new.parent_ext_id.or(self.parent_ext_id),
            resumed_from_ext_id: new.resumed_from_ext_id.or(self.resumed_from_ext_id),
        }
    }
}

fn check_size(what: &str, i: usize, record: &impl Serialize) -> Result<(), String> {
    let json = serde_json::to_string(record).map_err(|e| format!("{what}[{i}]: {e}"))?;
    if json.len() > MAX_RECORD_BYTES {
        return Err(format!(
            "{what}[{i}] must be at most {MAX_RECORD_BYTES} bytes of JSON"
        ));
    }
    Ok(())
}
