//! Pattern redaction for text that leaves a machine as an error report (Sentry to Bugsink):
//! anything that looks like a token, key, password, email, address or a person's home folder
//! is replaced, whether or not the caller knew the secret. [`crate::redact`] removes the
//! secrets a caller does know (a donor's login); this catches the rest.
//!
//! It errs on the side of removing too much: an error report needs the shape of the problem,
//! never the values.

use crate::REDACTED;

/// Prefixes of tokens and keys (the relay's own and common providers'). A word that starts
/// with one and goes on for at least 8 more characters is a secret.
pub const SECRET_PREFIXES: &[&str] = &[
    "sk-",
    "sk_",
    "pk_",
    "rk_",
    "inv_",
    "lgt_",
    "csm_",
    "dnr_",
    "hown_",
    "relay-local-",
    "ghp_",
    "gho_",
    "ghs_",
    "github_pat_",
    "xoxa-",
    "xoxb-",
    "xoxp-",
    "xoxr-",
    "glpat-",
    "AKIA",
    "ya29.",
    "eyJ",
];

/// A Slack incoming webhook URL holds its secret in the path after this.
const SLACK_HOOK: &str = "hooks.slack.com/services/";

/// Key names whose value is a secret wherever it appears as `key=value`, `key: value` or
/// `"key": "value"` (compared lower-case, as a substring of the key).
pub const SECRET_KEYS: &[&str] = &[
    "token",
    "secret",
    "password",
    "passwd",
    "authorization",
    "api_key",
    "apikey",
    "api-key",
    "cookie",
    "session",
    "signature",
    "private",
    "credential",
    "dsn",
    "challenge",
    "account_id",
];

/// Words that announce a credential in the next word: `Bearer abc…`.
const SCHEMES: &[&str] = &["bearer", "basic", "token"];

/// An unbroken run of key-like characters this long, with letters and digits, is a secret.
pub const LONG_RUN: usize = 32;

fn word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "_-+/=.~@%:".contains(c)
}

fn run_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "_=+-".contains(c)
}

/// Pattern redaction, then the `known` secrets (each at least [`crate::MIN_SECRET_LEN`]).
pub fn scrub_text_with(text: &str, known: &[&str]) -> String {
    let mut out = scrub_text(text);
    for k in known {
        if k.len() >= crate::MIN_SECRET_LEN {
            out = out.replace(k, REDACTED);
        }
    }
    out
}

/// Replaces token-like words, `key=value` secrets, emails, IPv4 addresses and the user name
/// in home folders.
pub fn scrub_text(text: &str) -> String {
    let text = url_credentials(text);
    let text = home_folders(&text);
    let text = key_values(&text);
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    let mut after_scheme = false;
    let flush = |word: &mut String, out: &mut String, after_scheme: &mut bool| {
        if word.is_empty() {
            return;
        }
        let lower = word.to_ascii_lowercase();
        if *after_scheme && word.len() >= 8 {
            out.push_str(REDACTED);
            *after_scheme = false;
        } else {
            out.push_str(&scrub_word(word));
            *after_scheme = SCHEMES.contains(&lower.as_str());
        }
        word.clear();
    };
    for c in text.chars() {
        if word_char(c) {
            word.push(c);
        } else {
            flush(&mut word, &mut out, &mut after_scheme);
            if !c.is_whitespace() {
                after_scheme = false;
            }
            out.push(c);
        }
    }
    flush(&mut word, &mut out, &mut after_scheme);
    out
}

