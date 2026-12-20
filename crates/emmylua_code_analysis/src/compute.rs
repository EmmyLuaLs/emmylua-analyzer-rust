//! # The compute executor
//!
//! **Every CPU-bound analysis job runs here** — a request's query, a commit that a request is waiting behind, an
//! index wave, a program read, a cook — on threads this module owns, with one stack size and one priority order.
//! `docs/compute.md` is the decision; this is its implementation.
//!
//! It is a module rather than a crate because it is the analysis's executor: `Session` takes a [`Compute`] handle,
//! and every caller that already depends on the analysis can reach it without a dependency of its own.
//!
//! # Why one pool
//!
//! The server used to run analysis on three kinds of thread: tokio workers (`block_in_place`), tokio blocking threads
//! (`spawn_blocking`) and a rayon pool for the per-file summary build. They had two stack sizes (2 MiB and 16 MiB), no
//! priority between a request and the index, and — the part that made the memory work fail — the threads that
//! allocated the biggest transients were not enumerable, while mimalloc's `mi_collect` is per-thread. One pool fixes
//! all three at once: one stack constant, two queues, and [`Compute::for_each_worker`] to sweep every heap.
//!
//! # Priorities
//!
//! [`Priority::Interactive`] is work a request is waiting behind — a query, an update, the gather and commit halves of
//! a program read. [`Priority::Background`] is work nobody is waiting behind — the per-file prepares of an index wave,
//! the parse of a program, the per-file records. A worker takes an interactive job before a background one, and a wave
//! is submitted **one job per file**, so an interactive job that arrives during a 51 000-file load waits behind one
//! file rather than one worker's whole batch.
//!
//! # Scopes, and why a job may not wait on a job
//!
//! [`Compute::scope`] is the borrowing form: jobs spawned into it may borrow the caller's data. It is sound because
//! the scope does not return until every job it spawned has finished — the same argument rayon makes for
//! `rayon::scope`. Two rules keep that from deadlocking:
//!
//! 1. A job may `scope` and spawn into it; it must **not** block on a [`Job`] it submitted with [`Compute::run`]. A
//!    thread that waits for a scope runs that scope's **own** queued jobs (helping) — never another caller's job —
//!    which is what makes `prepare_a_wave`-inside-`update_session` safe: the work it helps with is the wave's files,
//!    which take no session lock, so it cannot re-enter a lock its caller already holds. There is no equivalent
//!    service for a `run`-and-wait inside a job, and the codebase does not need one.
//! 2. Only the async side awaits [`Job`]s; a synchronous caller uses [`Job::wait`].
//!
//! # Inline
//!
//! [`Compute::inline`] runs every job on the calling thread, in order. It is the default for a session, so tests and
//! single-question tools are deterministic and create no threads; the server replaces it with [`Compute::pool`].
//!
//! # Example
//!
//! ```
//! use emmylua_code_analysis::compute::{Compute, Priority};
//! use std::sync::atomic::{AtomicUsize, Ordering};
//! use std::sync::Arc;
//!
//! let compute = Compute::pool(2, emmylua_code_analysis::compute::DEFAULT_STACK_BYTES);
//! let sum = Arc::new(AtomicUsize::new(0));
//! compute.scope(|scope| {
//!     for value in 0..8usize {
//!         let sum = sum.clone();
//!         scope.spawn(move || {
//!             sum.fetch_add(value, Ordering::Relaxed);
//!         });
//!     }
//! });
//! assert_eq!(sum.load(Ordering::Relaxed), 28);
//! compute.shutdown(std::time::Duration::from_secs(1));
//! ```

use std::any::Any;
use std::collections::{HashSet, VecDeque};
use std::future::Future;
use std::marker::PhantomData;
use std::mem::transmute;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::pin::Pin;
use std::sync::{Arc, Barrier, Condvar, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::thread::{self, JoinHandle, ThreadId};
use std::time::{Duration, Instant};

/// **The stack every compute thread is created with.**
///
/// 16 MiB, and it is the one number of this kind in the process: the analysis walks trees whose depth the grammar
/// does not bound (a left-associative chain is a loop in the grammar and a chain in the tree), so a tree walk is a
/// recursion whose depth is the input's. The alternative is a depth budget in the analysis; until that exists, the
/// stack is the envelope, and it must be the same one for a query, a wave and a program read.
pub const DEFAULT_STACK_BYTES: usize = 16 * 1024 * 1024;

/// **The default number of compute workers**: every core but one, so the editor and the I/O reactor keep a core.
pub fn default_workers() -> usize {
    thread::available_parallelism()
        .map_or(1, |cores| cores.get())
        .saturating_sub(1)
        .max(1)
}

/// What a job is worth to a request that is waiting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    /// Work a request is waiting behind: its query, an update, a commit.
    Interactive,
    /// Work nobody is waiting behind: an index wave's per-file prepares, a program read, a record slice.
    Background,
}

