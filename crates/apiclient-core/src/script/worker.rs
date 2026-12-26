//! Supervise synchronous QuickJS workers independently of the caller's Tokio
//! runtime. A detached spawn_blocking job would still be joined on runtime drop.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, OnceLock, Weak};
use std::time::{Duration, Instant};

use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, oneshot};

use super::runtime::DEFAULT_TIMEOUT;
use super::{CancellationToken, ScriptError};

const MAX_ABANDONED: usize = 4;
pub(super) static WORKERS: LazyLock<Arc<LeakBudget>> = LazyLock::new(LeakBudget::new);

/// Host setup has its own watchdog. Slow setup never spends the user's
/// script budget; the interpreter and the waiter share the same cutoff.
pub(super) struct Clock {
    startup: Instant,
    user: OnceLock<Instant>,
    armed: Notify,
}

impl Clock {
    pub(super) fn arm(&self, timeout: Duration) -> Result<Instant, ScriptError> {
        let now = Instant::now();
        if now >= self.startup {
            return Err(ScriptError::Timeout);
        }
        let deadline = now
            .checked_add(timeout)
            .ok_or_else(|| ScriptError::Runtime("脚本超时设置过大".into()))?;
        let deadline = *self.user.get_or_init(|| deadline);
        self.armed.notify_one();
        Ok(deadline)
    }

    fn deadline(&self) -> Instant {
        self.user.get().copied().unwrap_or(self.startup)
    }

    pub(super) fn expired(&self) -> bool {
        Instant::now() >= self.deadline()
    }
}

/// Reserve before spawning. Four simultaneous timeouts must not be able to
/// exceed the limit, even if all four callers drop their futures at once.
/// Normal saturation queues new runs fairly without charging their deadlines.
pub(super) struct LeakBudget {
    slots: Arc<Semaphore>,
    abandoned: AtomicUsize,
    exhausted: Notify,
}

struct Worker {
    budget: Arc<LeakBudget>,
    _slot: OwnedSemaphorePermit,
    stop: CancellationToken,
}

impl Drop for Worker {
    fn drop(&mut self) {
        if self.stop.is_cancelled() {
            self.budget.abandoned.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// A weak reference avoids keeping a finished worker alive. On timeout,
/// cancellation or future drop, signal only this worker, never its siblings.
struct Waiting(Weak<Worker>);

impl Drop for Waiting {
    fn drop(&mut self) {
        if let Some(worker) = self.0.upgrade() {
            worker.stop.cancel();
            if worker.budget.abandoned.fetch_add(1, Ordering::AcqRel) + 1 == MAX_ABANDONED {
                worker.budget.exhausted.notify_waiters();
            }
        }
    }
}

impl LeakBudget {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            slots: Arc::new(Semaphore::new(MAX_ABANDONED)),
            abandoned: AtomicUsize::new(0),
            exhausted: Notify::new(),
        })
    }

    async fn reserve(&self) -> Result<OwnedSemaphorePermit, ScriptError> {
        let exhausted = self.exhausted.notified();
        if self.abandoned.load(Ordering::Acquire) < MAX_ABANDONED {
            tokio::select! {
                Ok(slot) = self.slots.clone().acquire_owned() => return Ok(slot),
                () = exhausted => {}
            }
        }
        Err(ScriptError::Runtime(
            "已有 4 个脚本工作线程超时或取消后尚未退出，请稍后重试或重启青隼。".into(),
        ))
    }

