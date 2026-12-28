use crate::application::Composition;
use axum::{
    Router,
    extract::{Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use billium_core::{ProblemCode, ProblemDetails};
use billium_store_pg::{CheckServerAdmission, FinancialContext, PgStore, SemanticQuery};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{net::TcpListener, sync::watch};

#[derive(Clone)]
pub(crate) struct Readiness {
    pub store: PgStore,
    pub context: FinancialContext,
    pub composition: Composition,
    pub drain: watch::Receiver<bool>,
    pub wakeup_healthy: Arc<AtomicBool>,
}

const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(30);

impl Readiness {
    pub(crate) async fn check_store(&self) -> Result<(), ProblemDetails> {
        self.store
            .execute(
                &self.context,
                CheckServerAdmission(self.composition.modules.clone()),
            )
            .await
    }

    async fn diagnostic(&self) -> &'static str {
        if *self.drain.borrow() {
            return "billium.server.draining";
        }
        match tokio::time::timeout(PROBE_TIMEOUT, self.check_store()).await {
            Err(_) => return "billium.server.database_unavailable",
            Ok(Err(problem)) => {
                return match problem.code() {
                    ProblemCode::AuthDenied => "billium.server.database_role_invalid",
                    ProblemCode::ModuleUnavailable => "billium.server.modules_not_accepting",
                    ProblemCode::RecoveryRequired | ProblemCode::InstallationQuarantined => {
                        "billium.server.session_quarantined"
                    }
                    _ => "billium.server.database_unavailable",
                };
            }
            Ok(Ok(())) => {}
        }
        self.runtime_diagnostic()
    }

    fn runtime_diagnostic(&self) -> &'static str {
        if *self.drain.borrow() {
            "billium.server.draining"
        } else if self.composition.accounting_wakeup && !self.wakeup_healthy.load(Ordering::Acquire)
        {
            "billium.server.accounting_wakeup_unavailable"
        } else if self.composition.remote() && !self.composition.outgoing_payments {
            "billium.server.outgoing_disabled"
        } else {
            READY
        }
    }
}

const READY: &str = "billium.server.readiness";

pub(crate) fn routes(app: Router, readiness: Readiness) -> Router {
    app.layer(middleware::from_fn_with_state(
        readiness.clone(),
        signed_ready,
    ))
    .merge(
        Router::new()
            .route(
                "/health/live",
                get(|| async { (StatusCode::OK, [(header::CACHE_CONTROL, "no-store")]) }),
            )
            .route("/health/ready", get(ready))
            .with_state(readiness),
    )
}

// Let the existing endpoint verify the request signature and preserve its wire response.
async fn signed_ready(State(state): State<Readiness>, req: Request, next: Next) -> Response {
    if req.uri().path() != "/billium/ready" {
        return next.run(req).await;
    }
    let result = tokio::time::timeout(PROBE_TIMEOUT, next.run(req)).await;
    if let Ok(response) = result
        && (response.status() != StatusCode::OK || state.diagnostic().await == READY)
    {
        return response;
    }
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(header::CACHE_CONTROL, "no-store")],
    )
        .into_response()
}

async fn ready(State(state): State<Readiness>) -> impl IntoResponse {
    let code = state.diagnostic().await;
    let status = if code == READY {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        [
            (header::CACHE_CONTROL.as_str(), "no-store"),
            ("x-billium-readiness", code),
        ],
    )
}

pub(crate) async fn serve<const N: usize>(
    listener: TcpListener,
    app: Router,
    pools: [sqlx::PgPool; N],
    drain: watch::Sender<bool>,
    workers: tokio::task::JoinSet<()>,
) -> io::Result<()> {
    let mut deadline = None;
    let result = run(listener, app, drain, workers, &mut deadline).await;
    close_pools(
        &pools,
        deadline.unwrap_or_else(tokio::time::Instant::now),
        result,
    )
    .await
}

async fn close_pools<const N: usize>(
    pools: &[sqlx::PgPool; N],
    deadline: tokio::time::Instant,
    result: io::Result<()>,
) -> io::Result<()> {
    // SQLx marks each pool closed synchronously. Outstanding checkouts
    // may outlive the deadline, so initiate every close before awaiting any.
    let closes = pools.each_ref().map(sqlx::PgPool::close);
    let closed = tokio::time::timeout_at(deadline, async {
        for close in closes {
            close.await;
        }
    })
    .await;
    result.and(closed.map_err(|_| drain_timeout()))
}

fn drain_timeout() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "billium.server.drain_timeout")
}

async fn run(
    listener: TcpListener,
    app: Router,
    drain: watch::Sender<bool>,
    mut workers: tokio::task::JoinSet<()>,
    deadline: &mut Option<tokio::time::Instant>,
) -> io::Result<()> {
    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    #[cfg(unix)]
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;

    println!("{}", listener.local_addr()?);
    let mut draining = drain.subscribe();
    let mut grace = draining.clone();
    let server = axum::serve(listener, app).with_graceful_shutdown(async move {
        let _ = grace.wait_for(|requested| *requested).await;
    });
    let server = std::future::IntoFuture::into_future(server);
    tokio::pin!(server);

    let mut worker_failed = false;
    let result = tokio::select! {
        result = &mut server => Some(result),
        _ = async {
            #[cfg(unix)]
            tokio::select! {
                _ = terminate.recv() => {},
                _ = interrupt.recv() => {},
            }
            #[cfg(not(unix))]
            let _ = tokio::signal::ctrl_c().await;
        } => None,
        _ = draining.wait_for(|requested| *requested) => None,
        _ = workers.join_next(), if !workers.is_empty() => {
            worker_failed = true;
            None
        }
    };
    drain.send_replace(true);
    let until = tokio::time::Instant::now() + DRAIN_TIMEOUT;
    *deadline = Some(until);
    tokio::time::timeout_at(until, async {
        let result = match result {
            Some(result) => result,
            None => (&mut server).await,
        };
        while let Some(join) = workers.join_next().await {
            worker_failed |= join.is_err();
        }
        if worker_failed {
            return Err(io::Error::other("billium.server.worker_stopped"));
        }
        result
    })
    .await
    .map_err(|_| drain_timeout())?
}

