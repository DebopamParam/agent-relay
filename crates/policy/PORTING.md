# Porting notes: server.py and donor.py to `policy`

`policy` ports the request policy, routing, budgets and access rules of the v1 `server.py`, and the donor-side checks of `donor.py`. Each Python function maps to one Rust function. The Python was the reference while v2 was built; since M8 it sits frozen in `deprecated/` (`deprecated/gateway/server.py`, `deprecated/donor/donor.py`, `deprecated/tests/`), kept for reference and never run.

## How it is checked

- **`tests/routing.rs`** ports all 94 cases of the v1 `test_routing.py` (now `deprecated/tests/test_routing.py`). Names are converted to snake_case. 93 cases are unchanged. One case, `missing_or_odd_models_are_refused`, changes for the new model rule and is marked `PORTING:` in the code.
- **`tests/golden.rs`** replays about 2,200 cases, which make about 4,400 checks. `deprecated/tests/golden/record.py` recorded them by calling the functions in the v1 `server.py` (now `deprecated/gateway/server.py`) directly, with a fixed time and fixed random seeds. The cases cover:
  - `canonical_body`
  - `apply_policy`
  - `route`, plus every donor estimate the route uses
  - estimate timelines: readings, finished requests and running tokens
  - `bench`
  - `donor_fault`
  - `quota_from_meta`
  - `parse_owner`
  - `session_ids` and `session_key`
  - prefix sizes
  - `parse_budget`
  - `UsageScanner`

  In routing and estimate replays, an unset window with an admin cap above today's default gets an explicit owner choice at that cap. This preserves the effective limits in the recorded cases. The new default is tested in `tests/routing.rs`.

  The v1 code is frozen in `deprecated/` and never run, so the cases are fixed: the recorder is kept for reference only. Its output was deterministic. Cases that differ on purpose are listed by name in `KNOWN` in `golden.rs`. Rules that cover a whole category are written next to the comparison they relax.
- **`tests/canonical.rs`** holds property-style tests: thousands of bodies generated from a fixed seed. They check the round trip, whitespace handling, duplicate keys at any depth, non-finite numbers, the depth cap, the integer digit cap, the size cap, and that error messages never quote the body.

## Behaviour that differs on purpose

### The model rule (new in v2)

- **The rule itself.** The Claude route accepts only model names that start with `claude-`. The Codex route accepts any well-formed name that does not start with `claude-` (in any case). `gpt` is therefore valid on Codex. Python's `MODELS` regex refused it, and `donor.py`'s `MODELS` table is replaced by the same rule.
- **Admin allowlists.** Each route can have an optional allowlist (`RELAY_CODEX_MODELS` or `RELAY_CLAUDE_MODELS`). `*` is allowed only as a suffix (`gpt-6*`); Python used fnmatch globs. An empty list allows the route's whole family.

### JSON input (`canonical_body`)

- **UTF-16 and UTF-32 bodies** are refused, with or without a byte order mark. Python's `json.loads` detects and decodes them. Golden cases: `utf16`, `utf16le_no_bom`.
- **Lone UTF-16 surrogates** such as `"\ud83d"` are refused. Python keeps them in a `str` and re-encodes them. Golden cases: `lone_high_surrogate`, `lone_low_surrogate`.
- **Nesting deeper than 256** (`MAX_DEPTH`) is refused. Python's limit is its recursion limit, about 1000. Golden case: `deep_300`.

### Number parsing

- **`py_float` refuses `_` digit separators.** Python's `float()` accepts them, so `retry-after: 1_0` is 10 s in server.py. To the port it is junk, and the doubling backoff decides instead.
- **Non-finite quota values** (`nan`, `inf`) become `None`. Python keeps them, and a NaN percent would then make every comparison downstream false.

  `quota.json` records both answers for these values. `quota` is server.py's own result. `strict` is server.py's result with such values replaced by junk, and Rust must match `strict`.

### Inputs that crash the Python handler

Where server.py raises an unexpected exception, the port refuses the input or treats it as absent:

- **Codex `input` or Claude `messages` given as a number or `true`.** Python's `list()` raises in `prefix_chain`. Rust treats it as having no messages, so nothing is cached. These cases are recorded as `crash` in `prefix.json` and accepted.
- **A usage response that is not an object.**
- **`retry-after` with a null value.**
- **Entries in an owner's `paused` list that cannot be hashed.**
- **A v1 signature header with non-ASCII characters.** Python's `hmac.compare_digest` raises `TypeError` on it; Rust answers `bad_signature`.

### Other differences

- **Claude token counting.** After validation, `apply_policy` removes `metadata` and `context_management` from `/v1/messages/count_tokens` along with `max_tokens`. The golden replay removes only those two additional fields from the recorded count response before comparing bytes.

- **`parse_owner` with `NaN` or `1e400`** returns `None` for the whole header, so the previous settings stay. Python parses both values and then drops them in the 0..100 check, which leaves empty settings. Golden cases: `owner_nan`, `owner_1e400`.
- **`session_ids` returns `None` for an empty or falsy id.** Python returns the value itself, such as `""` or `0`. Python's only callers read either one as "no id" (`raw or "default"`, `sub == raw`), so the session keys are identical. The recorder writes a falsy id as `null`.
- **The usage scanner normalises `\r\n` only in the new bytes and the byte before them.** Python re-normalises the whole buffer on every feed. The two differ only when `\r\r\n` is split across feeds.
- **Usage counts of `true`.** Python keeps them as `True`; Rust uses `1`. They are equal in every sum Python makes.

### The relay core (`Pool`)

- **`prefix_chain` marks use SHA-256 truncated to 8 bytes instead of BLAKE2b.** Marks are only compared with each other, never with Python's, and the sizes are identical.
- **A job copies its consumer's `donor_id` when it is created.** Python reads it from the consumer every time.
- **`poll` does not block.** Waiting for a job belongs to the gateway's async layer.
- **`Pool` has no persistence.** `save()` and the state file stay outside the pure crate. `snapshot()` keeps the dashboard fields, and the gateway's own fields are added by the gateway.
- **The rate bound (`bound()`) skips points at or below 0.** Python would divide by zero.
- **The gateway keeps the headers and body of a request, not the `Job`.** The job holds only ids, sizes and timings.
- **A negative `RELAY_MAX_OUTPUT_TOKENS` is clamped to 0** (no cap). Python would cap every request at the negative number.

## Kept as Python does it, on purpose

- **Bench strikes cap the backoff exponent at 62.** The wait is still capped at an hour, so this only avoids overflow.
- **Python's rounding is kept.** Banker's rounding (`round_ties_even`) is used in `Consumer.used` and in the public load. `int(float)` truncation is used in `parse_budget`.
- **Ties in `route` keep the first donor in list order,** as Python's `min()` does.
- **The v2 protocol ignores unknown message fields,** so a newer app can add one. Unknown message types are still refused.

## Not ported

- HTTP handling, the event stream, the dashboard API, the state file and the tunnel. These belong to later milestones (the gateway crate), not to the pure policy.
- `Relay.verify` for v1 signatures is ported in `protocol::v1`, not here, together with its nonce cache.