/// One word: a token prefix, an email, an address, or a long opaque run inside it.
fn scrub_word(word: &str) -> String {
    // A Slack incoming webhook's path is its secret: everything after `/services/` goes.
    if let Some(i) = word.find(SLACK_HOOK) {
        return format!("{}{SLACK_HOOK}{REDACTED}", &word[..i]);
    }
    for p in SECRET_PREFIXES {
        if let Some(i) = word.find(p) {
            let at_start = i == 0 || !word[..i].ends_with(|c: char| c.is_ascii_alphanumeric());
            let rest = word[i + p.len()..]
                .chars()
                .take_while(|c| run_char(*c) || *c == '.')
                .count();
            if at_start && rest >= 8 {
                let end = i + p.len() + rest;
                return format!("{}{REDACTED}{}", &word[..i], scrub_word(&word[end..]));
            }
        }
    }
    if let Some(at) = word.find('@') {
        let (user, host) = (&word[..at], &word[at + 1..]);
        if !user.is_empty() && host.contains('.') && !host.starts_with('.') {
            return "[email]".into();
        }
    }
    let host = word.split(':').next().unwrap_or("").trim_end_matches('.');
    if is_ipv4(host) && host != "127.0.0.1" && host != "0.0.0.0" {
        return word.replacen(host, "[ip]", 1);
    }
    long_runs(word)
}

/// Replaces each run of [`LONG_RUN`] or more key characters that mixes letters and digits.
fn long_runs(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    let mut run = String::new();
    let end_run = |run: &mut String, out: &mut String| {
        let letters = run.chars().any(|c| c.is_ascii_alphabetic());
        let digits = run.chars().any(|c| c.is_ascii_digit());
        if run.len() >= LONG_RUN && letters && digits {
            out.push_str(REDACTED);
        } else {
            out.push_str(run);
        }
        run.clear();
    };
    for c in word.chars() {
        if run_char(c) {
            run.push(c);
        } else {
            end_run(&mut run, &mut out);
            out.push(c);
        }
    }
    end_run(&mut run, &mut out);
    out
}

fn is_ipv4(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() == 4
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 3 && p.parse::<u8>().is_ok())
}

