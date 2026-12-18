//! The gateway's state in PostgreSQL, when `RELAY_DATABASE_URL` is set (the compose stacks in
//! `deploy/` set it; without it the gateway keeps `state.json`, as before).
//!
//! The state is the same JSON document `state.json` holds ([`store::document`]), split into
//! tables by kind of record, each row a JSONB payload under its key:
//!
//! | table                 | rows                                                    |
//! | --------------------- | ------------------------------------------------------- |
//! | `relay_meta`          | totals, minimum version, model allowlists, Slack, flags, `usage` |
//! | `relay_donors`        | one per donor, by id                                    |
//! | `relay_consumers`     | one per consumer, by id                                 |
//! | `relay_devices`       | one per app device, by id                               |
//! | `relay_invites`       | one per invite, by id                                   |
//! | `relay_hosted_grants` | one per Gateway-direct grant, by its key (metadata only) |
//!
//! Every table has `position` (the order the gateway keeps) and `updated_at` (when the row's
//! payload last changed). Hosted access tokens never reach the database: they live in the
//! RAM-only vault of `crate::hosted`, and only grant metadata is part of the document.
//!
//! [`Relay::save`](crate::relay::Relay::save) runs with the state lock held and cannot wait
//! for the network, so it hands the document to [`Handle`]; one writer task commits the newest
//! document in a single transaction (every table at once, or none), retrying with backoff and
//! a fresh connection while the database is away. Saves that arrive meanwhile are coalesced:
//! the database always ends up with the latest state.
//!
//! On first start against an empty database, an existing `state.json` (and `usage.json`) in
//! `RELAY_DATA` is moved in, in one transaction, and the files are renamed to `*.migrated` so
//! they are never read again by mistake.
//!
//! The database URL holds a password: it is never logged, and error text passes
//! [`provider::scrub::url_credentials`] and the scrubber before it is printed or reported.
//! The connection is plain TCP without TLS: the database is meant to be reached only on the
//! private compose network (`deploy/compose.yaml`), with no published port.

use crate::store;
use crate::Settings;
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, NoTls};

/// The environment variable that turns the database on.
pub const ENV: &str = "RELAY_DATABASE_URL";

/// The schema this gateway writes (`relay_meta.schema_version`).
pub const SCHEMA_VERSION: u32 = 1;

/// How long startup waits for the database (a container that is still booting).
const CONNECT_FOR: Duration = Duration::from_secs(90);
/// Retry delays: from the first, doubling up to the last.
const RETRY_FIRST: Duration = Duration::from_millis(500);
const RETRY_MAX: Duration = Duration::from_secs(5);

/// What one table holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The document's top-level keys that no other table takes.
    Meta,
    /// An array in the document, one row per element, keyed by its `id`.
    List,
    /// An object in the document, one row per member, keyed by its name.
    Map,
}

/// One table: its name, its key column and the document key it holds.
#[derive(Clone, Copy, Debug)]
pub struct Table {
    pub name: &'static str,
    pub key: &'static str,
    pub doc: &'static str,
    pub kind: Kind,
}

pub const TABLES: [Table; 6] = [
    Table {
        name: "relay_meta",
        key: "key",
        doc: "",
        kind: Kind::Meta,
    },
    Table {
        name: "relay_donors",
        key: "id",
        doc: "donors",
        kind: Kind::List,
    },
    Table {
        name: "relay_consumers",
        key: "id",
        doc: "consumers",
        kind: Kind::List,
    },
    Table {
        name: "relay_devices",
        key: "id",
        doc: "devices",
        kind: Kind::List,
    },
    Table {
        name: "relay_invites",
        key: "id",
        doc: "invites",
        kind: Kind::List,
    },
    Table {
        name: "relay_hosted_grants",
        key: "id",
        doc: "hosted_grants",
        kind: Kind::Map,
    },
];

/// `relay_meta` rows the gateway keeps itself, outside the state document: a state save
/// never removes them.
pub const META_OWN: [&str; 3] = ["schema_version", "initialized", "usage"];

/// `CREATE TABLE IF NOT EXISTS` for every table: safe to run on each start.
pub fn schema_sql() -> String {
    TABLES
        .iter()
        .map(|t| {
            format!(
                "CREATE TABLE IF NOT EXISTS {name} (\n    {key} TEXT PRIMARY KEY,\n    \
                 position INTEGER NOT NULL DEFAULT 0,\n    data JSONB NOT NULL,\n    \
                 updated_at TIMESTAMPTZ NOT NULL DEFAULT now()\n);\n",
                name = t.name,
                key = t.key,
            )
        })
        .collect()
}

