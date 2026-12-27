use crate::coordinator::AuthorizationCoordinator;
use fossil_core::ids::WorkerId;
use fossil_queue::QueueDisposition;
use fossil_soyuz::ManagedFleetAssignmentApi;
use fossil_storage::{ManagedClaimOutboxState, SqliteStore};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use uuid::Uuid;

const DEFAULT_IDLE_RETRY_SECONDS: u64 = 60;
const MAX_RETRY_SECONDS: u64 = 300;

/// Runs the explicitly selected managed fleet assignment loop. The durable
/// SQLite outbox owns logical claim IDs; the Soyuz client signs each attempt
/// separately and the coordinator still requires a fresh /started proof.
pub struct ManagedFleetRuntime {
    worker_id: WorkerId,
    api: Arc<dyn ManagedFleetAssignmentApi>,
    coordinator: Arc<AuthorizationCoordinator>,
    store: SqliteStore,
    heartbeat_interval: Duration,
}

impl ManagedFleetRuntime {
    pub fn new(
        worker_id: WorkerId,
        api: Arc<dyn ManagedFleetAssignmentApi>,
        coordinator: Arc<AuthorizationCoordinator>,
        store: SqliteStore,
        heartbeat_interval: Duration,
    ) -> Self {
        Self {
            worker_id,
            api,
            coordinator,
            store,
            heartbeat_interval: heartbeat_interval
                .clamp(Duration::from_secs(15), Duration::from_secs(300)),
        }
    }

    pub async fn run(self, shutdown: watch::Receiver<bool>) {
        let (enabled_tx, enabled_rx) = watch::channel(false);
        let heartbeat = tokio::spawn(run_heartbeat(
            self.worker_id.clone(),
            Arc::clone(&self.api),
            self.store.clone(),
            self.heartbeat_interval,
            enabled_tx,
            shutdown.clone(),
        ));
        run_assignments(
            Arc::clone(&self.api),
            self.coordinator,
            self.store,
            enabled_rx,
            shutdown,
        )
        .await;
        if let Err(error) = heartbeat.await {
            tracing::warn!(error = %error, "managed fleet heartbeat task stopped");
        }
    }
}

async fn run_heartbeat(
    worker_id: WorkerId,
    api: Arc<dyn ManagedFleetAssignmentApi>,
    store: SqliteStore,
    interval: Duration,
    enabled: watch::Sender<bool>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut backoff_seconds = 1u64;
    loop {
        if *shutdown.borrow() {
            return;
        }
        let active = match store.intake_capacity_available() {
            Ok(true) => 0,
            Ok(false) | Err(_) => 1,
        };
        match api.managed_heartbeat(active).await {
            Ok(state) => {
                let can_claim = state == "enabled";
                enabled.send_replace(can_claim);
                tracing::info!(
                    node_id = %worker_id,
                    node_state = %state,
                    active,
                    "managed fleet heartbeat reconciled"
                );
                backoff_seconds = 1;
                if !sleep_or_shutdown(jitter_seconds(interval.as_secs()), &mut shutdown).await {
                    return;
                }
            }
            Err(error) => {
                enabled.send_replace(false);
                tracing::warn!(
                    node_id = %worker_id,
                    retryable = error.is_retryable(),
                    "managed fleet heartbeat failed"
                );
                let delay = if error.is_retryable() {
                    backoff_seconds
                } else {
                    DEFAULT_IDLE_RETRY_SECONDS
                };
                backoff_seconds = (backoff_seconds.saturating_mul(2)).min(60);
                if !sleep_or_shutdown(jitter_seconds(delay), &mut shutdown).await {
                    return;
                }
            }
        }
    }
}

