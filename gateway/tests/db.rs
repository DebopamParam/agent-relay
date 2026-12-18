//! The PostgreSQL store against a real server. Runs only when `RELAY_TEST_DATABASE_URL`
//! names a database this test may wipe (its `relay_*` tables are dropped first), e.g.
//!
//! ```text
//! docker run -d --name relay-pg-test -e POSTGRES_USER=relay -e POSTGRES_PASSWORD=pw \
//!     -e POSTGRES_DB=agent_relay -p 55432:5432 postgres:17-alpine
//! RELAY_TEST_DATABASE_URL=postgres://relay:pw@127.0.0.1:55432/agent_relay \
//!     cargo test -p relay-gateway --test db
//! ```
//!
//! Without it the test passes at once, so `cargo test` needs no database.

use relay_gateway::db;
use std::time::Duration;
use tokio_postgres::NoTls;

const STATE: &str = r#"{
 "donors": [{"id": "dnr_a1b2c3", "name": "Mac", "token_sha": "v2:app_0a0b0c", "created_at": 1763800000.5,
   "shares": {"codex": {"5h": 20.0, "week": 10.0}}, "used_tokens": 1200, "requests": 3, "paused": false,
   "limited_until": {}, "windows": {}, "tokens": {"codex": 1200}},
  {"id": "dnr_d4d4d4", "name": "Box", "token_sha": "v2:app_0d0e0f", "created_at": 1763800001.0,
   "shares": {"claude": {"5h": 30.0, "week": 15.0}}, "used_tokens": 0, "requests": 0, "paused": false,
   "limited_until": {}, "windows": {}, "tokens": {}}],
 "consumers": [{"id": "csm_d4e5f6", "name": "Desk", "token_sha": "v2:app_0d0e0f", "created_at": 1763700000.25,
   "last_seen": null, "requests": 0, "device": null,
   "budget": {"hour": 5000000, "day": 10000000, "parallel": 30}, "usage": [],
   "flags": [], "flag_count": 0, "last_ip": null, "key_expires": null, "donor_id": null,
   "app": {"id": "app_0d0e0f", "bound_at": 1763700001.0}}],
 "totals": {"requests": 3, "failed": 1, "input_tokens": 10, "cached_tokens": 5, "output_tokens": 2},
 "devices": [
  {"id": "app_0a0b0c", "name": "Mac", "person": "Sam", "public_key": "a2V5", "donor_id": "dnr_a1b2c3", "created_at": 1763800000.5},
  {"id": "app_0d0e0f", "name": "Desk", "person": "Sam", "public_key": "a2V5", "consumer_id": "csm_d4e5f6", "donor_id": "dnr_d4d4d4", "created_at": 1763700000.25}
 ],
 "invites": [],
 "min_version": null
}"#;

fn settings(dir: &std::path::Path) -> relay_gateway::Settings {
    relay_gateway::Settings {
        data_dir: dir.to_path_buf(),
        admin_token: "relay-test-admin-token-0123".into(),
        port: 0,
        bind: "127.0.0.1".into(),
        public_url: "http://127.0.0.1:1".into(),
        web: dir.join("web"),
    }
}

async fn sql(url: &str) -> tokio_postgres::Client {
    let (client, conn) = tokio_postgres::connect(url, NoTls).await.unwrap();
    tokio::spawn(conn);
    client
}

