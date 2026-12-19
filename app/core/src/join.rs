//! `relay join <invite link>`: makes the device key, proves it holds it, and trades the
//! one-time invite for a device id at `POST /v2/join`. The key stays in `device.key`
//! (mode 600); the invite is spent and useless to anyone who copies it later.

use crate::config::{self, Device, Paths};
use crate::net::{self, Target};
use bytes::Bytes;
use protocol::messages::{JoinRequest, JoinResponse};
use protocol::DeviceKey;

/// The gateway and the invite token of a join link: `https://relay.example/join#inv_...`
/// (the token in the fragment never reaches a server log), `.../join/inv_...`, or the
/// desktop app's deep link `relay://join/inv_...?gateway=https%3A%2F%2Frelay.example`.
pub fn parse_link(link: &str) -> Result<(String, String), String> {
    let bad = || {
        "That is not an invite link. It looks like https://relay.example/join#inv_...".to_string()
    };
    let link = link.trim();
    if let Some(rest) = link.strip_prefix("relay://join/") {
        let (token, query) = rest.split_once('?').unwrap_or((rest, ""));
        let gateway = query
            .split('&')
            .find_map(|kv| kv.strip_prefix("gateway="))
            .and_then(percent_decode)
            .ok_or_else(bad)?;
        let gateway = gateway.trim_end_matches('/').to_string();
        let token = token.trim_matches('/').to_string();
        if !token.starts_with("inv_") || token.len() > 128 || token.contains(['/', '#']) {
            return Err(bad());
        }
        Target::parse(&gateway)?;
        return Ok((gateway, token));
    }
    let (base, token) = match link.split_once('#') {
        Some((base, token)) => (base.to_string(), token.to_string()),
        None => {
            let (base, token) = link.rsplit_once("/join/").ok_or_else(bad)?;
            (format!("{base}/join"), token.to_string())
        }
    };
    let base = base.trim_end_matches('/');
    let gateway = base.strip_suffix("/join").ok_or_else(bad)?.to_string();
    let token = token.trim_matches('/').to_string();
    if !token.starts_with("inv_") || token.len() > 128 {
        return Err(bad());
    }
    Target::parse(&gateway)?;
    Ok((gateway, token))
}

/// `%XX` decoding of a query value (`+` is a space). None for a broken escape or text that
/// is not UTF-8.
fn percent_decode(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// Joins and saves the device. `name` is what the dashboard shows.
pub async fn join(paths: &Paths, link: &str, name: &str) -> Result<Device, String> {
    if crate::circle::configured(paths) {
        return Err("Use a separate app home for gateway membership".into());
    }
    let (gateway, token) = parse_link(link)?;
    let target = Target::parse(&gateway)?;
    let key = DeviceKey::generate();
    let body = JoinRequest {
        invite: token.clone(),
        public_key: key.public_b64(),
        proof: key.sign_join(&token),
        name: name.to_string(),
    };
    let body = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
    let headers = [("content-type".to_string(), "application/json".to_string())];
    let (status, raw) = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let mut resp = net::request(&target, "POST", "/v2/join", &headers, Bytes::from(body))
            .await
            .map_err(|e| format!("Cannot reach {gateway}: {e}"))?;
        let raw = resp.read_limited(64 * 1024).await.unwrap_or_default();
        Ok::<_, String>((resp.status, raw))
    })
    .await
    .map_err(|_| {
        format!("Timed out waiting for {gateway}. Check the address and your connection, then try again.")
    })??;
    let error = serde_json::from_slice::<serde_json::Value>(&raw)
        .ok()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(String::from))
        .unwrap_or_default();
    match status {
        200 => {}
        409 if error == "pool_limit" => {
            return Err(
                "The relay already has as many sharing devices as it allows. Ask the admin.".into(),
            )
        }
        409 => {
            return Err(
                "This invite was already used on another device. Ask the admin for a new one."
                    .into(),
            )
        }
        401 => {
            return Err(
                "This invite is unknown or has expired. Ask the admin for a new one.".into(),
            )
        }
        429 => {
            return Err(
                "Too many tries from this address. Wait a few minutes and try again.".into(),
            )
        }
        s => return Err(format!("The gateway refused the invite ({s}).")),
    }
    let joined: JoinResponse = serde_json::from_slice(&raw)
        .map_err(|_| "The gateway sent an unreadable answer.".to_string())?;
    let device = Device {
        gateway,
        device_id: joined.device_id,
        person: joined.person,
        roles: joined.roles,
        own_donor: joined.own_donor,
    };
    config::make_dir(&paths.home).map_err(|e| e.to_string())?;
    config::store_device_key(paths, &key)
        .map_err(|e| format!("Cannot save the device key: {e}"))?;
    config::write_json(&paths.device(), &device).map_err(|e| e.to_string())?;
    Ok(device)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_parse() {
        assert_eq!(
            parse_link("https://relay.example/join#inv_abc").unwrap(),
            ("https://relay.example".into(), "inv_abc".into())
        );
        assert_eq!(
            parse_link("http://127.0.0.1:14787/base/join/inv_abc").unwrap(),
            ("http://127.0.0.1:14787/base".into(), "inv_abc".into())
        );
        assert!(parse_link("https://relay.example/#inv_abc").is_err());
        assert!(parse_link("https://relay.example/join#dnr_abc").is_err());
        assert!(parse_link("relay.example/join#inv_abc").is_err());
    }

    #[test]
    fn deep_links_parse() {
        assert_eq!(
            parse_link("relay://join/inv_abc?gateway=https%3A%2F%2Frelay.example").unwrap(),
            ("https://relay.example".into(), "inv_abc".into())
        );
        assert_eq!(
            parse_link("relay://join/inv_abc/?x=1&gateway=http://127.0.0.1:14787/").unwrap(),
            ("http://127.0.0.1:14787".into(), "inv_abc".into())
        );
        assert!(parse_link("relay://join/inv_abc").is_err());
        assert!(parse_link("relay://join/dnr_abc?gateway=https://relay.example").is_err());
        assert!(parse_link("relay://join/inv_abc?gateway=ftp%3A%2F%2Fx").is_err());
        assert!(parse_link("relay://join/inv_abc?gateway=%zz").is_err());
        assert!(parse_link("relay://other/inv_abc?gateway=https://relay.example").is_err());
    }
}
