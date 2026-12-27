use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, OpenOptions, Permissions};
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::value::RawValue;

use crate::auth;
use crate::model::{Push, Session, Usage};

pub const DB_FILE: &str = "sync.sqlite";
const FILE_MODE: u32 = 0o660;
const DIR_MODE: u32 = 0o2770;
const WEB_SESSION: SignedDuration = SignedDuration::from_hours(12);
pub const MAX_PAGE_BYTES: usize = 16 * 1024 * 1024;

/// `record.seq` is AUTOINCREMENT, so a number is never used twice. A changed record is
/// stored again under a new number, which puts it in front of every client's cursor.
const SCHEMA_V1: &str = "
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;

CREATE TABLE account (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  username TEXT NOT NULL, password_hash TEXT NOT NULL
);

CREATE TABLE device (
  id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE,
  created_at TEXT NOT NULL, last_seen TEXT
);

CREATE TABLE token (
  hash TEXT PRIMARY KEY, device_id INTEGER REFERENCES device(id),
  created_at INTEGER NOT NULL, expires_at INTEGER
) WITHOUT ROWID;

CREATE TABLE record (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  kind TEXT NOT NULL, harness TEXT NOT NULL, parent TEXT NOT NULL, key TEXT NOT NULL,
  device_id INTEGER NOT NULL REFERENCES device(id),
  data TEXT NOT NULL,
  UNIQUE (kind, harness, parent, key)
);
CREATE INDEX ix_record_device ON record(device_id, kind);
";

type Migration = fn(&Transaction) -> anyhow::Result<()>;

/// The data version is the number of these steps a database has been through, stored in
/// `PRAGMA user_version`. To change the stored data, add a step at the end. Never edit a
/// released step: existing databases will not run it again.
const MIGRATIONS: &[Migration] = &[create_v1];

fn create_v1(tx: &Transaction) -> anyhow::Result<()> {
    tx.execute_batch(SCHEMA_V1)?;
    tx.execute(
        "INSERT INTO meta(key, value) VALUES ('server_id', ?1)",
        [auth::new_server_id()?],
    )?;
    Ok(())
}

/// Runs the steps the database has not been through yet. All of them succeed or the
/// database stays as it was.
fn migrate(conn: &mut Connection, steps: &[Migration]) -> anyhow::Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let from: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let Some(pending) = usize::try_from(from).ok().and_then(|v| steps.get(v..)) else {
        anyhow::bail!(
            "the data has version {from}, but this server only supports up to {}; update the server",
            steps.len()
        );
    };
    if pending.is_empty() {
        return Ok(());
    }
    for (version, step) in (from + 1..).zip(pending) {
        step(&tx).with_context(|| format!("cannot migrate the data to version {version}"))?;
    }
    tx.pragma_update(None, "user_version", steps.len() as i64)?;
    tx.commit()?;
    if from > 0 {
        println!("Data migrated from version {from} to {}.", steps.len());
    }
    Ok(())
}

fn set_mode(path: &Path, mode: u32) {
    if let Err(e) = fs::set_permissions(path, Permissions::from_mode(mode)) {
        eprintln!(
            "warning: cannot change the mode of {} to {mode:o}: {e}",
            path.display()
        );
    }
}

fn prepare_files(data_dir: &Path) -> anyhow::Result<()> {
    if !data_dir.is_dir() {
        if let Some(parent) = data_dir.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        DirBuilder::new()
            .mode(0o770)
            .create(data_dir)
            .with_context(|| format!("cannot create {}", data_dir.display()))?;
        set_mode(data_dir, DIR_MODE);
    }

    let path = data_dir.join(DB_FILE);
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(FILE_MODE)
        .open(&path)
    {
        Ok(_) => set_mode(&path, FILE_MODE),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(e) => {
            return Err(e)
                .with_context(|| format!("cannot open {} (is it writable?)", path.display()));
        }
    }
    for suffix in ["", "-wal", "-shm"] {
        let path = data_dir.join(format!("{DB_FILE}{suffix}"));
        if fs::metadata(&path).is_ok_and(|m| m.permissions().mode() & 0o007 != 0) {
            set_mode(&path, FILE_MODE);
        }
    }
    Ok(())
}

pub struct Db {
    conn: Connection,
}

