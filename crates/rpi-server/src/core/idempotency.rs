//! Request idempotency table for `POST /v1/sessions/{sessionId}/runs`.

use crate::error::ServerError;
use rpi_protocol::{RunId, SessionId, StartRunRequest};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
};
use tokio::sync::Notify;

const MAX_IDEMPOTENCY_ENTRIES: usize = 10_000;

#[derive(Debug, Clone)]
enum Entry {
    InFlight {
        fingerprint: [u8; 32],
        notify: Arc<Notify>,
    },
    Completed {
        fingerprint: [u8; 32],
        run_id: RunId,
    },
}

#[derive(Debug, Default)]
struct Inner {
    map: HashMap<(SessionId, String), Entry>,
    order: VecDeque<(SessionId, String)>,
}

/// Result of attempting to begin an idempotent run submission.
#[derive(Debug)]
pub(crate) enum IdempotencyBegin {
    /// No prior completed run exists; caller holds the in-flight reservation and must call
    /// [`IdempotencyReservation::commit`] on success (dropping rolls back the reservation).
    Proceed(IdempotencyReservation),
    /// An identical prior request already created `RunId`.
    Replay(RunId),
}

/// RAII reservation for an in-flight idempotent run creation.
#[derive(Debug)]
pub(crate) struct IdempotencyReservation {
    store: Arc<Mutex<Inner>>,
    key: (SessionId, String),
    fingerprint: [u8; 32],
    notify: Arc<Notify>,
    committed: bool,
}

impl IdempotencyReservation {
    /// Finalizes this reservation with the created `run_id`, unblocking any waiting duplicates.
    pub(crate) fn commit(mut self, run_id: RunId) {
        let mut inner = self.store.lock().expect("idempotency store lock poisoned");
        inner.map.insert(
            self.key.clone(),
            Entry::Completed {
                fingerprint: self.fingerprint,
                run_id,
            },
        );
        inner.order.push_back(self.key.clone());
        while inner.order.len() > MAX_IDEMPOTENCY_ENTRIES {
            if let Some(oldest) = inner.order.pop_front()
                && matches!(inner.map.get(&oldest), Some(Entry::Completed { .. }))
            {
                inner.map.remove(&oldest);
            }
        }
        self.committed = true;
        drop(inner);
        self.notify.notify_waiters();
    }
}

impl Drop for IdempotencyReservation {
    fn drop(&mut self) {
        if !self.committed {
            let mut inner = self.store.lock().expect("idempotency store lock poisoned");
            if matches!(inner.map.get(&self.key), Some(Entry::InFlight { .. })) {
                inner.map.remove(&self.key);
            }
            drop(inner);
            self.notify.notify_waiters();
        }
    }
}

/// Bounded `(SessionId, Idempotency-Key) -> RunId` store with SHA-256 payload conflict detection.
#[derive(Debug, Default, Clone)]
pub struct IdempotencyStore {
    inner: Arc<Mutex<Inner>>,
}

impl IdempotencyStore {
    /// Creates an empty idempotency store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Computes a deterministic SHA-256 fingerprint for a [`StartRunRequest`].
    ///
    /// # Errors
    /// Returns [`ServerError::Internal`] if JSON serialization fails unexpectedly.
    pub fn fingerprint(request: &StartRunRequest) -> Result<[u8; 32], ServerError> {
        let bytes = serde_json::to_vec(request).map_err(|err| {
            ServerError::Internal(format!("failed to fingerprint run request: {err}"))
        })?;
        let digest = Sha256::digest(bytes);
        let mut out = [0_u8; 32];
        out.copy_from_slice(&digest);
        Ok(out)
    }

    /// Begins or replays an idempotent run creation for `(session_id, key)`.
    ///
    /// # Errors
    /// Returns [`ServerError::IdempotencyConflict`] if `key` was already used for `session_id`
    /// with a different request fingerprint.
    pub(crate) async fn begin(
        &self,
        session_id: &SessionId,
        key: &str,
        fingerprint: [u8; 32],
    ) -> Result<IdempotencyBegin, ServerError> {
        let map_key = (session_id.clone(), key.to_owned());
        loop {
            let wait_for = {
                let mut inner = self.inner.lock().expect("idempotency store lock poisoned");
                match inner.map.get(&map_key) {
                    Some(Entry::Completed {
                        fingerprint: existing,
                        run_id,
                    }) => {
                        if *existing == fingerprint {
                            return Ok(IdempotencyBegin::Replay(run_id.clone()));
                        }
                        return Err(ServerError::IdempotencyConflict);
                    }
                    Some(Entry::InFlight {
                        fingerprint: existing,
                        notify,
                    }) => {
                        if *existing != fingerprint {
                            return Err(ServerError::IdempotencyConflict);
                        }
                        Arc::clone(notify)
                    }
                    None => {
                        let notify = Arc::new(Notify::new());
                        inner.map.insert(
                            map_key.clone(),
                            Entry::InFlight {
                                fingerprint,
                                notify: Arc::clone(&notify),
                            },
                        );
                        return Ok(IdempotencyBegin::Proceed(IdempotencyReservation {
                            store: Arc::clone(&self.inner),
                            key: map_key,
                            fingerprint,
                            notify,
                            committed: false,
                        }));
                    }
                }
            };
            wait_for.notified().await;
        }
    }
}
