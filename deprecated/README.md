# Deprecated: Agent Relay v1

This folder holds the v1 Python code: the gateway (`gateway/server.py`), the donor and
consumer scripts, their tests, and the v1 deployment files (systemd units, tunnel, Caddyfile).
Agent Relay v2 (the `relay-gateway` binary and the Agent Relay app) replaced all of it.

It is kept for reference only. It is not run, not tested and not shipped, and nothing outside
this folder imports, runs or serves a file in it. Do not edit it. The golden files the Rust
`policy` crate replays stay in `tests/golden/`; `tests/golden/record.py` is here as
`deprecated/tests/golden/record.py`.