async fn run_assignments(
    api: Arc<dyn ManagedFleetAssignmentApi>,
    coordinator: Arc<AuthorizationCoordinator>,
    store: SqliteStore,
    enabled: watch::Receiver<bool>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut retry_backoff = RetryBackoff::default();
    loop {
        if *shutdown.borrow() {
            return;
        }

        let outbox = match store.managed_claim_outbox() {
            Ok(Some(record)) => record,
            Ok(None) if *enabled.borrow() => {
                if !matches!(store.intake_capacity_available(), Ok(true)) {
                    if !sleep_or_shutdown(5, &mut shutdown).await {
                        return;
                    }
                    continue;
                }
                match store.prepare_managed_claim() {
                    Ok(record) => record,
                    Err(_) => {
                        if !sleep_or_shutdown(retry_backoff.next_delay(), &mut shutdown).await {
                            return;
                        }
                        continue;
                    }
                }
            }
            Ok(None) => {
                if !sleep_or_shutdown(5, &mut shutdown).await {
                    return;
                }
                continue;
            }
            Err(_) => {
                if !sleep_or_shutdown(retry_backoff.next_delay(), &mut shutdown).await {
                    return;
                }
                continue;
            }
        };

        match outbox.state {
            ManagedClaimOutboxState::Pending => {
                if !*enabled.borrow() {
                    if !sleep_or_shutdown(5, &mut shutdown).await {
                        return;
                    }
                    continue;
                }
                match api.claim_assignment(outbox.request_id).await {
                    Ok(response) => {
                        let retry_after = if response.assignment.is_none() {
                            Some(
                                response
                                    .retry_after
                                    .map(|duration| {
                                        duration.as_secs().clamp(1, MAX_RETRY_SECONDS) as u16
                                    })
                                    .unwrap_or(DEFAULT_IDLE_RETRY_SECONDS as u16),
                            )
                        } else {
                            None
                        };
                        let persisted = store
                            .record_managed_claim_response(
                                outbox.request_id,
                                response.assignment,
                                retry_after,
                            )
                            .is_ok();
                        if persisted {
                            retry_backoff.reset_after_durable_success();
                        } else {
                            tracing::error!(
                                request_id = %outbox.request_id,
                                "managed assignment response could not be durably persisted; retrying the same logical request"
                            );
                            if !sleep_or_shutdown(retry_backoff.next_delay(), &mut shutdown).await {
                                return;
                            }
                        }
                    }
                    Err(error) => {
                        tracing::warn!(
                            retryable = error.is_retryable(),
                            "managed assignment claim failed; the same durable request ID will be retried"
                        );
                        let delay = if error.is_retryable() {
                            retry_backoff.next_delay()
                        } else {
                            DEFAULT_IDLE_RETRY_SECONDS
                        };
                        if !sleep_or_shutdown(
                            if error.is_retryable() {
                                delay
                            } else {
                                jitter_seconds(delay)
                            },
                            &mut shutdown,
                        )
                        .await
                        {
                            return;
                        }
                    }
                }
            }
            ManagedClaimOutboxState::Empty => {
                let retry_after = u64::from(
                    outbox
                        .retry_after_seconds
                        .unwrap_or(DEFAULT_IDLE_RETRY_SECONDS as u16),
                );
                let eligible_at_ms = outbox
                    .updated_at_ms
                    .saturating_add((retry_after as i64).saturating_mul(1_000));
                let now_ms = now_ms();
                if eligible_at_ms > now_ms {
                    let remaining = ((eligible_at_ms - now_ms + 999) / 1_000) as u64;
                    if !sleep_or_shutdown(
                        jitter_seconds(remaining.min(MAX_RETRY_SECONDS)),
                        &mut shutdown,
                    )
                    .await
                    {
                        return;
                    }
                    continue;
                }
                if store.finish_managed_claim(outbox.request_id).is_err() {
                    if !sleep_or_shutdown(retry_backoff.next_delay(), &mut shutdown).await {
                        return;
                    }
                } else {
                    retry_backoff.reset_after_durable_success();
                }
            }
            ManagedClaimOutboxState::Assigned => {
                let Some(assignment) = outbox.assignment else {
                    tracing::error!("managed assignment outbox is missing its assignment");
                    if !sleep_or_shutdown(60, &mut shutdown).await {
                        return;
                    }
                    continue;
                };
                let assignment = match assignment.into_queue_envelope() {
                    Ok(assignment) => assignment,
                    Err(_) => {
                        tracing::error!("managed assignment failed local contract validation");
                        if !sleep_or_shutdown(60, &mut shutdown).await {
                            return;
                        }
                        continue;
                    }
                };
                match coordinator.process_managed_assignment(assignment).await {
                    QueueDisposition::Acknowledge => {
                        if store.finish_managed_claim(outbox.request_id).is_err() {
                            tracing::error!("managed assignment completion could not be persisted");
                            if !sleep_or_shutdown(retry_backoff.next_delay(), &mut shutdown).await {
                                return;
                            }
                        } else {
                            retry_backoff.reset_after_durable_success();
                        }
                    }
                    QueueDisposition::Retry { delay_seconds } => {
                        if !sleep_or_shutdown(
                            jitter_seconds(u64::from(delay_seconds).clamp(1, 60)),
                            &mut shutdown,
                        )
                        .await
                        {
                            return;
                        }
                    }
                }
            }
            ManagedClaimOutboxState::Held => {
                tracing::error!(
                    request_id = %outbox.request_id,
                    hold_reason = ?outbox.hold_reason,
                    "managed assignment is durably held; stop claims and reconcile Soyuz ownership and start state before recovery"
                );
                if !sleep_or_shutdown(DEFAULT_IDLE_RETRY_SECONDS, &mut shutdown).await {
                    return;
                }
            }
        }
    }
}