#[derive(Debug, Clone)]
pub struct Identity {
    pub token_hash: String,
    /// `None` for a browser session.
    pub device: Option<i64>,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct Pushed {
    pub sessions: usize,
    pub events: usize,
    pub messages: usize,
}

#[derive(Debug, Serialize)]
pub struct Record {
    pub seq: i64,
    pub kind: String,
    pub device: String,
    pub data: Box<RawValue>,
}

#[derive(Debug, Serialize)]
pub struct Changes {
    pub server_id: String,
    pub records: Vec<Record>,
    pub next: i64,
    pub has_more: bool,
}

#[derive(Debug, Serialize)]
pub struct Device {
    pub id: i64,
    pub name: String,
    pub created_at: String,
    pub last_seen: Option<String>,
    pub events: i64,
    /// False once revoked. Its records stay.
    pub active: bool,
}

#[derive(Debug, Serialize)]
pub struct Status {
    pub server_id: String,
    pub username: String,
    pub seq: i64,
    pub sessions: i64,
    pub events: i64,
    pub messages: i64,
    pub devices: Vec<Device>,
}

impl Db {
    pub fn open(data_dir: &Path) -> anyhow::Result<Db> {
        prepare_files(data_dir)?;
        let path = data_dir.join(DB_FILE);
        let mut conn = Connection::open(&path)
            .with_context(|| format!("cannot open {} (is it writable?)", path.display()))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))
            .with_context(|| format!("cannot write to {}", path.display()))?;
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA synchronous = FULL;")?;

