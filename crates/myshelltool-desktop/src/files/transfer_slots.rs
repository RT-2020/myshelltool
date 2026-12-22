use std::sync::{Arc, Mutex};

use tokio::sync::{Mutex as AsyncMutex, Notify};

pub(crate) const MAX_TRANSFER_FILES: usize = 5;

#[derive(Clone)]
pub(crate) struct TransferSlots(Arc<Inner>);

struct Inner {
    queue: AsyncMutex<()>,
    state: Mutex<State>,
    changed: Notify,
}

struct State {
    limit: usize,
    active: usize,
}

pub(crate) struct TransferSlot(Arc<Inner>);

impl Default for TransferSlots {
    fn default() -> Self {
        Self::new(3)
    }
}

impl TransferSlots {
    pub(crate) fn new(limit: usize) -> Self {
        Self(Arc::new(Inner {
            queue: AsyncMutex::new(()),
            state: Mutex::new(State {
                limit: limit.clamp(1, MAX_TRANSFER_FILES),
                active: 0,
            }),
            changed: Notify::new(),
        }))
    }

    pub(crate) fn set_limit(&self, limit: usize) {
        self.0
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .limit = limit.clamp(1, MAX_TRANSFER_FILES);
        self.0.changed.notify_waiters();
    }

    pub(super) fn limit(&self) -> usize {
        self.0
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .limit
    }

    pub(super) async fn acquire(&self) -> TransferSlot {
        // The first waiter holds its place when the limit shrinks. The running
        // files settle normally and newly freed slots go to queued waiters.
        let _head = self.0.queue.lock().await;
        loop {
            let changed = self.0.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let mut state = self
                    .0
                    .state
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if state.active < state.limit {
                    state.active += 1;
                    return TransferSlot(self.0.clone());
                }
            }
            changed.await;
        }
    }
}

impl Drop for TransferSlot {
    fn drop(&mut self) {
        self.0
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .active -= 1;
        self.0.changed.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        future::{Future, poll_fn},
        task::Poll,
    };

    #[tokio::test]
    async fn directory_concurrency_lowering_the_limit_stops_admission_until_existing_files_settle()
    {
        let slots = TransferSlots::new(2);
        let first = slots.acquire().await;
        let second = slots.acquire().await;
        slots.set_limit(1);
        let pending = slots.acquire();
        tokio::pin!(pending);
        poll_fn(|cx| {
            assert!(pending.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        drop(first);
        poll_fn(|cx| {
            assert!(pending.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        drop(second);
        let next = pending.await;
        drop(next);
    }
}