/// One statement that makes a table hold exactly the rows in `$1`, a JSON array of
/// `[key, payload]` pairs as text: new rows are added, changed ones updated (their
/// `updated_at` moves only when the payload changed, not when only the order did) and the
/// rest deleted.
pub fn sync_sql(t: &Table) -> String {
    let keep = if t.kind == Kind::Meta {
        let own: Vec<String> = META_OWN.iter().map(|k| format!("'{k}'")).collect();
        format!(" AND {}.{} NOT IN ({})", t.name, t.key, own.join(", "))
    } else {
        String::new()
    };
    format!(
        "WITH src AS (\n    SELECT e->>0 AS k, (o - 1)::int AS position, e->1 AS data\n    \
         FROM jsonb_array_elements(($1::text)::jsonb) WITH ORDINALITY AS x(e, o)\n), \
         gone AS (\n    DELETE FROM {name} WHERE NOT EXISTS \
         (SELECT 1 FROM src WHERE src.k = {name}.{key}){keep}\n)\n\
         INSERT INTO {name} AS t ({key}, position, data, updated_at)\n\
         SELECT k, position, data, now() FROM src\n\
         ON CONFLICT ({key}) DO UPDATE SET position = EXCLUDED.position, data = EXCLUDED.data,\n    \
         updated_at = CASE WHEN t.data IS DISTINCT FROM EXCLUDED.data \
         THEN now() ELSE t.updated_at END",
        name = t.name,
        key = t.key,
    )
}

/// Sets one of [`META_OWN`]'s rows: `$1` the key, `$2` the payload as JSON text.
const META_SET: &str = "INSERT INTO relay_meta (key, position, data, updated_at) \
     VALUES ($1, 0, ($2::text)::jsonb, now()) \
     ON CONFLICT (key) DO UPDATE SET data = EXCLUDED.data, updated_at = now()";

/// Each table's rows from a state document: `[key, payload]` pairs, in the document's order.
/// A list element without a string `id`, or with one seen before, is left out (the key is
/// the primary key).
pub fn rows(doc: &Value) -> Vec<(Table, Vec<(String, Value)>)> {
    let lists: HashSet<&str> = TABLES
        .iter()
        .filter(|t| t.kind != Kind::Meta)
        .map(|t| t.doc)
        .collect();
    let empty = Map::new();
    let top = doc.as_object().unwrap_or(&empty);
    TABLES
        .iter()
        .map(|t| {
            let rows: Vec<(String, Value)> = match t.kind {
                Kind::Meta => top
                    .iter()
                    .filter(|(k, _)| !lists.contains(k.as_str()) && !META_OWN.contains(&k.as_str()))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
                Kind::List => {
                    let mut seen = HashSet::new();
                    top.get(t.doc)
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| {
                                    let id = v.get("id")?.as_str()?.to_string();
                                    seen.insert(id.clone()).then(|| (id, v.clone()))
                                })
                                .collect()
                        })
                        .unwrap_or_default()
                }
                Kind::Map => top
                    .get(t.doc)
                    .and_then(Value::as_object)
                    .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                    .unwrap_or_default(),
            };
            (*t, rows)
        })
        .collect()
}

/// The state document back from each table's rows (in `position` order), for
/// [`store::decode`]. The inverse of [`rows`].
pub fn document(tables: &[(Table, Vec<(String, Value)>)]) -> Value {
    let mut doc = Map::new();
    for (t, rows) in tables {
        match t.kind {
            Kind::Meta => {
                for (k, v) in rows {
                    if !META_OWN.contains(&k.as_str()) {
                        doc.insert(k.clone(), v.clone());
                    }
                }
            }
            Kind::List => {
                let list = rows.iter().map(|(_, v)| v.clone()).collect();
                doc.insert(t.doc.into(), Value::Array(list));
            }
            Kind::Map => {
                if !rows.is_empty() {
                    let m = rows.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                    doc.insert(t.doc.into(), Value::Object(m));
                }
            }
        }
    }
    Value::Object(doc)
}

