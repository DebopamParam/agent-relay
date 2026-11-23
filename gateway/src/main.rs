//! `relay-gateway`: the Agent Relay gateway. Same environment as `python3 gateway/server.py`
//! (see README.md), plus `RELAY_WEB` for the dashboard files.

fn main() {
    relay_gateway::logging::init();
    let settings = match relay_gateway::Settings::from_env() {
        Ok(s) => s,
        Err(e) => exit(&e),
    };
    let cfg = match policy::Config::from_env() {
        Ok(c) => c,
        Err(e) => exit(&e.to_string()),
    };
    let relay = match relay_gateway::open(&settings, cfg) {
        Ok(r) => r,
        Err(e) => exit(&e),
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => exit(&format!("Cannot start: {e}")),
    };
    if let Err(e) = runtime.block_on(relay_gateway::serve(settings, relay)) {
        exit(&e);
    }
}

fn exit(message: &str) -> ! {
    eprintln!("{message}");
    std::process::exit(1)
}
