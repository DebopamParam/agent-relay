//! "Send logs" (build plan M6). The app's full log leaves the device only when its person
//! pressed Send logs (the app sends `logs_offer`) or the admin pressed it on the device's row.
//! Either way the gateway answers with `logs_request`, a one-use token good for 15 minutes,
//! and the app posts a zip of its log and a short info file to `POST /v2/logs` in chunks of
//! at most 8 MiB. Log lines carry ids, counts and timings, never prompts or keys; the lines
//! pass [`provider::scrub_text`] once more on the way out.

use crate::config::Device;
use crate::net::Target;
use bytes::Bytes;
use protocol::messages::{MAX_LOG_CHUNK, MAX_LOG_UPLOAD};
use std::sync::Arc;

/// Makes the zip to upload. The desktop app and the `relay` binary each set theirs; the
/// default is [`bundle`] of the process's log file.
pub type Source = Arc<dyn Fn(&Device) -> Result<Vec<u8>, String> + Send + Sync>;

/// The log file [`crate::log_to`] writes (its last [`crate::LOG_LIMIT`] or so), scrubbed, and
/// `info.txt`: the app's version and the OS, nothing else (D6 in `docs/SECURITY.md`). The
/// gateway knows which device sent it from the upload's one-use token.
pub fn bundle(_device: &Device) -> Result<Vec<u8>, String> {
    let log = crate::log_path()
        .and_then(|p| std::fs::read(p).ok())
        .unwrap_or_default();
    let zip = archive(&log);
    if zip.len() as u64 > MAX_LOG_UPLOAD {
        return Err("The logs are too large to send.".into());
    }
    Ok(zip)
}

/// The zip of a log and its `info.txt`, every line scrubbed. The same for a log that is sent
/// and for one the person saves to hand over.
pub(crate) fn archive(log: &[u8]) -> Vec<u8> {
    let log: String = String::from_utf8_lossy(log)
        .lines()
        .map(|l| provider::scrub_text(l) + "\n")
        .collect();
    crate::zip::store(&[("app.log", log.as_bytes()), ("info.txt", info().as_bytes())])
}

fn info() -> String {
    provider::scrub_text(&format!(
        "version {}\nos {}\n",
        crate::config::version(),
        crate::config::os()
    ))
}

/// Uploads `zip` with the token from `logs_request`, chunk by chunk. A chunk the gateway did
/// not take is sent again from where it stopped, at most three times in a row.
pub async fn upload(target: &Target, token: &str, zip: &[u8]) -> Result<(), String> {
    let total = zip.len() as u64;
    if total == 0 || total > MAX_LOG_UPLOAD {
        return Err("Nothing to send, or too large.".into());
    }
    let mut offset = 0u64;
    let mut tries = 0;
    while offset < total {
        let end = (offset + MAX_LOG_CHUNK).min(total);
        let chunk = Bytes::copy_from_slice(&zip[offset as usize..end as usize]);
        let headers = vec![
            ("authorization".to_string(), format!("Bearer {token}")),
            ("content-type".to_string(), "application/zip".to_string()),
            ("x-relay-offset".to_string(), offset.to_string()),
            ("x-relay-total".to_string(), total.to_string()),
        ];
        let answer = match crate::net::request(target, "POST", "/v2/logs", &headers, chunk).await {
            Ok(mut r) => {
                let body = r.read_limited(4096).await.unwrap_or_default();
                let v: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
                Ok((r.status, v))
            }
            Err(e) => Err(e.kind().to_string()),
        };
        match answer {
            Ok((200, v)) => {
                offset = v["received"].as_u64().unwrap_or(end).min(total);
                tries = 0;
                if v["done"].as_bool() == Some(true) {
                    return Ok(());
                }
            }
            Ok((409, v)) if v["received"].is_u64() && tries < 3 => {
                offset = v["received"].as_u64().unwrap_or(0).min(total);
                tries += 1;
            }
            Ok((status, v)) => {
                let msg = v["error"]["message"].as_str().unwrap_or("").to_string();
                return Err(format!("The gateway refused the logs ({status}) {msg}")
                    .trim()
                    .to_string());
            }
            Err(_) if tries < 3 => {
                tries += 1;
                tokio::time::sleep(std::time::Duration::from_secs(1 << tries)).await;
            }
            Err(e) => return Err(format!("Cannot reach the gateway ({e})")),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /// D6: what a device sends about itself is its version and OS, and the log is scrubbed.
    #[test]
    fn the_info_file_names_no_gateway_device_or_person() {
        assert_eq!(
            super::info(),
            format!(
                "version {}\nos {}\n",
                crate::config::version(),
                crate::config::os()
            )
        );
        let zip = super::archive(b"kept line\ntoken sk-ant-oat01-abcdefghijklmnopqrstuvwxyz0123\n");
        let text = String::from_utf8_lossy(&zip);
        assert!(text.contains("kept line"));
        assert!(!text.contains("abcdefghijklmnopqrstuvwxyz"));
        for word in ["gateway ", "device ", "http"] {
            assert!(!text.contains(word), "{word}");
        }
    }
}