/// `RELAY_DATABASE_URL`, when set and not blank.
pub fn url_from_env() -> Option<String> {
    std::env::var(ENV)
        .ok()
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty())
}

/// The URL with its password replaced, for messages.
pub fn redact(url: &str) -> String {
    provider::scrub::url_credentials(url)
}

/// A database error as a short code for log lines: the SQLSTATE when the server answered,
/// otherwise what kind of failure it was. Never the error text, which may quote values.
pub fn error_code(e: &tokio_postgres::Error) -> String {
    if let Some(code) = e.code() {
        return code.code().to_string();
    }
    if e.is_closed() {
        return "closed".into();
    }
    "io".into()
}

/// A database error as text for the operator, scrubbed (the URL's password, keys, addresses).
fn describe(e: &tokio_postgres::Error, url: &str) -> String {
    let text = provider::scrub::scrub_text(&e.to_string());
    // The URL's password by value too, in case a driver message quotes it in another shape.
    match password(url) {
        Some(pw) if pw.len() >= 4 => text.replace(&pw, provider::REDACTED),
        _ => text,
    }
}

/// The password in a database URL, if it has one.
fn password(url: &str) -> Option<String> {
    let config = url.parse::<tokio_postgres::Config>().ok()?;
    config
        .get_password()
        .map(|p| String::from_utf8_lossy(p).into_owned())
}

/// Connects once; the connection runs on its own task until it drops.
async fn connect(url: &str) -> Result<Client, tokio_postgres::Error> {
    let (client, conn) = tokio_postgres::connect(url, NoTls).await?;
    tokio::spawn(async move {
        if let Err(e) = conn.await {
            tracing::info!(event = "db_connection_lost", code = %error_code(&e));
        }
    });
    Ok(client)
}

/// Connects, retrying with backoff for up to [`CONNECT_FOR`] (the database container may
/// still be starting).
async fn connect_retrying(url: &str) -> Result<Client, String> {
    let deadline = tokio::time::Instant::now() + CONNECT_FOR;
    let mut delay = RETRY_FIRST;
    loop {
        match connect(url).await {
            Ok(c) => return Ok(c),
            // The server answered and refused (a wrong password, no such database): waiting
            // will not help, unless it is still starting up.
            Err(e) if e.code().is_some_and(|c| *c != SqlState::CANNOT_CONNECT_NOW) => {
                return Err(format!(
                    "The database at {} refused the connection: {}",
                    redact(url),
                    describe(&e, url)
                ))
            }
            Err(e) if tokio::time::Instant::now() + delay < deadline => {
                tracing::info!(event = "db_connect_retry", code = %error_code(&e));
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(RETRY_MAX);
            }
            Err(e) => {
                return Err(format!(
                    "Cannot reach the database at {}: {}",
                    redact(url),
                    describe(&e, url)
                ))
            }
        }
    }
}

/// Reads every table, in `position` order.
async fn read_tables(
    client: &Client,
) -> Result<Vec<(Table, Vec<(String, Value)>)>, tokio_postgres::Error> {
    let mut out = Vec::new();
    for t in TABLES {
        let sql = format!(
            "SELECT {key}, data::text FROM {name} ORDER BY position, {key}",
            key = t.key,
            name = t.name
        );
        let mut rows = Vec::new();
        for row in client.query(sql.as_str(), &[]).await? {
            let key: String = row.get(0);
            let text: String = row.get(1);
            // A payload is JSONB, so it always parses; skip one that somehow does not.
            if let Ok(v) = serde_json::from_str(&text) {
                rows.push((key, v));
            }
        }
        out.push((t, rows));
    }
    Ok(out)
}

/// One meta row's payload, if present.
async fn meta(client: &Client, key: &str) -> Result<Option<Value>, tokio_postgres::Error> {
    let row = client
        .query_opt("SELECT data::text FROM relay_meta WHERE key = $1", &[&key])
        .await?;
    Ok(row.and_then(|r| serde_json::from_str(&r.get::<_, String>(0)).ok()))
}

/// What a write carries: the state document's tables, and the usage book's text.
#[derive(Default)]
struct Pending {
    state: Option<Vec<(Table, String)>>,
    usage: Option<String>,
}