        migrate(&mut conn, MIGRATIONS)?;
        Ok(Db { conn })
    }

    pub fn ping(&self) -> anyhow::Result<()> {
        self.conn
            .query_row("SELECT 1 FROM meta LIMIT 1", [], |_| Ok(()))?;
        Ok(())
    }

    fn write(&mut self) -> anyhow::Result<Transaction<'_>> {
        Ok(self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?)
    }

    // Account

    pub fn account(&self) -> anyhow::Result<Option<(String, String)>> {
        Ok(self
            .conn
            .query_row("SELECT username, password_hash FROM account", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?)
    }

    /// Returns false when an account already exists.
    pub fn create_account(&mut self, username: &str, password_hash: &str) -> anyhow::Result<bool> {
        let tx = self.write()?;
        let created = tx.execute(
            "INSERT INTO account(id, username, password_hash) VALUES (1, ?1, ?2)
             ON CONFLICT DO NOTHING",
            [username, password_hash],
        )? == 1;
        if created {
            tx.execute("DELETE FROM meta WHERE key = 'setup_code'", [])?;
        }
        tx.commit()?;
        Ok(created)
    }

    /// Changes the password and signs out everything except `keep`.
    pub fn set_password(&mut self, password_hash: &str, keep: &str) -> anyhow::Result<()> {
        let tx = self.write()?;
        tx.execute("UPDATE account SET password_hash = ?1", [password_hash])?;
        tx.execute("DELETE FROM token WHERE hash != ?1", [keep])?;
        tx.commit()?;
        Ok(())
    }

    /// Removes the login and every token. Synced data stays.
    pub fn reset_account(&mut self) -> anyhow::Result<()> {
        let tx = self.write()?;
        tx.execute("DELETE FROM account", [])?;
        tx.execute("DELETE FROM token", [])?;
        tx.commit()?;
        Ok(())
    }

    // Tokens and devices

    /// Issues a token. With a device name it lasts until revoked or replaced, without one
    /// it is a browser session that expires. `verified_hash` is the password hash the caller
    /// checked: if the password changed meanwhile, no token is issued.
    pub fn issue_token(
        &mut self,
        device: Option<&str>,
        verified_hash: &str,
    ) -> anyhow::Result<Option<String>> {
        let token = auth::new_token()?;
        let now = Timestamp::now();
        let tx = self.write()?;
        let current: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM account WHERE password_hash = ?1)",
            [verified_hash],
            |r| r.get(0),
        )?;
        if !current {
            return Ok(None);
        }
        tx.execute(
            "DELETE FROM token WHERE expires_at <= ?1",
            [now.as_second()],
        )?;
        let device_id: Option<i64> = match device {
            Some(name) => Some(tx.query_row(
                "INSERT INTO device(name, created_at) VALUES (?1, ?2)
                 ON CONFLICT(name) DO UPDATE SET name = excluded.name RETURNING id",
                [name, &now.to_string()],
                |r| r.get(0),
            )?),
            None => None,
        };
        if let Some(id) = device_id {
            tx.execute("DELETE FROM token WHERE device_id = ?1", [id])?;
        }
        let expires = device_id.is_none().then(|| (now + WEB_SESSION).as_second());
        tx.execute(
            "INSERT INTO token(hash, device_id, created_at, expires_at) VALUES (?1, ?2, ?3, ?4)",
            params![
                auth::hash_secret(&token),
                device_id,
                now.as_second(),
                expires
            ],
        )?;
        tx.commit()?;
        Ok(Some(token))
    }

    pub fn authenticate(&mut self, token: &str) -> anyhow::Result<Option<Identity>> {
        let token_hash = auth::hash_secret(token);
        let now = Timestamp::now();
        let device: Option<Option<i64>> = self
            .conn
            .prepare_cached(
                "SELECT device_id FROM token
                 WHERE hash = ?1 AND (expires_at IS NULL OR expires_at > ?2)",
            )?
            .query_row(params![token_hash, now.as_second()], |r| r.get(0))
            .optional()?;
        let Some(device) = device else {
            return Ok(None);
        };
        if let Some(id) = device {
            self.conn
                .prepare_cached("UPDATE device SET last_seen = ?2 WHERE id = ?1")?
                .execute(params![id, now.to_string()])?;
        }
        Ok(Some(Identity { token_hash, device }))
    }

    pub fn delete_token(&mut self, hash: &str) -> anyhow::Result<()> {
        self.conn
            .execute("DELETE FROM token WHERE hash = ?1", [hash])?;
        Ok(())
    }

    /// Signs a device out. Returns false when there is no such device.
    pub fn revoke_device(&mut self, id: i64) -> anyhow::Result<bool> {
        let exists: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM device WHERE id = ?1)",
            [id],
            |r| r.get(0),
        )?;
        self.conn
            .execute("DELETE FROM token WHERE device_id = ?1", [id])?;
        Ok(exists)
    }

    // Sync

    /// Stores what is new, in one transaction. Events and messages never change once
    /// stored; sessions are merged. Pushing the same data again changes nothing.
    pub fn push(&mut self, device: i64, push: Push) -> anyhow::Result<Pushed> {
        let tx = self.write()?;
        let mut done = Pushed::default();
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO record(kind, harness, parent, key, device_id, data)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(kind, harness, parent, key) DO NOTHING",
            )?;
            let mut find = tx.prepare_cached(
                "SELECT seq, device_id, data FROM record
                 WHERE kind = ?1 AND harness = ?2 AND parent = '' AND key = ?3",
            )?;
            let mut has_usage = tx.prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM record
                 WHERE kind = 'usage' AND harness = ?1 AND parent = '' AND key = ?2)",
            )?;
            let mut delete = tx.prepare_cached("DELETE FROM record WHERE seq = ?1")?;

            for s in push.sessions {
                let old: Option<(i64, i64, String)> = find
                    .query_row(["session", &s.harness, &s.ext_id], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                    })
                    .optional()?;
                // The session keeps the device that sent it first.
                let (owner, merged) = match old {
                    Some((seq, owner, data)) => {
                        let old: Session = serde_json::from_str(&data)?;
                        let merged = old.clone().merge(s);
                        if merged == old {
                            continue;
                        }
                        delete.execute([seq])?;
                        (owner, merged)
                    }
                    None => (device, s),
                };
                insert.execute(params![
                    "session",
                    merged.harness,
                    "",
                    merged.ext_id,
                    owner,
                    serde_json::to_string(&merged)?
                ])?;
                done.sessions += 1;
            }
            let mut first_usage: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for u in push.usage {
                let old: Option<(i64, String)> = find
                    .query_row(["usage", &u.harness, &u.session_ext_id], |r| {
                        Ok((r.get(0)?, r.get(2)?))
                    })
                    .optional()?;
                let first = old.is_none();
                if let Some((seq, data)) = old {
                    if !u.replaces(&serde_json::from_str::<Usage>(&data)?) {
                        continue;
                    }
                    delete.execute([seq])?;
                }
                insert.execute(params![
                    "usage",
                    u.harness,
                    "",
                    u.session_ext_id,
                    device,
                    serde_json::to_string(&u)?
                ])?;
                done.events += u.events.len();
                if first {
                    first_usage
                        .entry(u.harness)
                        .or_default()
                        .push(u.session_ext_id);
                }
            }
            for (harness, sessions) in first_usage {
                tx.execute(
                    "DELETE FROM record WHERE kind = 'event' AND harness = ?1
                     AND json_extract(data, '$.session_ext_id')
                         IN (SELECT value FROM json_each(?2))",
                    [harness, serde_json::to_string(&sessions)?],
                )?;
            }
            for e in &push.events {
                if has_usage.query_row([&e.harness, &e.session_ext_id], |r| r.get(0))? {
                    continue;
                }
                done.events += insert.execute(params![
                    "event",
                    e.harness,
                    "",
                    e.dedup_key,
                    device,
                    serde_json::to_string(e)?
                ])?;
            }
            for m in &push.messages {
                done.messages += insert.execute(params![
                    "message",
                    m.harness,
                    m.session_ext_id,
                    m.key,
                    device,
                    serde_json::to_string(m)?
                ])?;
            }
        }
        tx.commit()?;
        Ok(done)
    }

    fn server_id(&self) -> anyhow::Result<String> {
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key = 'server_id'", [], |r| {
                r.get(0)
            })?)
    }

    fn seq(&self) -> anyhow::Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM record", [], |r| r.get(0))?)
    }

    /// Records after `since`, oldest first. `None` when `since` is ahead of the server,
    /// which happens after a backup was restored.
    pub fn changes(&self, since: i64, limit: usize) -> anyhow::Result<Option<Changes>> {
        if since > self.seq()? {
            return Ok(None);
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT r.seq, r.kind, d.name, r.data FROM record r JOIN device d ON d.id = r.device_id
             WHERE r.seq > ?1 ORDER BY r.seq LIMIT ?2",
        )?;
        let mut rows = stmt.query(params![since, limit as i64 + 1])?;
        let mut records = Vec::new();
        let mut bytes = 0;
        let mut has_more = false;
        while let Some(r) = rows.next()? {
            let data: String = r.get(3)?;
            bytes += data.len();
            if records.len() == limit || (bytes > MAX_PAGE_BYTES && !records.is_empty()) {
                has_more = true;
                break;
            }
            records.push(Record {
                seq: r.get(0)?,
                kind: r.get(1)?,
                device: r.get(2)?,
                data: RawValue::from_string(data)?,
            });
        }
        Ok(Some(Changes {
            server_id: self.server_id()?,
            next: records.last().map_or(since, |r| r.seq),
            records,
            has_more,
        }))
    }

    pub fn status(&self) -> anyhow::Result<Status> {
        let count = |kind: &str| {
            self.conn
                .query_row("SELECT COUNT(*) FROM record WHERE kind = ?1", [kind], |r| {
                    r.get(0)
                })
        };
        let usage_events: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(json_array_length(data, '$.events')), 0)
             FROM record WHERE kind = 'usage'",
            [],
            |r| r.get(0),
        )?;
        let devices = self
            .conn
            .prepare_cached(
                "SELECT d.id, d.name, d.created_at, d.last_seen,
                        (SELECT COUNT(*) FROM record r WHERE r.device_id = d.id AND r.kind = 'event')
                        + (SELECT COALESCE(SUM(json_array_length(r.data, '$.events')), 0)
                           FROM record r WHERE r.device_id = d.id AND r.kind = 'usage'),
                        EXISTS (SELECT 1 FROM token t WHERE t.device_id = d.id)
                 FROM device d ORDER BY d.name",
            )?
            .query_map([], |r| {
                Ok(Device {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    created_at: r.get(2)?,
                    last_seen: r.get(3)?,
                    events: r.get(4)?,
                    active: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Status {
            server_id: self.server_id()?,
            username: self.account()?.map(|a| a.0).unwrap_or_default(),
            seq: self.seq()?,
            sessions: count("session")?,
            events: count("event")? + usage_events,
            messages: count("message")?,
            devices,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add_column(tx: &Transaction) -> anyhow::Result<()> {
        Ok(tx.execute_batch("ALTER TABLE device ADD COLUMN os TEXT NOT NULL DEFAULT 'unknown'")?)
    }

    fn rewrite_records(tx: &Transaction) -> anyhow::Result<()> {
        tx.execute(
            "UPDATE record SET data = json_set(data, '$.title', 'migrated')",
            [],
        )?;
        Ok(())
    }

    fn fail(tx: &Transaction) -> anyhow::Result<()> {
        tx.execute("DELETE FROM record", [])?;
        anyhow::bail!("broken step")
    }

    fn version(conn: &Connection) -> i64 {
        conn.query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap()
    }

    fn text(conn: &Connection, sql: &str) -> String {
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// A version 1 database file with one device and one record.
    fn v1(dir: &Path) -> Connection {
        let mut conn = Connection::open(dir.join(DB_FILE)).unwrap();
        migrate(&mut conn, &[create_v1]).unwrap();
        conn.execute_batch(
            "INSERT INTO device(id, name, created_at) VALUES (1, 'pc', 'now');
             INSERT INTO record(kind, harness, parent, key, device_id, data)
             VALUES ('session', 'h', '', 's1', 1, '{\"title\":\"old\"}');",
        )
        .unwrap();
        conn
    }

    #[test]
    fn old_data_is_migrated_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = v1(dir.path());
        let server_id = "SELECT value FROM meta WHERE key = 'server_id'";
        let id = text(&conn, server_id);

        // Running `add_column` a second time would fail.
        for _ in 0..2 {
            migrate(&mut conn, &[create_v1, add_column, rewrite_records]).unwrap();
            assert_eq!(version(&conn), 3);
        }
        assert_eq!(text(&conn, "SELECT os FROM device"), "unknown");
        assert_eq!(
            text(&conn, "SELECT data FROM record"),
            r#"{"title":"migrated"}"#
        );
        assert_eq!(text(&conn, server_id), id);
    }

    #[test]
    fn failed_migration_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = v1(dir.path());
        let err = migrate(&mut conn, &[create_v1, add_column, fail]).unwrap_err();
        assert!(err.to_string().contains("version 3"), "{err}");
        assert_eq!(version(&conn), 1);
        assert_eq!(text(&conn, "SELECT data FROM record"), r#"{"title":"old"}"#);
        // The step before the failed one was undone too, so both can run again.
        migrate(&mut conn, &[create_v1, add_column]).unwrap();
        assert_eq!(version(&conn), 2);
    }

    #[test]
    fn newer_data_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let conn = v1(dir.path());
        conn.pragma_update(None, "user_version", MIGRATIONS.len() as i64 + 1)
            .unwrap();
        let err = Db::open(dir.path()).err().unwrap();
        assert!(err.to_string().contains("update the server"), "{err}");
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o7777
    }

    fn file_modes(dir: &Path) -> [u32; 3] {
        ["", "-wal", "-shm"].map(|suffix| mode(&dir.join(format!("{DB_FILE}{suffix}"))))
    }

    #[test]
    fn new_files_are_open_to_the_group_only() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("parent/data");
        let _db = Db::open(&data).unwrap();
        assert_eq!(mode(&data), DIR_MODE);
        assert_eq!(file_modes(&data), [FILE_MODE; 3]);
    }

    #[test]
    fn existing_directory_keeps_its_mode() {
        let dir = tempfile::tempdir().unwrap();
        set_mode(dir.path(), 0o755);
        let _db = Db::open(dir.path()).unwrap();
        assert_eq!(mode(dir.path()), 0o755);
        assert_eq!(file_modes(dir.path()), [FILE_MODE; 3]);
    }

    #[test]
    fn existing_files_are_closed_to_others() {
        for (before, after) in [(0o644, FILE_MODE), (0o600, 0o600)] {
            let dir = tempfile::tempdir().unwrap();
            let _db = Db::open(dir.path()).unwrap();
            for suffix in ["", "-wal", "-shm"] {
                set_mode(&dir.path().join(format!("{DB_FILE}{suffix}")), before);
            }
            assert_eq!(file_modes(dir.path()), [before; 3]);
            let _other = Db::open(dir.path()).unwrap();
            assert_eq!(file_modes(dir.path()), [after; 3]);
        }
    }

    #[test]
    fn stricter_database_gets_stricter_wal_files() {
        let dir = tempfile::tempdir().unwrap();
        drop(v1(dir.path()));
        set_mode(&dir.path().join(DB_FILE), 0o600);
        let _db = Db::open(dir.path()).unwrap();
        assert_eq!(file_modes(dir.path()), [0o600; 3]);
    }
}