    pub(super) async fn run<T: Send + 'static>(
        self: &Arc<Self>,
        cancel: CancellationToken,
        work: impl FnOnce(Arc<Clock>, CancellationToken) -> Result<T, ScriptError> + Send + 'static,
    ) -> Result<T, ScriptError> {
        // Observe the HTTP token even in the queue or inside a host call that
        // never returns to the interpreter's interrupt handler.
        tokio::select! {
            biased;
            () = async {
                while !cancel.is_cancelled() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            } => Err(ScriptError::Cancelled),
            result = self.dispatch(work) => {
                if cancel.is_cancelled() { Err(ScriptError::Cancelled) } else { result }
            }
        }
    }

    async fn dispatch<T: Send + 'static>(
        self: &Arc<Self>,
        work: impl FnOnce(Arc<Clock>, CancellationToken) -> Result<T, ScriptError> + Send + 'static,
    ) -> Result<T, ScriptError> {
        let worker = Arc::new(Worker {
            budget: self.clone(),
            _slot: self.reserve().await?,
            stop: CancellationToken::new(),
        });
        let _waiting = Waiting(Arc::downgrade(&worker));
        let clock = Arc::new(Clock {
            startup: Instant::now() + DEFAULT_TIMEOUT,
            user: OnceLock::new(),
            armed: Notify::new(),
        });
        let worker_clock = clock.clone();
        let (send, mut receive) = oneshot::channel();
        std::thread::Builder::new()
            .name("qingsun-script".into())
            .spawn(move || {
                let result = work(worker_clock, worker.stop.clone());
                // Release the slot before notifying the waiter, including on
                // the normal cooperative timeout path.
                drop(worker);
                let _ = send.send((Instant::now(), result));
            })
            .map_err(|error| ScriptError::Runtime(format!("无法启动脚本工作线程：{error}")))?;

        loop {
            tokio::select! {
                biased;
                result = &mut receive => {
                    let (finished, output) = result.map_err(|_| {
                        ScriptError::Runtime("脚本工作线程意外退出".into())
                    })?;
                    return if finished >= clock.deadline() {
                        Err(ScriptError::Timeout)
                    } else {
                        output
                    };
                }
                () = clock.armed.notified() => continue,
                () = tokio::time::sleep_until(clock.deadline().into()) => {
                    if clock.expired() {
                        return Err(ScriptError::Timeout);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;
    use crate::model::ScriptPhase;
    use crate::script::{
        DEFAULT_MEMORY_LIMIT, DEFAULT_STACK_LIMIT, ScopeSnapshot, ScriptEngine, ScriptInput,
    };

    fn input() -> ScriptInput {
        ScriptInput::new(ScriptPhase::PreRequest, ScopeSnapshot::new())
    }

    #[tokio::test]
    async fn quickjs_timer_obeys_custom_budget_and_default_is_ten_seconds() {
        assert_eq!(ScriptEngine::new().timeout(), Duration::from_secs(10));
        let engine = ScriptEngine::with_limits(
            DEFAULT_MEMORY_LIMIT,
            DEFAULT_STACK_LIMIT,
            Duration::from_millis(25),
        );
        let result = engine
            .execute(
                "setTimeout(() => pm.globals.set('x', 'late'), 5000);",
                input(),
                crate::http::CancellationToken::new(),
            )
            .await;
        assert!(matches!(result, Err(ScriptError::Timeout)));
    }

    #[tokio::test]
    async fn healthy_concurrent_scripts_queue_instead_of_failing() {
        let mut jobs = tokio::task::JoinSet::new();
        for _ in 0..MAX_ABANDONED * 2 {
            jobs.spawn(async {
                ScriptEngine::new()
                    .execute("1 + 1", input(), CancellationToken::new())
                    .await
            });
        }
        while let Some(job) = jobs.join_next().await {
            job.unwrap().unwrap();
        }
    }

    #[tokio::test]
    async fn cancellation_in_the_queue_never_starts_a_worker() {
        let budget = LeakBudget::new();
        let _busy = budget
            .slots
            .acquire_many(MAX_ABANDONED as u32)
            .await
            .unwrap();
        let cancel = crate::http::CancellationToken::new();
        let queued = budget.run(cancel.clone(), |_, _| -> Result<(), ScriptError> {
            panic!("a cancelled queue entry must never run")
        });
        tokio::pin!(queued);
        tokio::select! {
            biased;
            result = &mut queued => panic!("busy workers should queue: {result:?}"),
            () = std::future::ready(()) => {}
        }
        cancel.cancel();
        assert_eq!(queued.await, Err(ScriptError::Cancelled));
        assert_eq!(budget.abandoned.load(Ordering::Acquire), 0);
    }

    async fn wait_for_workers_to_exit(budget: &LeakBudget) {
        let _all = tokio::time::timeout(
            Duration::from_secs(3),
            budget.slots.acquire_many(MAX_ABANDONED as u32),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(budget.abandoned.load(Ordering::Acquire), 0);
    }

    #[tokio::test]
    async fn dropping_the_waiter_stops_only_its_worker_and_keeps_the_slot_reserved() {
        let budget = LeakBudget::new();
        let request = crate::http::CancellationToken::new();
        let (started, ready) = oneshot::channel();
        let (release, gate) = mpsc::channel::<()>();
        let job = tokio::spawn({
            let budget = budget.clone();
            let cancel = request.clone();
            async move {
                budget
                    .run(cancel, move |_, stop| {
                        let _ = started.send(stop);
                        let _ = gate.recv_timeout(Duration::from_secs(8));
                        Ok(())
                    })
                    .await
            }
        });
        let worker_token = ready.await.unwrap();
        job.abort();
        assert!(job.await.unwrap_err().is_cancelled());
        assert!(worker_token.is_cancelled());
        assert!(!request.is_cancelled());
        assert_eq!(budget.abandoned.load(Ordering::Acquire), 1);
        assert_eq!(budget.slots.available_permits(), MAX_ABANDONED - 1);
        drop(release);
        wait_for_workers_to_exit(&budget).await;
    }

    #[test]
    fn stalled_workers_outlive_runtime_drop_but_cannot_exceed_the_shared_limit() {
        let budget = LeakBudget::new();
        let runtime = || {
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap()
        };
        let rt = runtime();
        let mut releases = Vec::new();
        for _ in 0..MAX_ABANDONED {
            let (release, gate) = mpsc::channel::<()>();
            releases.push(release);
            let result = rt.block_on(budget.run(CancellationToken::new(), move |clock, _| {
                clock.arm(Duration::ZERO)?;
                // Model a host call that ignores cancellation. The safety
                // timeout lets the test fail cleanly on a regression.
                let _ = gate.recv_timeout(Duration::from_secs(8));
                Ok(())
            }));
            assert_eq!(result, Err(ScriptError::Timeout));
        }
        drop(rt);
        assert_eq!(budget.abandoned.load(Ordering::Acquire), MAX_ABANDONED);
        runtime().block_on(async {
            let result = budget.run(CancellationToken::new(), |_, _| Ok(())).await;
            assert!(matches!(result, Err(ScriptError::Runtime(msg)) if msg.contains("重启")));
            drop(releases);
            wait_for_workers_to_exit(&budget).await;
            assert_eq!(
                budget.run(CancellationToken::new(), |_, _| Ok(42)).await,
                Ok(42)
            );
        });
    }
}