/// The state document as one `[key, payload]` JSON array per table.
fn encode_rows(doc: &Value) -> Vec<(Table, String)> {
    rows(doc)
        .into_iter()
        .map(|(t, rows)| {
            let pairs: Vec<Value> = rows
                .into_iter()
                .map(|(k, v)| Value::Array(vec![Value::String(k), v]))
                .collect();
            (t, Value::Array(pairs).to_string())
        })
        .collect()
}

/// One transaction: every table of the state (when given), the usage book (when given) and
/// any extra meta rows.
async fn write(
    client: &mut Client,
    pending: &Pending,
    extra: &[(&str, String)],
) -> Result<(), tokio_postgres::Error> {
    let tx = client.transaction().await?;
    if let Some(tables) = &pending.state {
        for (t, json) in tables {
            tx.execute(sync_sql(t).as_str(), &[json]).await?;
        }
    }
    if let Some(usage) = &pending.usage {
        tx.execute(META_SET, &[&"usage", usage]).await?;
    }
    for (k, v) in extra {
        tx.execute(META_SET, &[k, v]).await?;
    }
    tx.commit().await
}

/// The gateway's side of the writer: [`Relay::save`](crate::relay::Relay::save) and the
/// usage saver hand their newest document here and return at once.
#[derive(Clone)]
pub struct Handle {
    pending: Arc<Mutex<Pending>>,
    wake: Arc<Notify>,
}

impl Handle {
    /// The newest state document; replaces one not yet written.
    pub fn save_state(&self, doc: Value) {
        let tables = encode_rows(&doc);
        self.lock().state = Some(tables);
        self.wake.notify_one();
    }