/// The password in every `scheme://user:password@host` URL in `text` becomes `[redacted]`:
/// a database URL such as `RELAY_DATABASE_URL`
/// (`postgres://relay:<password>@db:5432/agent_relay`), wherever it appears. The user name,
/// host, port and path stay, so a report still says which server was meant.
pub fn url_credentials(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("://") {
        let start = i + 3;
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        // The authority ends at the path, query, fragment, or anything a URL cannot hold.
        let end = rest
            .find(|c: char| {
                matches!(c, '/' | '?' | '#' | '"' | '\'' | '<' | '>' | '`') || c.is_whitespace()
            })
            .unwrap_or(rest.len());
        let authority = &rest[..end];
        match authority.rfind('@') {
            Some(at) => {
                let userinfo = &authority[..at];
                match userinfo.find(':') {
                    Some(colon) if colon + 1 < userinfo.len() => {
                        out.push_str(&userinfo[..=colon]);
                        out.push_str(REDACTED);
                    }
                    _ => out.push_str(userinfo),
                }
                out.push_str(&authority[at..]);
            }
            None => out.push_str(authority),
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// `/home/<name>/`, `/Users/<name>/` and `C:\Users\<name>\` lose the name.
fn home_folders(text: &str) -> String {
    let mut out = text.to_string();
    for (marker, sep) in [("/home/", '/'), ("/Users/", '/'), ("\\Users\\", '\\')] {
        let mut result = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(i) = rest.find(marker) {
            result.push_str(&rest[..i + marker.len()]);
            rest = &rest[i + marker.len()..];
            let name_len = rest
                .find(|c: char| c == sep || c.is_whitespace() || c == '"' || c == '\'')
                .unwrap_or(rest.len());
            if name_len > 0 && rest[name_len..].starts_with(sep) {
                result.push_str("[user]");
                rest = &rest[name_len..];
            }
        }
        result.push_str(rest);
        out = result;
    }
    out
}

/// `token=abc`, `"password": "abc"`, `Cookie: a=b; c=d` and the like lose their value.
fn key_values(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut i = 0;
    while i < bytes.len() {
        // Bytes, not str: `i` steps one byte at a time and may sit inside a multi-byte character.
        let Some(key) = SECRET_KEYS
            .iter()
            .find(|k| lower.as_bytes()[i..].starts_with(k.as_bytes()))
        else {
            i += 1;
            continue;
        };
        // The key may go on (`access_token`, `session_id`); find where the name ends.
        let mut j = i + key.len();
        while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || b"_-".contains(&bytes[j])) {
            j += 1;
        }
        // Counts are not secrets: `input_tokens: 12`.
        if lower[i..j].ends_with("tokens") {
            i = j;
            continue;
        }
        let mut k = j;
        if k < bytes.len() && (bytes[k] == b'"' || bytes[k] == b'\'') {
            k += 1;
        }
        while k < bytes.len() && bytes[k] == b' ' {
            k += 1;
        }
        if k >= bytes.len() || !(bytes[k] == b'=' || bytes[k] == b':') {
            i = j;
            continue;
        }
        k += 1;
        while k < bytes.len() && bytes[k] == b' ' {
            k += 1;
        }
        let quote = (k < bytes.len() && (bytes[k] == b'"' || bytes[k] == b'\'')).then(|| bytes[k]);
        if quote.is_some() {
            k += 1;
        }
        let start = k;
        let header = lower[i..j].contains("cookie") || lower[i..j].contains("authorization");
        while k < bytes.len() {
            let b = bytes[k];
            let stop = match quote {
                Some(q) => b == q,
                None if header => b == b'\n' || b == b'\r' || b == b'"',
                None => b" ,;&}\n\r\t\"'".contains(&b),
            };
            if stop {
                break;
            }
            k += 1;
        }
        if k > start {
            out.push_str(&text[copied..start]);
            out.push_str(REDACTED);
            copied = k;
        }
        i = k.max(j);
    }
    out.push_str(&text[copied..]);
    out
}

/// Event tags that pass, by name; every other tag is dropped.
pub const EVENT_TAGS: &[&str] = &[
    "request_id",
    "device",
    "provider",
    "component",
    "source",
    "app_version",
    "os",
    "kind",
    "status",
    "route",
];

/// Event fields that never pass: they hold what a request carried, who sent it, or where.
const EVENT_DROP: &[&str] = &[
    "request",
    "user",
    "server_name",
    "breadcrumbs",
    "modules",
    "template",
    "debug_meta",
    "spans",
    "measurements",
];

/// Fields of a stack frame (or anywhere) that never pass: source lines and local values.
const FRAME_DROP: &[&str] = &[
    "vars",
    "pre_context",
    "context_line",
    "post_context",
    "data",
];

/// Fields kept as they are: ids, times and SDK names, which the scrubber would mangle.
const KEEP: &[&str] = &[
    "event_id",
    "timestamp",
    "start_timestamp",
    "received",
    "level",
    "platform",
    "release",
    "environment",
    "dist",
    "sdk",
    "lineno",
    "colno",
    "in_app",
    "fingerprint",
];

/// Scrubs a Sentry event (its JSON form) in place before it leaves the machine: no request
/// (headers, body, cookies, query string), no user or IP, no host name, no breadcrumbs or
/// source lines; only the tags in [`EVENT_TAGS`]; only the OS and runtime contexts; every
/// other string through [`scrub_text_with`]. Anything that is not an object becomes null.
pub fn scrub_event(event: &mut serde_json::Value, known: &[&str]) {
    use serde_json::Value;
    let Some(obj) = event.as_object_mut() else {
        *event = Value::Null;
        return;
    };
    for k in EVENT_DROP {
        obj.remove(*k);
    }
    match obj.get_mut("tags") {
        Some(Value::Object(tags)) => {
            tags.retain(|k, v| EVENT_TAGS.contains(&k.as_str()) && v.is_string());
            for v in tags.values_mut() {
                if let Value::String(s) = v {
                    *s = scrub_text_with(s, known).chars().take(200).collect();
                }
            }
        }
        Some(_) => {
            obj.remove("tags");
        }
        None => {}
    }
    if let Some(Value::Object(contexts)) = obj.get_mut("contexts") {
        contexts.retain(|k, _| ["os", "runtime", "rust", "device"].contains(&k.as_str()));
        for (k, c) in contexts.iter_mut() {
            let keep: &[&str] = match k.as_str() {
                "device" => &["type", "arch", "family"],
                _ => &["type", "name", "version", "channel"],
            };
            if let Value::Object(m) = c {
                m.retain(|f, v| keep.contains(&f.as_str()) && v.is_string());
            }
        }
    } else {
        obj.remove("contexts");
    }
    if let Some(Value::Object(extra)) = obj.get_mut("extra") {
        extra.retain(|k, _| {
            let k = k.to_ascii_lowercase();
            !SECRET_KEYS.iter().any(|s| k.contains(s))
        });
    }
    for (k, v) in obj.iter_mut() {
        if !KEEP.contains(&k.as_str()) {
            scrub_value(v, known);
        }
    }
}

fn scrub_value(v: &mut serde_json::Value, known: &[&str]) {
    use serde_json::Value;
    match v {
        Value::String(s) => *s = scrub_text_with(s, known),
        Value::Array(items) => items.iter_mut().for_each(|i| scrub_value(i, known)),
        Value::Object(m) => {
            m.retain(|k, _| !FRAME_DROP.contains(&k.as_str()));
            for (k, i) in m.iter_mut() {
                if !KEEP.contains(&k.as_str()) && !k.ends_with("_addr") {
                    scrub_value(i, known);
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn database_url_passwords_never_pass() {
        let url = "postgres://relay:Zq7hunter2pass@db:5432/agent_relay";
        assert_eq!(
            url_credentials(url),
            "postgres://relay:[redacted]@db:5432/agent_relay"
        );
        // In an error line, in a key=value pair, quoted, with an encoded '@' and twice.
        for text in [
            format!("Cannot reach the database at {url}: connection refused"),
            format!("RELAY_DATABASE_URL={url}"),
            format!("{{\"url\": \"{url}\"}}"),
            "postgresql://u:p%40ss%3Aw0rd@db.internal/x?sslmode=disable".into(),
            format!("{url} and postgres://admin:Zq7other99@10.0.0.5:5432/x"),
            "host=db user=relay password=Zq7hunter2pass dbname=agent_relay".into(),
        ] {
            let out = scrub_text(&text);
            for secret in ["Zq7hunter2pass", "p%40ss", "w0rd", "Zq7other99"] {
                assert!(!out.contains(secret), "{secret} passed in {out}");
            }
        }
        // Who and where stay, so the report still names the server.
        let out = scrub_text(&format!("Cannot reach the database at {url}"));
        assert!(
            out.contains("postgres://relay:[redacted]@db:5432/agent_relay"),
            "{out}"
        );
        // URLs without a password are left as they are.
        for plain in [
            "https://relay.example.com/api/state",
            "postgres://relay@db/agent_relay",
            "http://key@bugsink:8000/1",
        ] {
            assert_eq!(url_credentials(plain), plain);
        }
    }

    #[test]
    fn multibyte_text_does_not_panic() {
        let out = scrub_text("Agent Relay · up 8s ✓ token=abc123 — naïve ünïcödé 日本");
        assert!(!out.contains("abc123"));
        assert!(out.contains("日本"));
    }

    #[test]
    fn events_lose_requests_users_and_secrets() {
        let mut e = serde_json::json!({
            "event_id": "0123456789abcdef0123456789abcdef",
            "message": "upstream failed for sk-ant-oat01-abcdefgh12345678 at /home/alice/x",
            "server_name": "alices-laptop",
            "user": {"ip_address": "203.0.113.9", "email": "a@example.com"},
            "request": {"headers": {"Authorization": "Bearer abc"}, "data": "prompt", "cookies": "x=y",
                        "query_string": "token=abc"},
            "breadcrumbs": {"values": [{"message": "prompt text"}]},
            "tags": {"request_id": "req_0123456789abcdef", "person": "Alice", "device": "dev_1a2b3c"},
            "contexts": {"os": {"type": "os", "name": "Linux", "version": "6.1", "kernel_version": "x"},
                         "device": {"type": "device", "name": "alices-laptop", "arch": "aarch64"},
                         "app": {"type": "app", "app_name": "x"}},
            "extra": {"api_key": "k", "count": 3, "note": "Bearer abcdefghijklmnop"},
            "exception": {"values": [{"type": "Error", "value": "token=xyz",
                "stacktrace": {"frames": [{"function": "f", "abs_path": "/home/alice/src/a.rs",
                    "lineno": 3, "context_line": "let key = \"secret\";", "vars": {"k": "v"},
                    "instruction_addr": "0x00007f0123456789"}]}}]},
        });
        scrub_event(&mut e, &[]);
        let text = e.to_string();
        for gone in [
            "sk-ant",
            "alice",
            "203.0.113.9",
            "a@example.com",
            "Bearer abc",
            "prompt",
            "x=y",
            "token=abc",
            "Alice",
            "kernel_version",
            "app_name",
            "api_key",
            "abcdefghijklmnop",
            "xyz",
            "secret",
            "vars",
        ] {
            assert!(!text.contains(gone), "{gone} in {text}");
        }
        assert_eq!(e["event_id"], "0123456789abcdef0123456789abcdef");
        assert_eq!(e["tags"]["request_id"], "req_0123456789abcdef");
        assert_eq!(e["tags"]["device"], "dev_1a2b3c");
        assert_eq!(e["contexts"]["os"]["name"], "Linux");
        assert_eq!(e["contexts"]["device"]["arch"], "aarch64");
        assert_eq!(e["extra"]["count"], 3);
        let frame = &e["exception"]["values"][0]["stacktrace"]["frames"][0];
        assert_eq!(frame["lineno"], 3);
        assert_eq!(frame["abs_path"], "/home/[user]/src/a.rs");
        assert_eq!(frame["instruction_addr"], "0x00007f0123456789");
        let mut not_object = serde_json::json!([1, 2]);
        scrub_event(&mut not_object, &[]);
        assert!(not_object.is_null());
    }

    fn clean(text: &str) -> String {
        scrub_text(text)
    }

    #[test]
    fn token_prefixes_are_removed() {
        let t = clean("login sk-ant-oat01-abcdefgh12345678 failed, invite inv_AbCdEfGh12345678x");
        assert!(!t.contains("sk-ant"), "{t}");
        assert!(!t.contains("inv_AbCd"), "{t}");
        assert!(t.contains("login [redacted] failed"), "{t}");
    }

    #[test]
    fn slack_tokens_are_removed() {
        // A bot token as the gateway holds it, a user token, and one passed as a known secret
        // inside an error from the Slack call.
        let bot = concat!("xoxb-", "1234567890-0987654321-AbCdEfGhIjKlMnOpQrStUv");
        let t = clean(&format!(
            "chat.postMessage failed with {bot} (channel C0123ABC)"
        ));
        assert!(!t.contains("xoxb-") && !t.contains("AbCdEf"), "{t}");
        assert!(t.contains("C0123ABC"), "{t}");
        let t = clean("users.list as xoxp-1111-2222-3333-abcdef0123 refused");
        assert!(!t.contains("xoxp-") && !t.contains("abcdef0123"), "{t}");
        let t = clean(&format!("Authorization: Bearer {bot}"));
        assert!(!t.contains("xoxb-"), "{t}");
        let t = scrub_text_with(&format!("slack said {bot}."), &[bot]);
        assert!(!t.contains("AbCdEf"), "{t}");
    }

    #[test]
    fn slack_webhooks_are_removed() {
        let hook = concat!(
            "https://hooks.slack.com/services/",
            "T0AAAA1111/B0BBBB2222/Ab12Cd34Ef56Gh78Ij90Kl12"
        );
        let t = clean(&format!("posting to {hook} failed"));
        assert!(!t.contains("T0AAAA1111") && !t.contains("Ab12Cd34"), "{t}");
        assert!(
            t.contains("posting to https://hooks.slack.com/services/[redacted] failed"),
            "{t}"
        );
        let t = clean(&format!("url=\"{hook}\""));
        assert!(!t.contains("Ab12Cd34"), "{t}");
    }

    #[test]
    fn short_ids_stay() {
        let t = clean("request req_a1b2c3d4e5f6 on dnr_a1b2c3 for csm_d4e5f6 device dev_1a2b3c");
        assert_eq!(
            t,
            "request req_a1b2c3d4e5f6 on dnr_a1b2c3 for csm_d4e5f6 device dev_1a2b3c"
        );
    }

    #[test]
    fn bearer_and_key_values_are_removed() {
        let t = clean("Authorization: Bearer abcdefghijkl and token=xyz123 &password=hunter2;");
        assert!(!t.contains("abcdefghijkl"), "{t}");
        assert!(!t.contains("xyz123"), "{t}");
        assert!(!t.contains("hunter2"), "{t}");
        let j = clean(r#"{"access_token": "opaque-value", "refresh_token":"r1", "ok": 1}"#);
        assert!(!j.contains("opaque-value") && !j.contains("\"r1\""), "{j}");
        assert!(j.contains("\"ok\": 1"), "{j}");
        let c = clean("Cookie: relay_admin=abc; other=def\nnext line");
        assert!(!c.contains("abc") && c.contains("next line"), "{c}");
    }

    #[test]
    fn long_opaque_runs_emails_and_addresses_are_removed() {
        let t =
            clean("key 0123456789abcdef0123456789abcdef from bob@example.com at 203.0.113.9:443");
        assert!(!t.contains("0123456789abcdef"), "{t}");
        assert!(t.contains("[email]") && t.contains("[ip]:443"), "{t}");
        assert!(clean("bind 127.0.0.1:8787").contains("127.0.0.1"));
        // Words without digits, and paths, are not long runs.
        let p = clean("/usr/local/share/agent-relay/releases/latest.json");
        assert_eq!(p, "/usr/local/share/agent-relay/releases/latest.json");
    }

    #[test]
    fn home_folders_lose_the_name() {
        let t = clean(
            "at /home/alice/.cargo/registry/src/lib.rs and /Users/bob/x and C:\\Users\\carol\\y",
        );
        assert!(
            !t.contains("alice") && !t.contains("bob") && !t.contains("carol"),
            "{t}"
        );
        assert!(t.contains("/home/[user]/.cargo"), "{t}");
    }

    #[test]
    fn known_secrets_go_too() {
        let t = scrub_text_with(
            "the admin token is plain-words-here ok",
            &["plain-words-here"],
        );
        assert_eq!(t, "the admin token is [redacted] ok");
    }

    #[test]
    fn hosted_access_material_is_removed() {
        // Gateway-direct: the owner capability (in a link fragment or a header), an uploaded
        // `hosted_token` frame, and a provider error echoing the bearer or an account id.
        let owner = "hown_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let t = clean(&format!(
            "open https://relay.example/owner#{owner} then Authorization: Bearer {owner}"
        ));
        assert!(!t.contains("hown_0123") && !t.contains("89abcdef"), "{t}");
        let frame = r#"{"type":"hosted_token","challenge":"c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00","access_token":"opaque.access-canary","expires_at":1800000000,"chatgpt_account_id":"acct-canary"}"#;
        let t = clean(frame);
        for gone in ["c0ffee00", "opaque.access-canary", "acct-canary"] {
            assert!(!t.contains(gone), "{gone} in {t}");
        }
        assert!(t.contains("1800000000"), "{t}");
        let t =
            clean("upstream 401 for ya29.a0AfB_canary-google-access with account_id=acct-canary");
        assert!(!t.contains("ya29.a0") && !t.contains("acct-canary"), "{t}");
    }

    #[test]
    fn jwts_are_removed() {
        let t = clean("got eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig_value back");
        assert!(!t.contains("eyJ"), "{t}");
    }
}
