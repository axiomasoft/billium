use std::sync::atomic::{AtomicU64, Ordering};

/// Snapshot of runtime pool acquisition and PostgreSQL contention counters.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize)]
pub struct StoreMetricsSnapshot {
    /// Total completed connection checkouts from the runtime pool.
    pub pool_acquire_count: u64,
    /// Cumulative time spent waiting for a pool connection, in microseconds.
    pub pool_acquire_wait_us: u64,
    /// Maximum single pool checkout wait observed, in microseconds.
    pub pool_acquire_max_us: u64,
    /// Connection checkout failures caused by `PoolTimedOut`.
    pub pool_acquire_timeouts: u64,
    /// Lock unavailable (`55P03`), including lock timeouts and NOWAIT.
    pub lock_timeouts: u64,
    /// Queries aborted by PostgreSQL deadlock detection (`40P01`).
    pub deadlocks: u64,
    /// Query canceled (`57014`), including statement timeouts and explicit cancellation.
    pub statement_timeouts: u64,
    /// Queries aborted by PostgreSQL serialization failure (`40001`).
    pub serialization_failures: u64,
}

/// Lock-free atomic counters shared across clones of a `PgStore`.
#[derive(Default)]
pub(super) struct StoreMetrics {
    pool_acquire_count: AtomicU64,
    pool_acquire_wait_us: AtomicU64,
    pool_acquire_max_us: AtomicU64,
    pool_acquire_timeouts: AtomicU64,
    lock_timeouts: AtomicU64,
    deadlocks: AtomicU64,
    statement_timeouts: AtomicU64,
    serialization_failures: AtomicU64,
}

impl StoreMetrics {
    pub(super) fn record_acquire(&self, wait_us: u64) {
        self.pool_acquire_count.fetch_add(1, Ordering::Relaxed);
        self.pool_acquire_wait_us
            .fetch_add(wait_us, Ordering::Relaxed);
        self.pool_acquire_max_us
            .fetch_max(wait_us, Ordering::Relaxed);
    }

    pub(super) fn observe_error(&self, error: &sqlx::Error) {
        if matches!(error, sqlx::Error::PoolTimedOut) {
            self.pool_acquire_timeouts.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if let Some(code) = error.as_database_error().and_then(|db| db.code()) {
            match code.as_ref() {
                "55P03" => {
                    self.lock_timeouts.fetch_add(1, Ordering::Relaxed);
                }
                "40P01" => {
                    self.deadlocks.fetch_add(1, Ordering::Relaxed);
                }
                "57014" => {
                    self.statement_timeouts.fetch_add(1, Ordering::Relaxed);
                }
                "40001" => {
                    self.serialization_failures.fetch_add(1, Ordering::Relaxed);
                }
                _ => {}
            }
        }
    }

    pub(super) fn snapshot(&self) -> StoreMetricsSnapshot {
        StoreMetricsSnapshot {
            pool_acquire_count: self.pool_acquire_count.load(Ordering::Relaxed),
            pool_acquire_wait_us: self.pool_acquire_wait_us.load(Ordering::Relaxed),
            pool_acquire_max_us: self.pool_acquire_max_us.load(Ordering::Relaxed),
            pool_acquire_timeouts: self.pool_acquire_timeouts.load(Ordering::Relaxed),
            lock_timeouts: self.lock_timeouts.load(Ordering::Relaxed),
            deadlocks: self.deadlocks.load(Ordering::Relaxed),
            statement_timeouts: self.statement_timeouts.load(Ordering::Relaxed),
            serialization_failures: self.serialization_failures.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::StoreMetrics;

    #[test]
    fn tracks_pool_wait_and_timeout_errors() {
        let metrics = StoreMetrics::default();
        metrics.record_acquire(120);
        metrics.record_acquire(45);
        metrics.record_acquire(300);
        metrics.observe_error(&sqlx::Error::PoolTimedOut);
        metrics.observe_error(&sqlx::Error::RowNotFound);

        let snap = metrics.snapshot();
        assert_eq!(snap.pool_acquire_count, 3);
        assert_eq!(snap.pool_acquire_wait_us, 465);
        assert_eq!(snap.pool_acquire_max_us, 300);
        assert_eq!(snap.pool_acquire_timeouts, 1);
        assert_eq!(snap.lock_timeouts, 0);
        assert_eq!(snap.deadlocks, 0);
        assert_eq!(snap.statement_timeouts, 0);
        assert_eq!(snap.serialization_failures, 0);
    }
}
