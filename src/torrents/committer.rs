use std::time::Duration;

use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::MissedTickBehavior;

use crate::db::{DbError, Store};
use crate::torrents::repo::flush_outbox;

enum CommitterCmd {
    Written(usize),
    FlushNow(oneshot::Sender<Result<usize, DbError>>),
}

/// Handle for notifying or explicitly flushing the background Tantivy outbox committer.
#[derive(Clone)]
pub struct OutboxCommitterHandle {
    tx: mpsc::UnboundedSender<CommitterCmd>,
    done_rx: watch::Receiver<bool>,
}

impl OutboxCommitterHandle {
    /// Notify the committer that `count` deferred torrent writes were added to `outbox`.
    pub fn notify_written(&self, count: usize) {
        if count > 0 {
            let _ = self.tx.send(CommitterCmd::Written(count));
        }
    }

    /// Force an immediate outbox flush off the Tokio worker pool and await committed doc count.
    pub async fn flush_now(&self) -> Result<usize, DbError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(CommitterCmd::FlushNow(reply_tx))
            .map_err(|_| DbError::InvalidRecord("outbox committer stopped".to_string()))?;
        reply_rx
            .await
            .map_err(|_| DbError::InvalidRecord("outbox committer dropped reply".to_string()))?
    }

    /// Wait until the committer task has finished its final shutdown flush and exited.
    pub async fn wait_stopped(&self) {
        let mut rx = self.done_rx.clone();
        let _ = rx.wait_for(|done| *done).await;
    }
}

/// Spawn the crash-safe background Tantivy outbox committer task.
///
/// Replays any leftover `outbox` entries immediately on startup, then flushes whenever
/// `flush_interval` ticks, `batch_threshold` deferred writes accumulate, `flush_now()` is called,
/// or `shutdown` signals termination.
pub fn spawn_outbox_committer(
    store: Store,
    flush_interval: Duration,
    batch_threshold: usize,
    mut shutdown: watch::Receiver<bool>,
) -> OutboxCommitterHandle {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (done_tx, done_rx) = watch::channel(false);
    let threshold = batch_threshold.max(1);

    tokio::spawn(async move {
        // Crash recovery replay on startup.
        match store.blocking(|s| flush_outbox(&s)).await {
            Ok(n) if n > 0 => {
                tracing::info!(committed = n, "replayed pending outbox entries on startup");
            }
            Ok(_) => {}
            Err(err) => {
                tracing::warn!(error = %err, "startup outbox replay failed");
            }
        }

        let mut interval = tokio::time::interval(flush_interval.max(Duration::from_millis(50)));
        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // Consume the immediate first tick since startup replay just ran.
        interval.tick().await;

        let mut pending = 0usize;

        loop {
            tokio::select! {
                _ = interval.tick() => {
                    match store.blocking(|s| flush_outbox(&s)).await {
                        Ok(n) if n > 0 => {
                            pending = 0;
                            tracing::debug!(committed = n, "periodic outbox flush committed");
                        }
                        Ok(_) => {
                            pending = 0;
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "periodic outbox flush failed");
                        }
                    }
                }
                cmd = rx.recv() => {
                    match cmd {
                        Some(CommitterCmd::Written(n)) => {
                            pending = pending.saturating_add(n);
                            if pending >= threshold {
                                match store.blocking(|s| flush_outbox(&s)).await {
                                    Ok(committed) => {
                                        pending = 0;
                                        interval.reset();
                                        tracing::debug!(committed, "threshold outbox flush committed");
                                    }
                                    Err(err) => {
                                        tracing::warn!(error = %err, "threshold outbox flush failed");
                                    }
                                }
                            }
                        }
                        Some(CommitterCmd::FlushNow(reply)) => {
                            let res = store.blocking(|s| flush_outbox(&s)).await;
                            if res.is_ok() {
                                pending = 0;
                                interval.reset();
                            }
                            let _ = reply.send(res);
                        }
                        None => {
                            let _ = store.blocking(|s| flush_outbox(&s)).await;
                            break;
                        }
                    }
                }
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        match store.blocking(|s| flush_outbox(&s)).await {
                            Ok(n) if n > 0 => {
                                tracing::info!(committed = n, "flushed outbox before shutdown");
                            }
                            Ok(_) => {}
                            Err(err) => {
                                tracing::warn!(error = %err, "shutdown outbox flush failed");
                            }
                        }
                        break;
                    }
                }
            }
        }

        let _ = done_tx.send(true);
    });

    OutboxCommitterHandle { tx, done_rx }
}
