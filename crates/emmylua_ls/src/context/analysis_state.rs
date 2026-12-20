//! # AnalysisState — shared analysis state protected by a read-write lock
//!
//! Reads are served directly from the live `EmmyLuaAnalysis` under a
//! read lock; writes take the write lock exclusively. We do not clone the whole
//! analysis to run queries.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock, RwLockReadGuard};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, Semaphore, watch};

use emmylua_code_analysis::EmmyLuaAnalysis;
use emmylua_code_analysis::compute::{Compute, DEFAULT_STACK_BYTES, default_workers};

use crate::context::RequestOutcome;

pub struct AnalysisState {
    inner: Arc<RwLock<EmmyLuaAnalysis>>,
    compute: Compute,
    blocking_permits: Arc<Semaphore>,
    gate: Arc<tokio::sync::RwLock<()>>,
    /// Set after a caught panic and cleared only once a rebuilt analysis has
    /// been installed. New readers/updaters wait while this is set.
    poisoned: Arc<AtomicBool>,
    healthy: watch::Sender<bool>,
    _healthy_keepalive: watch::Receiver<bool>,
}

impl AnalysisState {
    pub fn new() -> Self {
        let (healthy, healthy_keepalive) = watch::channel(true);
        // One process-wide pool: tests and multiple servers in one process must
        // not each spin up their own worker set.
        static COMPUTE_POOL: OnceLock<Compute> = OnceLock::new();
        let compute = COMPUTE_POOL
            .get_or_init(|| Compute::pool(default_workers(), DEFAULT_STACK_BYTES))
            .clone();
        let mut analysis = EmmyLuaAnalysis::new();
        analysis.set_compute(compute.clone());
        Self {
            inner: Arc::new(RwLock::new(analysis)),
            compute,
            gate: Arc::new(tokio::sync::RwLock::new(())),
            poisoned: Arc::new(AtomicBool::new(false)),
            healthy,
            _healthy_keepalive: healthy_keepalive,
            blocking_permits: Arc::new(Semaphore::new(
                std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4),
            )),
        }
    }

    pub(crate) fn compute_handle(&self) -> Compute {
        self.compute.clone()
    }

    pub fn with_snapshot<T>(&self, f: impl FnOnce(&EmmyLuaAnalysis) -> T) -> Option<T> {
        if self.is_poisoned() {
            return None;
        }
        let analysis = self.read();
        Some(f(&analysis))
    }

    pub fn try_with_snapshot<R>(&self, f: impl FnOnce(&EmmyLuaAnalysis) -> Option<R>) -> Option<R> {
        if self.is_poisoned() {
            return None;
        }
        let analysis = self.read();
        f(&analysis)
    }

    /// Reads the current analysis even while it is poisoned. Only the recovery
    /// supervisor should use this: it needs the last valid configuration to
    /// rebuild the database.
    pub(crate) fn with_recovery_snapshot<T>(&self, f: impl FnOnce(&EmmyLuaAnalysis) -> T) -> T {
        let analysis = self.read();
        f(&analysis)
    }

    /// Whether a panic was caught and the analysis has not yet been rebuilt.
    pub fn is_poisoned(&self) -> bool {
        self.poisoned.load(Ordering::Acquire)
    }

    /// Marks the analysis as unusable. Queries and updates block until
    /// [`Self::install_recovered`] installs a fresh database.
    pub fn mark_poisoned(&self) {
        self.poisoned.store(true, Ordering::Release);
        let _ = self.healthy.send_replace(false);
    }

    fn mark_healthy(&self) {
        self.poisoned.store(false, Ordering::Release);
        let _ = self.healthy.send_replace(true);
    }

    async fn wait_until_healthy(&self) {
        if !self.is_poisoned() {
            return;
        }
        let mut healthy = self.healthy.subscribe();
        let healthy_now = *healthy.borrow();
        if healthy_now {
            return;
        }
        let _ = healthy.wait_for(|healthy| *healthy).await;
    }

    async fn acquire_read_gate(&self) -> Option<OwnedRwLockReadGuard<()>> {
        loop {
            self.wait_until_healthy().await;
            let gate = self.gate.clone().read_owned().await;
            if !self.is_poisoned() {
                return Some(gate);
            }
            drop(gate);
        }
    }

    /// Acquires the exclusive recovery gate regardless of the poisoned flag.
    /// Held by the supervisor from snapshot through installation so no update
    /// can commit to the old database while it is being replaced.
    pub(crate) async fn lock_recovery_gate(&self) -> OwnedRwLockWriteGuard<()> {
        self.gate.clone().write_owned().await
    }

    /// Replaces the whole database and clears the poisoned flag. The caller
    /// must hold the gate returned by [`Self::lock_recovery_gate`].
    pub(crate) fn install_recovered(&self, analysis: EmmyLuaAnalysis) {
        {
            let mut current = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *current = analysis;
        }
        self.mark_healthy();
    }

    /// Logical parallelism used by the analysis blocking pool.
    pub fn analysis_parallelism() -> usize {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
    }

    pub async fn run_blocking<R, F>(&self, f: F) -> Option<R>
    where
        R: Send + 'static,
        F: FnOnce(&EmmyLuaAnalysis) -> Option<R> + Send + 'static,
    {
        let _permit = self.blocking_permits.clone().acquire_owned().await.ok()?;
        let inner = self.inner.clone();
        let gate = self.acquire_read_gate().await?;
        let result = tokio::task::spawn_blocking(move || {
            let analysis = inner
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            drop(gate);
            f(&analysis)
        })
        .await;
        match result {
            Ok(value) => value,
            Err(err) => {
                if err.is_panic() {
                    std::panic::resume_unwind(err.into_panic());
                }
                None
            }
        }
    }

    pub async fn query_blocking<R, F>(&self, f: F) -> RequestOutcome<R>
    where
        R: Send + 'static,
        F: FnOnce(&EmmyLuaAnalysis) -> Option<R> + Send + 'static,
    {
        match self.run_blocking(f).await {
            Some(value) => RequestOutcome::Ready(value),
            None => RequestOutcome::Missing,
        }
    }

    pub async fn update<R>(&self, f: impl FnOnce(&mut EmmyLuaAnalysis) -> R) -> R {
        let inner = self.inner.clone();
        let gate = loop {
            self.wait_until_healthy().await;
            let gate = self.gate.clone().write_owned().await;
            if !self.is_poisoned() {
                break gate;
            }
            drop(gate);
        };
        let run = move || {
            let mut analysis = inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            drop(gate);
            f(&mut analysis)
        };
        if tokio::runtime::Handle::try_current()
            .map(|handle| handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
            .unwrap_or(false)
        {
            tokio::task::block_in_place(run)
        } else {
            run()
        }
    }

    fn read(&self) -> RwLockReadGuard<'_, EmmyLuaAnalysis> {
        self.inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Default for AnalysisState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[tokio::test]
    async fn update_broadcasts_analysis_state() {
        let state = AnalysisState::new();
        let uri = lsp_types::Uri::from_str("file:///C:/ws/snapshot.lua").unwrap();

        state
            .update(|analysis| {
                analysis.update_file_by_uri(&uri, Some("local x = 1".to_string()));
            })
            .await;

        // Read path uses the live analysis under a read lock.
        let result = state.try_with_snapshot(|analysis| {
            let file_id = analysis.get_file_id(&uri)?;
            let model = analysis.semantic_model(file_id);
            let decls = model.decls()?;
            Some((decls.len(), decls[0].name.as_str().to_string()))
        });
        assert_eq!(result, Some((1, "x".to_string())));
    }
    #[tokio::test]
    async fn blocking_query_and_update_complete() {
        let state = Arc::new(AnalysisState::new());
        let read_state = state.clone();
        let read = tokio::spawn(async move { read_state.run_blocking(|_| Some(1)).await });
        let write_state = state.clone();
        let write = tokio::spawn(async move { write_state.update(|_| 2).await });
        assert_eq!(read.await.unwrap(), Some(1));
        assert_eq!(write.await.unwrap(), 2);
    }
}