type Panic = Box<dyn Any + Send + 'static>;
type Body = Box<dyn FnOnce() + Send + 'static>;
type Cancel = Box<dyn FnOnce() + Send + 'static>;

/// **One queued job, and the way to say "it is not going to run".**
///
/// The cancel callback is what a shutdown, or a dropped queue, owes the waiter: a [`Job`] whose body was dropped
/// without running must still complete (with a cancellation), and a scope's pending count must still fall. Running
/// the body disarms it; dropping it first runs the callback.
struct Queued {
    run: Option<Body>,
    cancel: Option<Cancel>,
}

impl Queued {
    fn new(run: Body, cancel: Cancel) -> Queued {
        Queued {
            run: Some(run),
            cancel: Some(cancel),
        }
    }

    fn run(mut self) {
        let Some(run) = self.run.take() else {
            return;
        };
        self.cancel = None;
        run();
    }
}

impl Drop for Queued {
    fn drop(&mut self) {
        if self.run.is_some()
            && let Some(cancel) = self.cancel.take()
        {
            cancel();
        }
    }
}

/// The queues, and whether the pool is stopping.
struct State {
    interactive: VecDeque<Queued>,
    background: VecDeque<Queued>,
    stopping: bool,
}

/// **The threads and the queues.** One mutex, two deques, one condition variable — the work is a flat map over
/// independent files, so a single queue is what makes the priority order exact and the byte budget of a wave possible.
struct Pool {
    state: Mutex<State>,
    work: Condvar,
    /// **The scopes with jobs still to run.** A scope's jobs are not in the global queues — see [`ScopeState`] —
    /// so an idle worker looks here after the global queues are empty.
    scopes: Mutex<Vec<std::sync::Weak<ScopeState>>>,
    /// **The pool's own threads, by identity.** What a caller consults to know whether it is already one of them: a
    /// job that runs `for_each_worker` must not count itself twice, and a test must be able to say "these threads and
    /// no others". A registry rather than a thread-local, which is a rule this crate checks.
    worker_ids: Mutex<HashSet<ThreadId>>,
    /// How many threads are still alive, and the condition a shutdown waits on.
    remaining: Mutex<usize>,
    finished: Condvar,
    threads: Mutex<Option<Vec<JoinHandle<()>>>>,
    workers: usize,
}

enum Inner {
    /// No threads: every job runs on the caller, in order.
    Inline,
    Pool(Arc<Pool>),
}

/// **A handle to the process's CPU executor** — cloneable, cheap, and the only way analysis work is run.
#[derive(Clone)]
pub struct Compute {
    inner: Arc<Inner>,
}

impl Compute {
    /// Is the calling thread one of this pool's workers? A scope's caller consults this before helping — see
    /// [`Scope::wait`].
    fn is_a_worker_thread(&self) -> bool {
        match &*self.inner {
            Inner::Inline => false,
            Inner::Pool(pool) => pool.is_a_worker_thread(),
        }
    }

    /// **One pool, `workers` threads, each with `stack_bytes` of stack.**
    ///
    /// # Panics
    ///
    /// Panics if a worker thread cannot be created: a server that cannot start its compute threads cannot analyse,
    /// and reporting that as a panic at startup is the honest form of the failure.
    pub fn pool(workers: usize, stack_bytes: usize) -> Compute {
        let workers = workers.max(1);
        let pool = Arc::new(Pool {
            state: Mutex::new(State {
                interactive: VecDeque::new(),
                background: VecDeque::new(),
                stopping: false,
            }),
            work: Condvar::new(),
            scopes: Mutex::new(Vec::new()),
            worker_ids: Mutex::new(HashSet::new()),
            remaining: Mutex::new(workers),
            finished: Condvar::new(),
            threads: Mutex::new(None),
            workers,
        });
        let mut handles = Vec::with_capacity(workers);
        for index in 0..workers {
            let pool = pool.clone();
            let handle = thread::Builder::new()
                .name(format!("emmylua-compute-{index}"))
                .stack_size(stack_bytes)
                .spawn(move || pool_worker(&pool))
                .expect("a compute worker thread");
            handles.push(handle);
        }
        if let Ok(mut threads) = pool.threads.lock() {
            *threads = Some(handles);
        }
        Compute {
            inner: Arc::new(Inner::Pool(pool)),
        }
    }

