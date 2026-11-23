//! `relay join <invite link>`: makes the device key, proves it holds it, and trades the
//! one-time invite for a device id at `POST /v2/join`. The key stays in `device.key`
//! (mode 600); the invite is spent and useless to anyone who copies it later.

use crate::config::{self, Device, Paths};
use crate::net::{self, Target};
use bytes::Bytes;
use protocol::messages::{JoinRequest, JoinResponse};
use protocol::DeviceKey;

/// The gateway and the invite token of a join link: `https://relay.example/join#inv_...`
/// (the token in the fragment never reaches a server log) or `.../join/inv_...`.
pub fn parse_link(link: &str) -> Result<(String, String), String> {
    let bad = || {
        "That is not an invite link. It looks like https://relay.example/join#inv_...".to_string()
    };
    let link = link.trim();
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

/// Joins and saves the device. `name` is what the dashboard shows.
pub async fn join(paths: &Paths, link: &str, name: &str) -> Result<Device, String> {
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
    let mut resp = net::request(&target, "POST", "/v2/join", &headers, Bytes::from(body))
        .await
        .map_err(|e| format!("Cannot reach {gateway}: {e}"))?;
    let raw = resp.read_limited(64 * 1024).await.unwrap_or_default();
    let error = serde_json::from_slice::<serde_json::Value>(&raw)
        .ok()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(String::from))
        .unwrap_or_default();
    match resp.status {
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
    config::save_key(&paths.key(), &key).map_err(|e| format!("Cannot save the device key: {e}"))?;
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
}
