//! `relay-gateway`: the Agent Relay gateway. Its environment is in deploy/.env.example
//! (`RELAY_ADMIN_TOKEN`, `RELAY_PORT`, `RELAY_DATA`, `RELAY_PUBLIC_URL`, `RELAY_WEB`,
//! `RELAY_DATABASE_URL`, ...).

fn main() {
    // `relay-gateway health`: the container's healthcheck, with no HTTP client in the image.
    if std::env::args().nth(1).as_deref() == Some("health") {
        std::process::exit(if health() { 0 } else { 1 });
    }
    relay_gateway::logging::init();
    let settings = match relay_gateway::Settings::from_env() {
        Ok(s) => s,
        Err(e) => exit(&e),
    };
    let cfg = match policy::Config::from_env() {
        Ok(c) => c,
        Err(e) => exit(&e.to_string()),
    };
    // Slack alerts when RELAY_SLACK_BOT_TOKEN and RELAY_SLACK_CHANNEL are set (before the
    // error tracker, which drops the token by value).
    relay_gateway::slack::init();
    // Error reports go to Bugsink (or any Sentry-protocol tracker) when RELAY_SENTRY_DSN is
    // set; the guard flushes them when the process ends.
    let _errors = relay_gateway::obs::init(&settings.admin_token);
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => exit(&format!("Cannot start: {e}")),
    };
    // The state from state.json, or from PostgreSQL when RELAY_DATABASE_URL is set (inside
    // the runtime, which keeps the database connection).
    let run = async move {
        let relay = relay_gateway::open_from_env(&settings, cfg).await?;
        relay_gateway::serve(settings, relay).await
    };
    if let Err(e) = runtime.block_on(run) {
        exit(&e);
    }
}

/// Whether `GET /health` on the gateway's own port answers 200.
fn health() -> bool {
    use std::io::{Read as _, Write as _};
    let port = std::env::var("RELAY_PORT").unwrap_or_else(|_| "8787".into());
    let Ok(port) = port.trim().parse::<u16>() else {
        return false;
    };
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut s) = std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(3))
    else {
        return false;
    };
    let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(3)));
    if s.write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .is_err()
    {
        return false;
    }
    let mut head = [0u8; 12];
    s.read_exact(&mut head).is_ok() && head.starts_with(b"HTTP/1.1 200")
}

fn exit(message: &str) -> ! {
    eprintln!("{message}");
    std::process::exit(1)
}