#[derive(Debug)]
struct RetryBackoff {
    next_base_seconds: u64,
}

impl Default for RetryBackoff {
    fn default() -> Self {
        Self {
            next_base_seconds: 1,
        }
    }
}

impl RetryBackoff {
    fn next_delay(&mut self) -> u64 {
        self.next_delay_with_entropy(Uuid::new_v4().as_u128() as u64)
    }

    fn next_delay_with_entropy(&mut self, entropy: u64) -> u64 {
        const MAX_BACKOFF_SECONDS: u64 = 60;
        let base = self.next_base_seconds.clamp(1, MAX_BACKOFF_SECONDS);
        self.next_base_seconds = base.saturating_mul(2).min(MAX_BACKOFF_SECONDS);
        let spread = (base / 5).max(1);
        let width = spread.saturating_add(1);
        let jitter = ((u128::from(entropy) * u128::from(width)) >> 64) as u64;
        base.saturating_add(jitter).min(MAX_BACKOFF_SECONDS)
    }

    fn reset_after_durable_success(&mut self) {
        self.next_base_seconds = 1;
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}

fn jitter_seconds(base: u64) -> u64 {
    let base = base.clamp(1, MAX_RETRY_SECONDS);
    let spread = (base / 5).max(1);
    let width = spread.saturating_mul(2).saturating_add(1);
    let jitter = (Uuid::new_v4().as_u128() as u64) % width;
    base.saturating_sub(spread)
        .saturating_add(jitter)
        .clamp(1, MAX_RETRY_SECONDS)
}

async fn sleep_or_shutdown(seconds: u64, shutdown: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(Duration::from_secs(seconds.clamp(1, MAX_RETRY_SECONDS))) => true,
        changed = shutdown.changed() => changed.is_ok() && !*shutdown.borrow(),
    }
}

#[cfg(test)]
mod retry_backoff_tests {
    use super::RetryBackoff;

    #[test]
    fn storage_failure_backoff_increases_with_jitter_and_resets_after_recovery() {
        let mut backoff = RetryBackoff::default();
        let minimum_jitter_delays: Vec<_> =
            (0..8).map(|_| backoff.next_delay_with_entropy(0)).collect();
        assert_eq!(minimum_jitter_delays, vec![1, 2, 4, 8, 16, 32, 60, 60]);

        backoff.reset_after_durable_success();
        assert_eq!(backoff.next_delay_with_entropy(0), 1);

        let mut maximum_jitter = RetryBackoff::default();
        let delayed = (0..8)
            .map(|_| maximum_jitter.next_delay_with_entropy(u64::MAX))
            .collect::<Vec<_>>();
        assert_eq!(delayed, vec![2, 3, 5, 9, 19, 38, 60, 60]);
        assert!(delayed.iter().all(|delay| (1..=60).contains(delay)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_jitter_stays_inside_bounded_retry_window() {
        for base in [0, 1, 5, 60, 300, u64::MAX] {
            let delay = jitter_seconds(base);
            assert!((1..=MAX_RETRY_SECONDS).contains(&delay));
            let bounded_base = base.clamp(1, MAX_RETRY_SECONDS);
            let spread = (bounded_base / 5).max(1);
            assert!(delay >= bounded_base.saturating_sub(spread));
            assert!(delay <= bounded_base.saturating_add(spread).min(MAX_RETRY_SECONDS));
        }
    }
}