async fn settle(relay: &relay_gateway::relay::Relay) {
    let db = relay.db.as_ref().expect("the database store is in use");
    for _ in 0..200 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        if db.idle() {
            // The writer took the document; give it time to commit.
            tokio::time::sleep(Duration::from_millis(200)).await;
            if db.idle() {
                return;
            }
        }
    }
    panic!("the writer did not finish");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn state_migrates_saves_and_reloads_from_postgres() {
    let Ok(url) = std::env::var("RELAY_TEST_DATABASE_URL") else {
        eprintln!("RELAY_TEST_DATABASE_URL not set; skipping the PostgreSQL test");
        return;
    };
    let client = sql(&url).await;
    client
        .batch_execute(
            "DROP TABLE IF EXISTS relay_meta, relay_donors, relay_consumers, relay_devices, \
             relay_invites, relay_hosted_grants",
        )
        .await
        .unwrap();

    // First start: state.json and usage.json move into the empty database.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("state.json"), STATE).unwrap();
    std::fs::write(
        dir.path().join("usage.json"),
        r#"{"ids": {}, "models": {"codex": {"gpt-5": {"last_at": 1.0, "days": []}}}}"#,
    )
    .unwrap();
    let relay = db::open(&settings(dir.path()), policy::Config::default(), &url)
        .await
        .unwrap();
    {
        let inner = relay.lock();
        assert_eq!(inner.pool.donors.len(), 2);
        assert_eq!(inner.v2.devices.len(), 2);
        assert_eq!(inner.totals["requests"], 3);
    }
    assert!(!dir.path().join("state.json").exists());
    assert!(dir.path().join("state.json.migrated").exists());
    assert!(dir.path().join("usage.json.migrated").exists());
    let count = |table: &'static str| {
        let client = &client;
        async move {
            client
                .query_one(&format!("SELECT count(*) FROM {table}"), &[])
                .await
                .unwrap()
                .get::<_, i64>(0)
        }
    };
    assert_eq!(count("relay_donors").await, 2);
    assert_eq!(count("relay_consumers").await, 1);
    assert_eq!(count("relay_devices").await, 2);
    let from: String = client
        .query_one(
            "SELECT data->>'from' FROM relay_meta WHERE key = 'initialized'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(from, "state.json");
    let stamp = |id: &'static str| {
        let client = &client;
        async move {
            client
                .query_one(
                    "SELECT updated_at::text FROM relay_donors WHERE id = $1",
                    &[&id],
                )
                .await
                .unwrap()
                .get::<_, String>(0)
        }
    };
    let untouched_before = stamp("dnr_d4d4d4").await;

    // A save: one donor removed, the other changed, the relay paused, all in one commit.
    tokio::time::sleep(Duration::from_millis(50)).await;
    {
        let mut inner = relay.lock();
        inner.pool.donors.retain(|d| d.id != "dnr_a1b2c3");
        inner.pool.donors[0].requests = 7;
        inner.v2.paused = true;
        relay.save(&inner);
    }
    settle(&relay).await;
    assert_eq!(count("relay_donors").await, 1);
    assert_ne!(
        stamp("dnr_d4d4d4").await,
        untouched_before,
        "a changed row moves"
    );
    let devices_stamp: String = client
        .query_one(
            "SELECT updated_at::text FROM relay_devices WHERE id = 'app_0a0b0c'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    {
        let inner = relay.lock();
        relay.save(&inner);
    }
    settle(&relay).await;
    let devices_again: String = client
        .query_one(
            "SELECT updated_at::text FROM relay_devices WHERE id = 'app_0a0b0c'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        devices_stamp, devices_again,
        "an unchanged row keeps its time"
    );
    // The gateway's own rows survive a state save.
    assert!(count("relay_meta").await >= 4);
    for key in ["schema_version", "initialized", "usage", "relay_paused"] {
        let n: i64 = client
            .query_one("SELECT count(*) FROM relay_meta WHERE key = $1", &[&key])
            .await
            .unwrap()
            .get(0);
        assert_eq!(n, 1, "{key}");
    }

    // A restart reads the database, not a state.json that turned up meanwhile.
    std::fs::write(
        dir.path().join("state.json"),
        r#"{"donors": [], "consumers": []}"#,
    )
    .unwrap();
    let again = db::open(&settings(dir.path()), policy::Config::default(), &url)
        .await
        .unwrap();
    {
        let inner = again.lock();
        let ids: Vec<&str> = inner.pool.donors.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["dnr_d4d4d4"]);
        assert_eq!(inner.pool.donors[0].requests, 7);
        assert!(inner.v2.paused);
        assert_eq!(inner.totals["requests"], 3);
    }
    assert!(dir.path().join("state.json").exists(), "left alone");

    // The database drops the writer's connection: the next save reconnects and lands.
    client
        .execute(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
             WHERE pid <> pg_backend_pid() AND datname = current_database()",
            &[],
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    {
        let mut inner = again.lock();
        inner.v2.paused = false;
        again.save(&inner);
    }
    settle(&again).await;
    let paused: i64 = client
        .query_one(
            "SELECT count(*) FROM relay_meta WHERE key = 'relay_paused'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(paused, 0, "the save after the reconnect removed the flag");

    // A wrong password fails with a message that does not hold it.
    let mut parsed: Vec<&str> = url.splitn(2, "://").collect();
    let rest = parsed.pop().unwrap();
    let host = rest.rsplit('@').next().unwrap();
    let bad = format!("postgres://relay:Wr0ngPassZq7@{host}");
    let err = match db::open(&settings(dir.path()), policy::Config::default(), &bad).await {
        Ok(_) => panic!("a wrong password connects"),
        Err(e) => e,
    };
    assert!(!err.contains("Wr0ngPassZq7"), "{err}");
    assert!(err.contains("[redacted]"), "{err}");
}
