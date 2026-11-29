//! Delivery of durable browser vouches over the paired-machine private channel.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};

use super::authz::envelope::HOST_SCOPE;
use super::authz::store::{now_secs, Store};
use super::authz::vouch::VouchOp;
use super::machines::Net;

pub(super) async fn drain(net: &Net<'_>, dir: &Path) -> Result<()> {
    let mut store = Store::open(dir)?;
    store.refresh_vouch_queue(now_secs())?;
    for target in store.all_pending_vouch_targets()? {
        let Some(pair) = store.paired_machine(&target)? else {
            store.discard_unpaired_vouches(&target)?;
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
                    if status == "executed" && detail.as_deref() == Some("vouch acknowledged") =>
                {
                    store.acknowledge_vouch(&target, &row.cred_id, row.seq, now_secs())?;
                }
                Ok((status, detail))
                    if status == "refused"
                        && detail.as_deref() == Some("unknown operation")
                        && row.op == VouchOp::Grant =>
                {
                    // The unsigned directory cannot claim this. The channel
                    // reply is signed by this exact paired peer.
                    store.discard_unsupported_grant(&target, &row.cred_id, row.seq)?;
                    break;
                }
                result => {
                    let error = match result {
                        Ok(_) => "peer did not acknowledge".to_owned(),
                        Err(_) => "private connection failed".to_owned(),
                    };
                    store.record_vouch_attempt(
                        &target,
                        &row.cred_id,
                        row.seq,
                        now_secs(),
                        &error,
                    )?;
                    if row.attempts == 0 && row.op == VouchOp::Withdraw {
                        eprintln!(
                            "Browser vouch {:?} pending for {} ({error})",
                            row.op, pair.label
                        );
                    }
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
    let net = Net {
        http: &client,
        server: &server,
        cookie: cookie.as_deref(),
    };
    if let Err(error) = resync(&dir, None) {
        eprintln!("Browser vouch resync: {error:#}");
    }
    let mut previous_pending = 0;
    loop {
        // Report the durable backlog before starting delivery. A stalled
        // earlier sequence must not hide a withdrawal behind it.
        if let Ok(pending) =
            Store::open(&dir).and_then(|store| store.pending_vouch_withdrawal_count())
        {
            if pending > 0 && pending != previous_pending {
                eprintln!("Browser key withdrawals pending: {pending}");
            }
            previous_pending = pending;
        }
        if let Err(error) = drain(&net, &dir).await {
            eprintln!("Browser vouch delivery: {error:#}");
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

pub(super) fn resync(dir: &Path, target: Option<&str>) -> Result<()> {
    Store::open(dir)?.resync_vouch_grants(target, now_secs())
}