const NONCE_PRUNE_INTERVAL: Duration = Duration::from_secs(60);
const NONCE_PRUNE_BATCH: u32 = 1_000;
const NONCE_PRUNE_MAX_BATCHES: usize = 10;

pub(crate) async fn serve_dynamic(
    listener: TcpListener,
    app: Router,
    app_pool: sqlx::PgPool,
    relay_pool: sqlx::PgPool,
    registry: billium_store_pg::multiseller::Registry,
) -> io::Result<()> {
    let (drain, stop) = watch::channel(false);
    let mut workers = tokio::task::JoinSet::new();
    workers.spawn(async move {
        prune_loop(stop, || {
            registry.prune_due_nonces(i64::from(NONCE_PRUNE_BATCH))
        })
        .await;
    });
    serve(listener, app, [app_pool, relay_pool], drain, workers).await
}

async fn prune_loop<F>(mut stop: watch::Receiver<bool>, mut prune: impl FnMut() -> F)
where
    F: Future<Output = Result<u64, billium_store_pg::multiseller::Error>>,
{
    loop {
        for _ in 0..NONCE_PRUNE_MAX_BATCHES {
            if *stop.borrow() {
                return;
            }
            match prune().await {
                Ok(deleted) if deleted == u64::from(NONCE_PRUNE_BATCH) => {}
                Ok(_) => break,
                Err(_) => {
                    eprintln!("billium.server.nonce_prune_unavailable");
                    break;
                }
            }
        }
        tokio::select! {
            biased;
            _ = stop.wait_for(|requested| *requested) => return,
            _ = tokio::time::sleep(NONCE_PRUNE_INTERVAL) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn drain_stops_after_current_full_batch() {
        let (drain, stop) = watch::channel(false);
        let mut batches = 0;
        prune_loop(stop, || {
            batches += 1;
            drain.send_replace(true);
            std::future::ready(Ok(u64::from(NONCE_PRUNE_BATCH)))
        })
        .await;
        assert_eq!(batches, 1);
    }

    fn pools() -> [sqlx::PgPool; 2] {
        std::array::from_fn(|_| {
            sqlx::PgPool::connect_lazy_with(sqlx::postgres::PgConnectOptions::new())
        })
    }

    #[tokio::test(start_paused = true)]
    async fn stuck_worker_cannot_extend_drain_or_leave_a_pool_open() -> io::Result<()> {
        let pools = pools();
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let (drain, _stop) = watch::channel(true);
        let mut workers = tokio::task::JoinSet::new();
        workers.spawn(std::future::pending());
        let started = tokio::time::Instant::now();
        let result = tokio::time::timeout(
            DRAIN_TIMEOUT + Duration::from_secs(1),
            serve(listener, Router::new(), pools.clone(), drain, workers),
        )
        .await
        .expect("server exceeded the shared drain deadline");
        assert!(started.elapsed() >= DRAIN_TIMEOUT);
        let error = result.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(error.to_string(), "billium.server.drain_timeout");
        assert!(pools.iter().all(sqlx::PgPool::is_closed));
        Ok(())
    }

    #[tokio::test]
    async fn unexpected_worker_exit_drains_peers_and_reports_failure() -> io::Result<()> {
        let pools = pools();
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let (drain, mut stop) = watch::channel(false);
        let mut workers = tokio::task::JoinSet::new();
        let (done, finished) = tokio::sync::oneshot::channel();
        workers.spawn(async move {
            if stop.wait_for(|requested| *requested).await.is_ok() {
                let _ = done.send(());
            }
        });
        workers.spawn(async {});
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            serve(listener, Router::new(), pools.clone(), drain, workers),
        )
        .await
        .expect("worker failure did not trigger drain");
        assert_eq!(
            result.unwrap_err().to_string(),
            "billium.server.worker_stopped"
        );
        finished.await.expect("peer did not finish before shutdown");
        assert!(pools.iter().all(sqlx::PgPool::is_closed));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn nonce_cleanup_retries_next_round_and_caps_full_batches() {
        let (drain, stop) = watch::channel(false);
        let started = tokio::time::Instant::now();
        let mut attempts = Vec::new();
        let worker = prune_loop(stop, || {
            attempts.push(started.elapsed().as_secs());
            std::future::ready(match attempts.len() {
                1 => Err(billium_store_pg::multiseller::Error::Unavailable),
                2..=11 => Ok(1_000),
                _ => {
                    drain.send_replace(true);
                    Ok(0)
                }
            })
        });
        tokio::time::timeout(Duration::from_secs(121), worker)
            .await
            .unwrap();
        assert_eq!(attempts, [0, 60, 60, 60, 60, 60, 60, 60, 60, 60, 60, 120]);
    }
}
