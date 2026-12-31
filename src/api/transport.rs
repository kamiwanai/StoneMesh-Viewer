#![allow(dead_code)]
// Bounded HTTP transport policy shared by the local API server. Kept free of
// Windows types so the admission limits can be exercised by the stub harness.
use std::sync::mpsc::{SyncSender, TrySendError};
#[cfg(test)]
use std::sync::mpsc;

pub const HTTP_WORKERS: usize = 4;
pub const STREAM_QUEUE_PER_WORKER: usize = 2;
pub const PENDING_CALLS: usize = 8;
pub const MAX_ACTIVE_CONNECTIONS: usize = HTTP_WORKERS;
pub const MAX_QUEUED_CONNECTIONS: usize = HTTP_WORKERS * STREAM_QUEUE_PER_WORKER;
pub const MAX_OPEN_CONNECTIONS: usize = MAX_ACTIVE_CONNECTIONS + MAX_QUEUED_CONNECTIONS;
pub const BUSY_STATUS: u16 = 503;
pub const BUSY_CODE: &str = "busy";
pub const BUSY_MESSAGE: &str = "viewer API is busy; retry shortly";
pub const BUSY_RETRY_AFTER_SECONDS: u32 = 1;

pub fn try_admit<T>(tx: &SyncSender<T>, item: T) -> Result<(), TrySendError<T>> {
    tx.try_send(item)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_connection_and_call_queues_return_busy_instead_of_growing() {
        assert!(HTTP_WORKERS >= 1 && HTTP_WORKERS <= 16);
        assert!(PENDING_CALLS >= 1 && PENDING_CALLS <= 32);
        assert_eq!(MAX_ACTIVE_CONNECTIONS, HTTP_WORKERS);
        assert_eq!(
            MAX_QUEUED_CONNECTIONS,
            HTTP_WORKERS * STREAM_QUEUE_PER_WORKER
        );
        assert!(MAX_OPEN_CONNECTIONS <= 48);
        assert_eq!(BUSY_STATUS, 503);
        assert_eq!(BUSY_CODE, "busy");

        // The UI owner queue accepts at most PENDING_CALLS waiting requests;
        // every further try_send is a bounded busy response.
        let (tx, _rx) = mpsc::sync_channel::<u32>(PENDING_CALLS);
        for index in 0..PENDING_CALLS {
            assert!(try_admit(&tx, index as u32).is_ok());
        }
        assert!(matches!(try_admit(&tx, 999), Err(TrySendError::Full(999))));

        // Each HTTP worker has one active connection plus its bounded stream
        // queue. Once all queues fill, the accept loop must reject with busy.
        let mut workers = Vec::new();
        let mut receivers = Vec::new();
        for _ in 0..HTTP_WORKERS {
            let (tx, rx) = mpsc::sync_channel::<u32>(STREAM_QUEUE_PER_WORKER);
            workers.push(tx);
            receivers.push(rx);
        }
        let mut admitted = 0usize;
        for round in 0..STREAM_QUEUE_PER_WORKER {
            for (index, tx) in workers.iter().enumerate() {
                assert!(try_admit(tx, (round * 100 + index) as u32).is_ok());
                admitted += 1;
            }
        }
        assert_eq!(admitted, MAX_QUEUED_CONNECTIONS);
        assert!(workers
            .iter()
            .all(|tx| matches!(try_admit(tx, 0), Err(TrySendError::Full(0)))));
        assert_eq!(receivers.len(), MAX_ACTIVE_CONNECTIONS);
    }
}
