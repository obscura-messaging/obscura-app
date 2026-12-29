//! Loops that run for as long as the client does. Each holds it only while working, so that it can
//! be dropped.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::ObscuraClient;
use crate::crypto::prekeys;
use crate::runtime::spawn;

const SWEEP_INTERVAL: Duration = Duration::from_secs(30);

pub(super) fn receive(client: &Arc<ObscuraClient>) -> JoinHandle<()> {
    let gateway = client.gateway.clone();
    let client = Arc::downgrade(client);
    spawn(async move {
        loop {
            let envelope = gateway.next_envelope().await;
            let Some(client) = client.upgrade() else {
                break;
            };
            client.receive_envelope(envelope).await;
        }
    })
}

pub(super) fn sync_prekeys(
    client: &Arc<ObscuraClient>,
    mut requests: mpsc::UnboundedReceiver<()>,
) -> JoinHandle<()> {
    let client = Arc::downgrade(client);
    let client_for_timer = client.clone();
    spawn(async move {
        let timer = spawn(async move {
            loop {
                tokio::time::sleep(prekeys::CHECK_INTERVAL).await;
                let Some(client) = client_for_timer.upgrade() else {
                    break;
                };
                client.request_prekey_sync();
            }
        });
        while requests.recv().await.is_some() {
            while requests.try_recv().is_ok() {}
            let Some(client) = client.upgrade() else {
                break;
            };
            if client.auth.credentials().is_none() {
                continue;
            }
            client.sync_prekeys().await;
            drop(client);
            tokio::time::sleep(prekeys::SYNC_SPACING).await;
        }
        timer.abort();
    })
}

pub(super) fn sweep_expired(client: &Arc<ObscuraClient>) -> JoinHandle<()> {
    let client = Arc::downgrade(client);
    spawn(async move {
        while let Some(client) = client.upgrade() {
            client.sweep_expired().await;
            drop(client);
            tokio::time::sleep(SWEEP_INTERVAL).await;
        }
    })
}
