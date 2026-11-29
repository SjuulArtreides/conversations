//! Delivery of durable browser vouches over the paired-machine private channel.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};

use super::authz::envelope::HOST_SCOPE;
use super::authz::store::{now_secs, Store};
use super::machines::Net;

// Enable delivery with the withdrawal path. Until then, the host may queue
// grants locally, but never sends them.
pub(super) const SEND_ENABLED: bool = cfg!(test);

pub(super) async fn drain(net: &Net<'_>, dir: &Path) -> Result<()> {
    let mut store = Store::open(dir)?;
    for target in store.all_pending_vouch_targets()? {
        let Some(pair) = store.paired_machine(&target)? else {
            store.clear_vouch_outbox_for_target(&target)?;
            continue;
        };
        for row in store.pending_vouches(&target)? {
            let args = serde_json::json!({
                "payload": B64.encode(&row.payload),
                "signature": B64.encode(&row.signature),
            });
            let result = super::machines::send(
                net,
                dir,
                &pair.host_key,
                HOST_SCOPE,
                "machine.vouch",
                args,
                60,
            )
            .await;
            match result {
                Ok((status, detail))
                    if status == "executed"
                        || (status == "refused"
                            && detail.as_deref() == Some("unknown operation")) =>
                {
                    store.clear_vouch_outbox(&target, &row.cred_id, row.seq)?;
                }
                result => {
                    let error = match result {
                        Ok((status, _)) => status,
                        Err(error) => error.to_string(),
                    };
                    store.record_vouch_attempt(&target, &row.cred_id, now_secs(), &error)?;
                    // Later sequences would make this one stale at the receiver.
                    break;
                }
            }
        }
    }
    Ok(())
}

pub(super) async fn run_loop(
    dir: PathBuf,
    server: String,
    client: reqwest::Client,
    cookie: Option<String>,
) {
    if !SEND_ENABLED {
        return;
    }
    let net = Net {
        http: &client,
        server: &server,
        cookie: cookie.as_deref(),
    };
    if let Err(error) = resync(&dir, None) {
        eprintln!("Browser vouch resync: {error:#}");
    }
    loop {
        if let Err(error) = drain(&net, &dir).await {
            eprintln!("Browser vouch delivery: {error:#}");
        }
        tokio::time::sleep(Duration::from_secs(45)).await;
    }
}

pub(super) fn resync(dir: &Path, target: Option<&str>) -> Result<()> {
    Store::open(dir)?.resync_vouch_grants(target, now_secs())
}