    /// **No threads**: every job runs on the caller, in order. The default for a session.
    pub fn inline() -> Compute {
        Compute {
            inner: Arc::new(Inner::Inline),
        }
    }

    /// How many jobs can run at once (1 for an inline compute).
    pub fn workers(&self) -> usize {
        match &*self.inner {
            Inner::Inline => 1,
            Inner::Pool(pool) => pool.workers,
        }
    }

    fn is_inline(&self) -> bool {
        matches!(&*self.inner, Inner::Inline)
    }

    /// **Run one job and answer its result** — `Job` is a future; a synchronous caller uses [`Job::wait`].
    ///
    /// A panic inside `job` is resumed in the waiter, not on the worker: the pool survives, which is the property
    /// that lets a request's mistake stay a request's mistake.
    pub fn run<R: Send + 'static>(
        &self,
        priority: Priority,
        job: impl FnOnce() -> R + Send + 'static,
    ) -> Job<R> {
        let state = Arc::new(JobState::new());
        match &*self.inner {
            Inner::Inline => {
                state.complete(catch_unwind(AssertUnwindSafe(job)));
            }
            Inner::Pool(_) => {
                let finish = state.clone();
                let body: Body = Box::new(move || {
                    finish.complete(catch_unwind(AssertUnwindSafe(job)));
                });
                let cancelled = state.clone();
                let cancel: Cancel = Box::new(move || cancelled.cancel());
                self.submit(priority, Queued::new(body, cancel));
            }
        }
        Job { state }
    }

    /// **Run jobs that borrow the caller's data**, and do not return until every one of them has finished.
    ///
    /// A job spawned into the scope may spawn further jobs through the same scope; the scope waits for those too.
    /// A panic in a job is resumed on the thread that called `scope`, after the scope's jobs have finished; a panic
    /// in `body` takes precedence over it.
    ///
    /// The spawned closures are erased to `'static`, which is sound for the reason the scope exists: nothing that
    /// borrows `'scope` can outlive the scope, and the scope does not return while a job is pending.
    pub fn scope<'scope, R>(&self, body: impl FnOnce(&Scope<'scope>) -> R + 'scope) -> R {
        self.scope_with(true, body)
    }

    /// [`Compute::scope`], with the choice of whether the waiting caller may run its own scope's jobs.
    ///
    /// `for_each_worker` passes `false`: its jobs wait on a barrier, so a caller that ran one would arrive twice and
    /// leave the last worker with a job nobody picks up.
    fn scope_with<'scope, R>(
        &self,
        helping: bool,
        body: impl FnOnce(&Scope<'scope>) -> R + 'scope,
    ) -> R {
        let state = Arc::new(ScopeState::new(helping));
        if let Inner::Pool(pool) = &*self.inner
            && let Ok(mut scopes) = pool.scopes.lock()
        {
            scopes.push(Arc::downgrade(&state));
        }
        let scope = Scope {
            compute: self.clone(),
            state: state.clone(),
            marker: PhantomData,
        };
        let outcome = catch_unwind(AssertUnwindSafe(|| body(&scope)));
        let from_a_job = scope.wait();
        match outcome {
            Ok(value) => {
                if let Some(panic) = from_a_job {
                    resume_unwind(panic);
                }
                value
            }
            Err(panic) => {
                // The job's panic is older and would be a second one; the body's is the answer.
                drop(from_a_job);
                resume_unwind(panic)
            }
        }
    }

    /// **Run `f` once on every worker thread, and once on the caller** — what a thread-local allocator needs.
    ///
    /// `f` must not panic: the jobs wait on a barrier so that every worker is visited exactly once, and a panicking
    /// closure would leave the others waiting. Panics are caught and resumed on the caller after the barrier, so a
    /// bug here is reported rather than deadlocked — but a caller that panics is still a caller that misused this.
    pub fn for_each_worker(&self, f: impl Fn() + Send + Sync) {
        let Inner::Pool(pool) = &*self.inner else {
            f();
            return;
        };
        // **One visit per worker, with the caller counting as one when it is a worker itself.** The caller runs `f`
        // on its own thread at the end; the jobs cover the other workers. A job that blocks on the barrier occupies
        // its worker, so `jobs` distinct workers is what the barrier proves; the waiter does not help here, or it
        // would be both a job and the caller.
        let here = pool.is_a_worker_thread();
        let jobs = if here {
            pool.workers.saturating_sub(1)
        } else {
            pool.workers
        };
        let f = Arc::new(f);
        if jobs > 0 {
            let barrier = Arc::new(Barrier::new(jobs));
            self.scope_with(false, |scope| {
                for _ in 0..jobs {
                    let barrier = barrier.clone();
                    let f = f.clone();
                    scope.spawn(move || {
                        let outcome = catch_unwind(AssertUnwindSafe(|| f()));
                        barrier.wait();
                        if let Err(panic) = outcome {
                            resume_unwind(panic);
                        }
                    });
                }
            });
        }
        f();
    }

    /// **Stop the pool**: drop the queue (a queued job is cancelled), let the running jobs finish for `grace`, and
    /// join the threads that finished. A job that outlives `grace` is left to the process — the runtime's own
    /// `shutdown_timeout` already makes that trade — and later [`Compute::run`] calls execute inline, so a caller
    /// cannot hang on a pool that is no longer there.
    pub fn shutdown(&self, grace: Duration) {
        let Inner::Pool(pool) = &*self.inner else {
            return;
        };
        {
            let Ok(mut state) = pool.state.lock() else {
                return;
            };
            state.stopping = true;
            state.interactive.clear();
            state.background.clear();
        }
        // **A scope's queued jobs are cancelled the same way**, so a caller waiting for its scope is released rather
        // than left waiting for work that will never run. The `Queued` drop calls the cancel callback, which is what
        // decrements the scope's pending count.
        if let Ok(mut scopes) = pool.scopes.lock() {
            for weak in scopes.drain(..) {
                if let Some(scope) = weak.upgrade()
                    && let Ok(mut queue) = scope.queue.lock()
                {
                    queue.clear();
                }
            }
        }
        pool.work.notify_all();

        let deadline = Instant::now() + grace;
        let Ok(mut remaining) = pool.remaining.lock() else {
            return;
        };
        while *remaining > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            remaining = pool
                .finished
                .wait_timeout(remaining, left)
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
        }
        let all_finished = *remaining == 0;
        drop(remaining);

        let handles = pool
            .threads
            .lock()
            .ok()
            .and_then(|mut threads| threads.take());
        let Some(handles) = handles else {
            return;
        };
        if all_finished {
            for handle in handles {
                let _ = handle.join();
            }
        }
    }

    fn submit(&self, priority: Priority, job: Queued) {
        match &*self.inner {
            Inner::Inline => job.run(),
            Inner::Pool(pool) => pool.submit(priority, job),
        }
    }

    /// **Wake the pool after a scope has published a job** — taken under the state mutex so that a worker that has
    /// just found the queues empty and is about to wait cannot lose the wakeup.
    fn wake_workers(&self) {
        let Inner::Pool(pool) = &*self.inner else {
            return;
        };
        if let Ok(state) = pool.state.lock() {
            // Under the mutex, for the reason `Pool::submit` states: the worker checks and waits under it.
            pool.work.notify_all();
            drop(state);
        }
    }
}

