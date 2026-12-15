use super::{Sessions, Transfer};
use std::{io, sync::atomic::Ordering::Relaxed, time::Duration};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Notify, OwnedSemaphorePermit};

async fn pump(
    mut input: impl AsyncRead + Unpin,
    output: impl AsyncWrite + Unpin,
    activity: &Notify,
    total: &mut u64,
) -> io::Result<()> {
    let mut output = tokio_util::io::InspectWriter::new(output, |bytes| {
        *total += bytes.len() as u64;
        activity.notify_one();
    });
    tokio::io::copy(&mut input, &mut output).await?;
    output.shutdown().await
}

async fn idle(activity: &Notify) {
    while tokio::time::timeout(Duration::from_secs(300), activity.notified())
        .await
        .is_ok()
    {}
}

pub(super) fn register(
    sessions: Sessions,
    slot: OwnedSemaphorePermit,
    mut transfer: Transfer,
    client: hyper::upgrade::OnUpgrade,
    origin: hyper::upgrade::OnUpgrade,
) {
    sessions.tasks.spawn(async move {
        let _slot = slot;
        let activity = Notify::new();
        // Keep partial writes even when either pump is cancelled.
        let (mut sent, mut received) = (0, 0);
        let tunnel = async {
            use hyper_util::rt::TokioIo;
            let (down, up) = tokio::try_join!(client, origin)?;
            transfer.lease.finish(true);
            let (client_read, client_write) = tokio::io::split(TokioIo::new(down));
            let (origin_read, origin_write) = tokio::io::split(TokioIo::new(up));
            tokio::try_join!(
                pump(client_read, origin_write, &activity, &mut sent),
                pump(origin_read, client_write, &activity, &mut received)
            )?;
            Ok::<(), super::BoxError>(())
        };
        transfer.log.reason = tokio::select! {
            result=tunnel=>if result.is_ok(){"complete"}else{"upgrade_error"},
            _=sessions.stop.cancelled()=>"shutdown",
            _=idle(&activity)=>"idle_timeout",
        };
        transfer.log.bytes = received;
        transfer.log.uploaded.fetch_add(sent, Relaxed);
        // Keep both permits and the outcome through the last half-close.
        drop(transfer);
    });
}
