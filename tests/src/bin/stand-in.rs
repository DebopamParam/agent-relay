//! The stand-in providers as a program, for the compose drill and the app smoke test.
//!
//!     stand-in [--fanout] [--host H] PORT
//!
//! Serves Codex Responses at `/responses` and Claude Messages at `/v1/messages` until stopped;
//! `GET /` lists the requests seen. See `relay_tests::standin` for the answers it gives.

use relay_tests::standin::{Fanout, Upstream};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let fanout = args.iter().any(|a| a == "--fanout");
    let host = args
        .iter()
        .position(|a| a == "--host")
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_else(|| "127.0.0.1".into());
    let port = args
        .iter()
        .filter(|a| !a.starts_with("--") && **a != host)
        .find_map(|a| a.parse::<u16>().ok());
    let Some(port) = port else {
        eprintln!("usage: stand-in [--fanout] [--host H] PORT");
        std::process::exit(2);
    };
    let started = if fanout {
        if host != "127.0.0.1" {
            eprintln!("--fanout serves on 127.0.0.1 only");
            std::process::exit(2);
        }
        Fanout::start(port).map(|f| f.port)
    } else {
        Upstream::start_on(&host, port).map(|u| u.port)
    };
    match started {
        Ok(port) => {
            println!("stand-in providers on {host}:{port}");
            loop {
                std::thread::park();
            }
        }
        Err(e) => {
            eprintln!("stand-in: cannot listen on {host}:{port}: {e}");
            std::process::exit(1);
        }
    }
}