    /// The newest usage book (`usage.json`'s bytes).
    pub fn save_usage(&self, bytes: Vec<u8>) {
        self.lock().usage = Some(String::from_utf8_lossy(&bytes).into_owned());
        self.wake.notify_one();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Pending> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether everything handed over has been committed (for tests).
    pub fn idle(&self) -> bool {
        let p = self.lock();
        p.state.is_none() && p.usage.is_none()
    }
}

/// Commits what [`Handle`] holds, newest first, for as long as the gateway runs. A failed
/// write keeps its document (unless a newer one arrived), waits, reconnects if the
/// connection dropped and tries again; the error tracker hears of the first failure in a row.
async fn writer(url: String, mut client: Client, handle: Handle) {
    let mut failing = false;
    let mut delay = RETRY_FIRST;
    loop {
        let job = std::mem::take(&mut *handle.lock());
        if job.state.is_none() && job.usage.is_none() {
            handle.wake.notified().await;
            continue;
        }
        let result = if client.is_closed() {
            match connect(&url).await {
                Ok(c) => {
                    client = c;
                    write(&mut client, &job, &[]).await
                }
                Err(e) => Err(e),
            }
        } else {
            write(&mut client, &job, &[]).await
        };
        match result {
            Ok(()) => {
                if failing {
                    tracing::info!(event = "db_save_recovered");
                }
                failing = false;
                delay = RETRY_FIRST;
            }
            Err(e) => {
                tracing::info!(event = "db_save_failed", code = %error_code(&e));
                if !failing {
                    crate::obs::capture(
                        "database state not saved",
                        None,
                        &[("kind", "db_save_failed")],
                    );
                }
                failing = true;
                {
                    let mut p = handle.lock();
                    if p.state.is_none() {
                        p.state = job.state;
                    }
                    if p.usage.is_none() {
                        p.usage = job.usage;
                    }
                }
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(RETRY_MAX);
            }
        }
    }
}

/// `path` renamed to `<name>.migrated` beside it, once its content is in the database.
fn retire(path: &Path) {
    let mut to = path.as_os_str().to_owned();
    to.push(".migrated");
    let to = PathBuf::from(to);
    if let Err(e) = std::fs::rename(path, &to) {
        tracing::info!(event = "db_migrate_rename_failed", error = %e.kind());
    }
}

/// Opens the gateway on PostgreSQL: connects (waiting for the database to boot), creates the
/// tables, moves an existing `state.json` and `usage.json` in on first start, loads the state
/// and starts the writer. Must run inside the runtime that then serves.
pub async fn open(
    settings: &Settings,
    cfg: policy::Config,
    url: &str,
) -> Result<Arc<crate::relay::Relay>, String> {
    let state_path = crate::state_path(settings)?;
    let fail = |what: &str, e: tokio_postgres::Error| {
        format!(
            "Database {what} failed ({}): {}",
            redact(url),
            describe(&e, url)
        )
    };
    let mut client = connect_retrying(url).await?;
    client
        .batch_execute(&schema_sql())
        .await
        .map_err(|e| fail("setup", e))?;
    client
        .execute(META_SET, &[&"schema_version", &SCHEMA_VERSION.to_string()])
        .await
        .map_err(|e| fail("setup", e))?;
    let usage_path = crate::usage::path_beside(&state_path);
    if meta(&client, "initialized")
        .await
        .map_err(|e| fail("read", e))?
        .is_none()
    {
        // An empty database: bring in state.json and usage.json if they exist, atomically.
        let from_file = state_path.exists();
        let saved = store::load(&state_path)?;
        let doc = store::document(&saved.donors, &saved.consumers, &saved.totals, &saved.v2);
        let usage = std::fs::read(&usage_path)
            .ok()
            .filter(|b| serde_json::from_slice::<Value>(b).is_ok())
            .map(|b| String::from_utf8_lossy(&b).into_owned());
        let had_usage = usage.is_some();
        let job = Pending {
            state: Some(encode_rows(&doc)),
            usage,
        };
        let marker = serde_json::json!({
            "at": crate::now(),
            "from": if from_file { "state.json" } else { "empty" },
        })
        .to_string();
        write(&mut client, &job, &[("initialized", marker)])
            .await
            .map_err(|e| fail("migration", e))?;
        if from_file {
            retire(&state_path);
        }
        if had_usage {
            retire(&usage_path);
        }
        tracing::info!(
            event = "db_initialized",
            from_state_file = from_file,
            donors = saved.donors.len(),
            consumers = saved.consumers.len(),
            devices = saved.v2.devices.len()
        );
    }
    let tables = read_tables(&client).await.map_err(|e| fail("read", e))?;
    let saved = store::decode(&document(&tables))?;
    let usage = meta(&client, "usage").await.map_err(|e| fail("read", e))?;
    let mut relay = crate::build(settings, cfg, saved, state_path);
    if let Some(usage) = usage {
        relay.lock().usage = crate::usage::Book::decode(&usage, crate::now());
    }
    let handle = Handle {
        pending: Arc::new(Mutex::new(Pending::default())),
        wake: Arc::new(Notify::new()),
    };
    relay.db = Some(handle.clone());
    tokio::spawn(writer(url.to_string(), client, handle));
    tracing::info!(event = "db_open", schema = SCHEMA_VERSION);
    crate::finish(relay)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_schema_has_every_table_with_a_key_jsonb_and_updated_at() {
        let sql = schema_sql();
        for name in [
            "relay_meta",
            "relay_donors",
            "relay_consumers",
            "relay_devices",
            "relay_invites",
            "relay_hosted_grants",
        ] {
            let at = sql
                .find(&format!("CREATE TABLE IF NOT EXISTS {name} ("))
                .unwrap_or_else(|| panic!("{name} missing from {sql}"));
            let body = &sql[at..at + sql[at..].find(");").unwrap()];
            assert!(body.contains(" TEXT PRIMARY KEY"), "{body}");
            assert!(body.contains("data JSONB NOT NULL"), "{body}");
            assert!(body.contains("position INTEGER NOT NULL"), "{body}");
            assert!(
                body.contains("updated_at TIMESTAMPTZ NOT NULL DEFAULT now()"),
                "{body}"
            );
        }
        assert!(sql.contains("relay_meta (\n    key TEXT PRIMARY KEY"));
        assert_eq!(sql.matches("CREATE TABLE IF NOT EXISTS").count(), 6);
    }

    #[test]
    fn a_sync_statement_upserts_deletes_and_spares_the_gateways_own_meta_rows() {
        let donors = sync_sql(&TABLES[1]);
        assert!(donors.contains("jsonb_array_elements(($1::text)::jsonb) WITH ORDINALITY"));
        assert!(donors.contains("DELETE FROM relay_donors WHERE NOT EXISTS"));
        assert!(donors.contains("INSERT INTO relay_donors AS t (id, position, data, updated_at)"));
        assert!(donors.contains("ON CONFLICT (id) DO UPDATE"));
        assert!(donors.contains("t.data IS DISTINCT FROM EXCLUDED.data"));
        assert!(!donors.contains("NOT IN"));
        let meta = sync_sql(&TABLES[0]);
        assert!(
            meta.contains("AND relay_meta.key NOT IN ('schema_version', 'initialized', 'usage')")
        );
        assert!(meta.contains("ON CONFLICT (key)"));
        // Only one parameter, sent as text: no value is ever spliced into the SQL.
        for t in TABLES {
            let sql = sync_sql(&t);
            assert!(!sql.contains("$2"), "{sql}");
        }
    }

    #[test]
    fn the_state_document_round_trips_through_rows() {
        let data: Value = serde_json::from_str(store::tests::V2_STATE).unwrap();
        let mut data = data;
        data["hosted_grants"] = json!({"app_0a0b0c/codex": {
            "device": "app_0a0b0c", "donor": "dnr_a1b2c3", "provider": "codex",
            "owner": {"paused": false, "five_hour": 20.0, "week": 10.0}, "revision": 1,
            "revoked": false, "stop_at": 0.0, "offline": 0}});
        data["pool_view"] = json!(true);
        let saved = store::decode(&data).unwrap();
        let doc = store::document(&saved.donors, &saved.consumers, &saved.totals, &saved.v2);

        let tables = rows(&doc);
        let names: Vec<&str> = tables.iter().map(|(t, _)| t.name).collect();
        assert_eq!(names, TABLES.map(|t| t.name));
        let count = |name: &str| tables.iter().find(|(t, _)| t.name == name).unwrap().1.len();
        assert_eq!(count("relay_donors"), 1);
        assert_eq!(count("relay_consumers"), 1);
        assert_eq!(count("relay_devices"), 2);
        let meta: Vec<&str> = tables[0].1.iter().map(|(k, _)| k.as_str()).collect();
        assert!(
            meta.contains(&"totals") && meta.contains(&"pool_view"),
            "{meta:?}"
        );
        assert!(!meta.contains(&"donors") && !meta.contains(&"hosted_grants"));

        // Through the database's text form and back: the same document, the same state.
        let read: Vec<(Table, Vec<(String, Value)>)> = encode_rows(&doc)
            .into_iter()
            .map(|(t, text)| {
                let pairs: Vec<Value> = serde_json::from_str(&text).unwrap();
                let rows = pairs
                    .into_iter()
                    .map(|p| (p[0].as_str().unwrap().to_string(), p[1].clone()))
                    .collect();
                (t, rows)
            })
            .collect();
        let back = document(&read);
        assert_eq!(back, doc);
        let again = store::decode(&back).unwrap();
        assert_eq!(
            store::encode(&again.donors, &again.consumers, &again.totals, &again.v2),
            store::encode(&saved.donors, &saved.consumers, &saved.totals, &saved.v2)
        );
        assert_eq!(again.v2.hosted.len(), 1);
    }

    #[test]
    fn rows_skip_elements_without_an_id_and_repeated_ids() {
        let doc = json!({"donors": [{"id": "a"}, {"name": "x"}, {"id": "a", "n": 2}, {"id": 5}],
                         "totals": {}});
        let tables = rows(&doc);
        assert_eq!(tables[1].1, vec![("a".to_string(), json!({"id": "a"}))]);
        // The gateway's own meta rows never come from a document.
        let doc = json!({"usage": 1, "schema_version": 9, "initialized": 1, "totals": {}});
        assert_eq!(rows(&doc)[0].1, vec![("totals".to_string(), json!({}))]);
    }

    #[test]
    fn hosted_tokens_never_reach_a_row() {
        // A grant is metadata only; the document has no field a token could hide in.
        let data: Value = serde_json::from_str(store::tests::V2_STATE).unwrap();
        let saved = store::decode(&data).unwrap();
        let doc = store::document(&saved.donors, &saved.consumers, &saved.totals, &saved.v2);
        for (_, text) in encode_rows(&doc) {
            for word in ["access_token", "refresh_token", "Bearer"] {
                assert!(!text.contains(word), "{word} in {text}");
            }
        }
    }

    #[test]
    fn messages_never_carry_the_database_password() {
        let url = "postgres://relay:Pw0rdZq7xx@db:5432/agent_relay";
        assert_eq!(
            redact(url),
            "postgres://relay:[redacted]@db:5432/agent_relay"
        );
        assert_eq!(password(url).as_deref(), Some("Pw0rdZq7xx"));
    }
}