impl Pool {
    /// Is the calling thread one of this pool's workers?
    fn is_a_worker_thread(&self) -> bool {
        self.worker_ids
            .lock()
            .map(|ids| ids.contains(&thread::current().id()))
            .unwrap_or(false)
    }

    fn submit(&self, priority: Priority, job: Queued) {
        {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            if state.stopping {
                drop(state);
                // **A job submitted after the stop runs on the caller**: the threads are gone, and a caller that
                // waits for an answer must get one rather than a hang.
                job.run();
                return;
            }
            match priority {
                Priority::Interactive => state.interactive.push_back(job),
                Priority::Background => state.background.push_back(job),
            }
            // **Under the mutex.** A worker checks the queues and waits while holding this mutex; notifying after
            // releasing it would let the worker wait between the push and the wake and sleep on a full queue.
            self.work.notify_one();
        }
    }
}

/// A worker: an interactive job first, then a background one, then a scope's queued work, else wait.
fn pool_worker(pool: &Arc<Pool>) {
    if let Ok(mut ids) = pool.worker_ids.lock() {
        ids.insert(thread::current().id());
    }
    loop {
        let job = {
            let Ok(mut state) = pool.state.lock() else {
                return;
            };
            loop {
                if state.stopping {
                    drop(state);
                    worker_exit(pool);
                    return;
                }
                if let Some(job) = state
                    .interactive
                    .pop_front()
                    .or_else(|| state.background.pop_front())
                {
                    break job;
                }
                // **A scope's jobs are the wave's files**, and they come after the global queues: an interactive
                // request still overtakes the next file. The lookup is made under the state mutex, which is the
                // mutex a publisher takes after queueing a job, so the wake cannot be lost between this check and
                // the wait below.
                if let Some(job) = take_a_scoped_job(pool) {
                    break job;
                }
                state = pool
                    .work
                    .wait(state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        };
        job.run();
    }
}

/// Take one job from any live scope, while the pool's state mutex is held.
///
/// Scope jobs are not in the global queues (see [`ScopeState`]): a scope's caller must be able to run *its own* jobs
/// while it waits without ever running another caller's — see [`Scope::wait`]. The registry is cleaned of scopes whose
/// last handle is gone.
fn take_a_scoped_job(pool: &Pool) -> Option<Queued> {
    let Ok(mut scopes) = pool.scopes.lock() else {
        return None;
    };
    let mut found = None;
    scopes.retain(|weak| {
        let Some(scope) = weak.upgrade() else {
            return false;
        };
        if found.is_none()
            && let Ok(mut queue) = scope.queue.lock()
        {
            found = queue.pop_front();
        }
        true
    });
    found
}

fn worker_exit(pool: &Pool) {
    if let Ok(mut remaining) = pool.remaining.lock() {
        *remaining = remaining.saturating_sub(1);
        if *remaining == 0 {
            pool.finished.notify_all();
        }
    }
}

/// The state of one job: its outcome when it is done, and the waker to tell the waiter about it.
struct JobState<R> {
    done: Mutex<JobDone<R>>,
    ready: Condvar,
}

struct JobDone<R> {
    outcome: Option<Result<R, Panic>>,
    waker: Option<Waker>,
}

impl<R> JobState<R> {
    fn new() -> JobState<R> {
        JobState {
            done: Mutex::new(JobDone {
                outcome: None,
                waker: None,
            }),
            ready: Condvar::new(),
        }
    }

    fn complete(&self, outcome: Result<R, Panic>) {
        let waker = {
            let Ok(mut done) = self.done.lock() else {
                return;
            };
            done.outcome = Some(outcome);
            done.waker.take()
        };
        self.ready.notify_all();
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    fn cancel(&self) {
        self.complete(Err(Box::new(Cancelled)));
    }
}

/// The outcome of a job that was dropped by [`Compute::shutdown`] before it could run.
#[derive(Debug)]
struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the compute pool was shut down before this job ran")
    }
}

/// **One job's answer.** A future for the async side, [`Job::wait`] for the synchronous one.
pub struct Job<R> {
    state: Arc<JobState<R>>,
}

impl<R> Job<R> {
    /// Block until the job answers, and resume a panic it raised on this thread.
    pub fn wait(self) -> R {
        let Ok(mut done) = self.state.done.lock() else {
            resume_unwind(Box::new(Cancelled));
        };
        loop {
            if let Some(outcome) = done.outcome.take() {
                drop(done);
                return finished(outcome);
            }
            done = self
                .state
                .ready
                .wait(done)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
}

impl<R> Future for Job<R> {
    type Output = R;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<R> {
        let this = self.get_mut();
        let Ok(mut done) = this.state.done.lock() else {
            resume_unwind(Box::new(Cancelled));
        };
        if let Some(outcome) = done.outcome.take() {
            drop(done);
            return Poll::Ready(finished(outcome));
        }
        done.waker = Some(context.waker().clone());
        Poll::Pending
    }
}

fn finished<R>(outcome: Result<R, Panic>) -> R {
    match outcome {
        Ok(value) => value,
        Err(panic) => resume_unwind(panic),
    }
}

/// The shared state of one scope: the jobs it has spawned and nobody has taken yet, how many are outstanding, and
/// the first panic among them.
struct ScopeState {
    /// **This scope's jobs, waiting for a thread.** They are queued here rather than in the pool's global queues so
    /// that the caller waiting in [`Scope::wait`] runs *its own* jobs and nothing else: helping is how a
    /// `prepare_a_wave`-inside-`update_session` makes progress on one thread, and running another caller's job there
    /// would mean re-entering a lock the caller already holds.
    queue: Mutex<VecDeque<Queued>>,
    /// Whether the waiting caller may run the queue itself — see [`Compute::for_each_worker`].
    helping: bool,
    pending: Mutex<usize>,
    finished: Condvar,
    panic: Mutex<Option<Panic>>,
}

impl ScopeState {
    fn new(helping: bool) -> ScopeState {
        ScopeState {
            queue: Mutex::new(VecDeque::new()),
            helping,
            pending: Mutex::new(0),
            finished: Condvar::new(),
            panic: Mutex::new(None),
        }
    }

    fn pending(&self) -> MutexGuard<'_, usize> {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// **Publish one job.** The waiter and the pool both get a wakeup: either may be the thread that runs it.
    fn push(&self, job: Queued) {
        if let Ok(mut queue) = self.queue.lock() {
            queue.push_back(job);
        }
        self.finished.notify_all();
    }

    fn finish_one(&self) {
        let mut pending = self.pending();
        *pending = pending.saturating_sub(1);
        if *pending == 0 {
            self.finished.notify_all();
        }
    }
}

/// **The borrowing half of [`Compute::scope`]**: spawn jobs that may borrow the caller's data.
pub struct Scope<'scope> {
    compute: Compute,
    state: Arc<ScopeState>,
    marker: PhantomData<&'scope ()>,
}

impl<'scope> Scope<'scope> {
    /// Spawn one job into the scope. It may borrow `'scope`, and it runs after the pool's own queues (a scope is
    /// background work: an interactive job still overtakes the next file of a wave).
    pub fn spawn(&self, job: impl FnOnce() + Send + 'scope) {
        if self.compute.is_inline() {
            job();
            return;
        }
        *self.state.pending() += 1;
        // SAFETY: `Box<dyn FnOnce() + Send + 'scope>` is erased to `'static`. Nothing that borrows `'scope` outlives
        // the scope: `Compute::scope` does not return until `Scope::wait` has seen the pending count reach zero,
        // and every job decrements it (the `cancel` path included). The box is moved to exactly one thread and run
        // or dropped there, so the borrow ends before the scope's caller can hand the data to anyone else.
        let erased: Body = unsafe { transmute(Box::new(job) as BodyErased<'scope>) };
        let state = self.state.clone();
        let body: Body = Box::new(move || {
            let outcome = catch_unwind(AssertUnwindSafe(erased));
            if let Err(panic) = outcome
                && let Ok(mut first) = state.panic.lock()
                && first.is_none()
            {
                *first = Some(panic);
            }
            state.finish_one();
        });
        let cancelled = self.state.clone();
        let cancel: Cancel = Box::new(move || cancelled.finish_one());
        self.state.push(Queued::new(body, cancel));
        self.compute.wake_workers();
    }
}

type BodyErased<'scope> = Box<dyn FnOnce() + Send + 'scope>;

impl Scope<'_> {
    /// **Wait for every job spawned into the scope**, running this scope's own queued jobs on this thread (helping),
    /// and answer the first panic a job raised.
    ///
    /// Helping is what lets **a worker** open a scope and wait for it: the jobs it runs are this scope's, so a caller
    /// that already holds a lock can still make its scope progress, and a one-worker pool cannot deadlock against
    /// itself. A caller that is *not* a pool worker does not help: it has whatever stack its own thread has (a tool's
    /// main thread, 8 MB at most), and the parse of one file is exactly the recursion the pool's 16 MB stack exists
    /// for. It waits, and the pool's workers do the work — which is also why a scope's jobs live in the scope's queue
    /// rather than in the pool's.
    fn wait(&self) -> Option<Panic> {
        loop {
            if self.state.helping && self.compute.is_a_worker_thread() {
                let job = self
                    .state
                    .queue
                    .lock()
                    .ok()
                    .and_then(|mut queue| queue.pop_front());
                if let Some(job) = job {
                    job.run();
                    continue;
                }
            }
            let Ok(pending) = self.state.pending.lock() else {
                break;
            };
            if *pending == 0 {
                break;
            }
            // **A bounded wait rather than a prediction about who publishes next.** A job can be queued between the
            // check above and this wait; the publisher notifies, but that notify can arrive before the wait begins.
            // Two milliseconds is far below a parse and keeps the loop honest without a deadlock.
            let _ = self
                .state
                .finished
                .wait_timeout(pending, Duration::from_millis(2));
        }
        self.state
            .panic
            .lock()
            .ok()
            .and_then(|mut panic| panic.take())
    }
}

#[cfg(test)]
fn block_on<R>(job: Job<R>) -> R {
    let mut context = Context::from_waker(Waker::noop());
    let mut job = std::pin::pin!(job);
    loop {
        if let Poll::Ready(value) = job.as_mut().poll(&mut context) {
            return value;
        }
        thread::yield_now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::thread::ThreadId;

    fn pool(workers: usize) -> Compute {
        Compute::pool(workers, DEFAULT_STACK_BYTES)
    }

    /// Inline runs on the caller, in order, and `for_each_worker` visits it once.
    #[test]
    fn inline_runs_in_order() {
        let compute = Compute::inline();
        let log = Arc::new(Mutex::new(Vec::new()));
        for index in 0..3u32 {
            let log = log.clone();
            let job = compute.run(Priority::Interactive, move || {
                log.lock().unwrap().push(index);
                index
            });
            assert_eq!(job.wait(), index);
        }
        assert_eq!(*log.lock().unwrap(), vec![0, 1, 2]);
        assert_eq!(compute.workers(), 1);
        compute.for_each_worker(|| log.lock().unwrap().push(9));
        assert_eq!(*log.lock().unwrap(), vec![0, 1, 2, 9]);
    }

    /// A job's answer crosses the pool, both through `wait` and through the future.
    #[test]
    fn a_pool_answers_through_wait_and_through_the_future() {
        let compute = pool(2);
        assert_eq!(compute.run(Priority::Interactive, || 7).wait(), 7);
        assert_eq!(block_on(compute.run(Priority::Background, || 11)), 11);
        compute.shutdown(Duration::from_secs(2));
    }

    /// An interactive job overtakes a background one that was queued before it.
    #[test]
    fn interactive_jobs_overtake_background_jobs() {
        let compute = pool(1);
        let (started, started_rx) = mpsc::channel::<()>();
        let (release, release_rx) = mpsc::channel::<()>();
        let blocker = compute.run(Priority::Interactive, move || {
            started.send(()).unwrap();
            release_rx.recv().unwrap();
        });
        started_rx.recv().unwrap();

        let order = Arc::new(Mutex::new(Vec::new()));
        let first = order.clone();
        let background = compute.run(Priority::Background, move || {
            first.lock().unwrap().push("background");
        });
        let second = order.clone();
        let interactive = compute.run(Priority::Interactive, move || {
            second.lock().unwrap().push("interactive");
        });

        release.send(()).unwrap();
        blocker.wait();
        background.wait();
        interactive.wait();
        assert_eq!(*order.lock().unwrap(), vec!["interactive", "background"]);
        compute.shutdown(Duration::from_secs(2));
    }

    /// A scope may borrow, and does not return before its jobs have run.
    #[test]
    fn a_scope_borrows_and_waits() {
        let compute = pool(3);
        let data: Vec<usize> = (0..9).collect();
        let written = Arc::new(Mutex::new(vec![0usize; data.len()]));
        compute.scope(|scope| {
            for (index, value) in data.iter().enumerate() {
                let written = written.clone();
                let value = *value;
                scope.spawn(move || written.lock().unwrap()[index] = value * 2);
            }
        });
        assert_eq!(
            *written.lock().unwrap(),
            (0..9).map(|v| v * 2).collect::<Vec<_>>()
        );
        compute.shutdown(Duration::from_secs(2));
    }

    /// A job that opens a scope on a one-worker pool must help rather than deadlock.
    #[test]
    fn a_job_that_opens_a_scope_does_not_deadlock() {
        let compute = pool(1);
        let sum = Arc::new(AtomicUsize::new(0));
        let inner = compute.clone();
        let total = compute
            .run(Priority::Interactive, move || {
                inner.scope(|scope| {
                    for value in 0..4usize {
                        let sum = sum.clone();
                        scope.spawn(move || {
                            sum.fetch_add(value, Ordering::Relaxed);
                        });
                    }
                });
                sum.load(Ordering::Relaxed)
            })
            .wait();
        assert_eq!(total, 6);
        compute.shutdown(Duration::from_secs(2));
    }

    /// **A scope's waiter that is not a pool worker waits; it does not run the jobs itself.** A tool's main thread
    /// has a small stack, and a file's parse is the recursion the pool's stack exists for: `cpp_check --index` on the
    /// LLVM tree died with a main-thread stack overflow when the waiter helped.
    #[test]
    fn a_scope_called_from_a_plain_thread_runs_its_jobs_on_the_pool() {
        let compute = pool(2);
        let caller = thread::current().id();
        let seen = Arc::new(Mutex::new(Vec::new()));
        compute.scope(|scope| {
            for _ in 0..4 {
                let seen = seen.clone();
                scope.spawn(move || {
                    seen.lock().unwrap().push(thread::current().id());
                });
            }
        });
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 4);
        assert!(
            seen.iter().all(|id| *id != caller),
            "a job ran on the waiting thread: {seen:?}"
        );
        compute.shutdown(Duration::from_secs(2));
    }

    /// **A scope's waiter runs only its own scope's jobs.** With one worker, a job that holds a lock opens a scope;
    /// another job queued behind it wants the same lock. If the waiter helped with *any* queued job, it would run the
    /// second job while holding the lock and deadlock — the shape `prepare_a_wave` (read lock held, scope open) and a
    /// commit (write lock) had.
    #[test]
    fn a_scope_waiter_does_not_run_another_callers_job() {
        let compute = pool(1);
        let held = Arc::new(Mutex::new(()));
        let (finished_tx, finished_rx) = mpsc::channel();

        let scope_holder = held.clone();
        let inner = compute.clone();
        let outer = compute.run(Priority::Interactive, move || {
            let _held = scope_holder.lock().unwrap();
            inner.scope(|scope| {
                for _ in 0..4 {
                    scope.spawn(thread::yield_now);
                }
            });
            finished_tx.send(()).unwrap();
        });

        let waiter = held.clone();
        let other = compute.run(Priority::Interactive, move || {
            let _held = waiter.lock().unwrap();
            7
        });

        assert!(
            finished_rx.recv_timeout(Duration::from_secs(5)).is_ok(),
            "a scope's waiter ran another caller's job and deadlocked"
        );
        outer.wait();
        assert_eq!(other.wait(), 7);
        compute.shutdown(Duration::from_secs(2));
    }

    /// A panicking job is resumed in the waiter and the worker survives.
    #[test]
    fn a_panicking_job_does_not_kill_the_pool() {
        let compute = pool(1);
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            compute
                .run(Priority::Interactive, || panic!("a job's panic"))
                .wait();
        }));
        assert!(outcome.is_err());
        assert_eq!(compute.run(Priority::Interactive, || 3).wait(), 3);
        compute.shutdown(Duration::from_secs(2));
    }

    /// A panic inside a scope is resumed on the thread that called the scope, after the jobs have finished.
    #[test]
    fn a_panicking_scope_job_is_resumed_after_the_scope() {
        let compute = pool(2);
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            compute.scope(|scope| {
                scope.spawn(|| panic!("a scoped panic"));
            });
        }));
        assert!(outcome.is_err());
        assert_eq!(compute.run(Priority::Interactive, || 5).wait(), 5);
        compute.shutdown(Duration::from_secs(2));
    }

    /// `for_each_worker` visits every worker thread exactly once, plus the caller.
    #[test]
    fn for_each_worker_visits_every_thread() {
        let compute = pool(3);
        let seen = Arc::new(Mutex::new(HashSet::<ThreadId>::new()));
        let names = Arc::new(Mutex::new(HashSet::<String>::new()));
        {
            let seen = seen.clone();
            let names = names.clone();
            compute.for_each_worker(move || {
                seen.lock().unwrap().insert(thread::current().id());
                if let Some(name) = thread::current().name() {
                    names.lock().unwrap().insert(name.to_string());
                }
            });
        }
        assert_eq!(
            seen.lock().unwrap().len(),
            4,
            "three workers and the caller"
        );
        let names = names.lock().unwrap();
        for index in 0..3 {
            assert!(
                names.contains(&format!("emmylua-compute-{index}")),
                "the pool's own threads were visited: {names:?}"
            );
        }
        compute.shutdown(Duration::from_secs(2));
    }

    /// Many jobs, many answers, no lost wake.
    #[test]
    fn many_jobs_complete() {
        let compute = pool(4);
        let jobs: Vec<Job<usize>> = (0..2_000)
            .map(|value| compute.run(Priority::Background, move || value))
            .collect();
        let sum: usize = jobs.into_iter().map(Job::wait).sum();
        assert_eq!(sum, (0..2_000).sum::<usize>());
        compute.shutdown(Duration::from_secs(2));
    }

    /// After a shutdown, a job runs on the caller: a caller cannot hang on a pool that is gone.
    #[test]
    fn a_job_after_a_shutdown_runs_inline() {
        let compute = pool(2);
        compute.shutdown(Duration::from_secs(2));
        assert_eq!(compute.run(Priority::Interactive, || 13).wait(), 13);
    }
}
