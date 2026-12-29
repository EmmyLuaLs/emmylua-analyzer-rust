use crate::util;
mod analysis_state;
mod client;
mod client_id;
mod diagnostic_service;
mod lsp_features;
mod pull_cache;
mod query_runner;
mod recovery;
mod snapshot;
mod status_bar;
mod update_queue;
mod workspace_manager;
mod workspace_state;

pub use analysis_state::AnalysisState;
pub use client::ClientProxy;
pub use client_id::{ClientId, get_client_id};
pub use diagnostic_service::DiagnosticService;
pub use lsp_features::LspFeatures;
use lsp_server::{Connection, ErrorCode, RequestId, Response};
use lsp_types::ClientCapabilities;
pub use pull_cache::RequestManager;
pub use query_runner::{CancelSource, RequestOutcome, analysis_query, snapshot_query};
pub(crate) use recovery::RecoverySettings;
pub use snapshot::ServerContextSnapshot;
pub use status_bar::ProgressTask;
pub use status_bar::StatusBar;
use std::{collections::HashMap, future::Future, sync::Arc};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
pub use update_queue::{UpdateEvent, spawn_update_queue};
pub use workspace_manager::*;

use crate::context::snapshot::ServerContextInner;
use crate::util::catch_unwind;

pub struct ServerContext {
    inner: Arc<ServerContextInner>,
}

impl ServerContext {
    pub fn new(conn: Arc<Connection>, client_capabilities: ClientCapabilities) -> Self {
        let client = Arc::new(ClientProxy::new(conn));

        let analysis = Arc::new(AnalysisState::new());
        let lsp_features = Arc::new(LspFeatures::new(client_capabilities));
        let status_bar = Arc::new(StatusBar::new(
            client.clone(),
            lsp_features.supports_work_done_progress(),
        ));
        let file_diagnostic = Arc::new(DiagnosticService::new(
            analysis.clone(),
            status_bar.clone(),
            client.clone(),
        ));
        let workspace_manager = Arc::new(Mutex::new(WorkspaceManager::new(
            client.clone(),
            file_diagnostic.clone(),
            lsp_features.clone(),
        )));

        let (update_tx, update_rx) = tokio::sync::mpsc::unbounded_channel();
        let (fatal_tx, _) = tokio::sync::watch::channel(None);
        let inner = Arc::new(ServerContextInner {
            analysis,
            client,
            file_diagnostic,
            workspace_manager,
            status_bar,
            lsp_features,
            request_manager: Arc::new(RequestManager::new()),
            update_tx,
            cancellations: Arc::new(Mutex::new(HashMap::new())),
            recovery_lock: Arc::new(Mutex::new(())),
            recovery_settings: Arc::new(std::sync::Mutex::new(RecoverySettings::default())),
            fatal_tx,
        });
        spawn_update_queue(inner.clone(), update_rx);

        ServerContext { inner }
    }

    pub fn snapshot(&self) -> ServerContextSnapshot {
        ServerContextSnapshot::new(self.inner.clone())
    }

    pub fn send(&self, response: Response) {
        self.inner.client.send_response(response);
    }

    pub async fn task<T, F, Fut>(&self, req_id: RequestId, exec: F)
    where
        T: serde::Serialize + Send + 'static,
        F: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = RequestOutcome<T>> + Send + 'static,
    {
        let cancel_token = CancellationToken::new();

        {
            let mut cancellations = self.inner.cancellations.lock().await;
            cancellations.insert(req_id.clone(), cancel_token.clone());
        }

        let client = self.inner.client.clone();
        let cancellations = self.inner.cancellations.clone();
        let snapshot = self.snapshot();
        let request_snapshot = snapshot.clone();
        let request_token = cancel_token.clone();

        tokio::spawn(async move {
            // Catch panics so every request still gets a response.
            let res = catch_unwind(async {
                #[cfg(test)]
                if test_hooks::take_request_panic(&req_id) {
                    panic!("injected request handler panic");
                }
                if !request_snapshot.flush_updates(&request_token).await {
                    return if request_token.is_cancelled() {
                        RequestOutcome::Cancelled(CancelSource::Client)
                    } else {
                        RequestOutcome::Missing
                    };
                }
                exec(request_token).await
            })
            .await;

            let response = match res {
                Ok(RequestOutcome::Ready(value)) => Response::new_ok(req_id.clone(), value),
                Ok(RequestOutcome::Missing) => {
                    Response::new_ok(req_id.clone(), serde_json::Value::Null)
                }
                Ok(RequestOutcome::Cancelled(_)) => Response::new_err(
                    req_id.clone(),
                    ErrorCode::RequestCanceled as i32,
                    "cancel".to_string(),
                ),
                Err(payload) => {
                    let detail = util::describe_panic(payload.as_ref());
                    log::error!("request {:?} panicked: {}", req_id, detail);
                    match snapshot
                        .recover_after_panic(&format!("request {:?}", req_id))
                        .await
                    {
                        Ok(()) => Response::new_err(
                            req_id.clone(),
                            ErrorCode::InternalError as i32,
                            "internal error: request handler panicked; analysis state was rebuilt"
                                .to_string(),
                        ),
                        Err(error) => {
                            let message = format!(
                                "internal error: request handler panicked ({detail}); analysis recovery failed: {error}"
                            );
                            snapshot.report_fatal(message.clone());
                            Response::new_err(
                                req_id.clone(),
                                ErrorCode::InternalError as i32,
                                message,
                            )
                        }
                    }
                }
            };
            client.send_response(response);

            let mut cancellations = cancellations.lock().await;
            cancellations.remove(&req_id);
        });
    }

    pub async fn cancel(&self, req_id: RequestId) {
        let cancellations = self.inner.cancellations.lock().await;
        if let Some(cancel_token) = cancellations.get(&req_id) {
            cancel_token.cancel();
        }
    }

    pub(crate) fn fatal_receiver(&self) -> tokio::sync::watch::Receiver<Option<String>> {
        self.inner.fatal_tx.subscribe()
    }

    pub(crate) fn fatal_error(&self) -> Option<String> {
        self.inner.fatal_tx.borrow().clone()
    }

    pub async fn close(&self) {
        {
            let mut workspace_manager = self.inner.workspace_manager.lock().await;
            workspace_manager.watcher = None;
        }
        let _ = self.inner.update_tx.send(UpdateEvent::Shutdown);
    }

    pub async fn send_response(&self, response: Response) {
        self.inner.client.on_response(response).await;
    }
}

/// Test-only panic/failure injection points. They are keyed by request id,
/// notification URI or recovery origin so tests running in parallel cannot
/// consume each other's armed hook.
#[cfg(test)]
pub(crate) mod test_hooks {
    use lsp_server::RequestId;
    use lsp_types::Uri;
    use std::sync::Mutex;

    static REQUEST_PANIC: Mutex<Option<RequestId>> = Mutex::new(None);
    static UPDATE_PANIC: Mutex<Option<Uri>> = Mutex::new(None);
    static REBUILD_FAILURE: Mutex<Option<String>> = Mutex::new(None);
    static DIAGNOSTIC_GATE: Mutex<Option<DiagnosticGate>> = Mutex::new(None);

    struct DiagnosticGate {
        uri: Uri,
        version: Option<i32>,
        reached: Option<tokio::sync::oneshot::Sender<()>>,
        release: std::sync::Arc<tokio::sync::Notify>,
    }

    pub(crate) struct DiagnosticGateHandle {
        reached: tokio::sync::oneshot::Receiver<()>,
        release: std::sync::Arc<tokio::sync::Notify>,
    }

    impl DiagnosticGateHandle {
        pub(crate) async fn wait_reached(&mut self) {
            let _ = (&mut self.reached).await;
        }

        pub(crate) fn release(&self) {
            self.release.notify_one();
        }
    }

    impl Drop for DiagnosticGateHandle {
        fn drop(&mut self) {
            self.release.notify_one();
        }
    }

    /// Hold a diagnostic task after its analysis finished and before it publishes.
    pub(crate) fn arm_diagnostic_gate(uri: &Uri, version: Option<i32>) -> DiagnosticGateHandle {
        let (reached, reached_rx) = tokio::sync::oneshot::channel();
        let release = std::sync::Arc::new(tokio::sync::Notify::new());
        *DIAGNOSTIC_GATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(DiagnosticGate {
            uri: uri.clone(),
            version,
            reached: Some(reached),
            release: release.clone(),
        });
        DiagnosticGateHandle {
            reached: reached_rx,
            release,
        }
    }

    pub(crate) async fn maybe_wait_diagnostic(uri: &Uri, version: Option<i32>) {
        let gate = {
            let mut slot = DIAGNOSTIC_GATE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if slot
                .as_ref()
                .is_some_and(|gate| gate.uri == *uri && gate.version == version)
            {
                slot.take()
            } else {
                None
            }
        };
        if let Some(mut gate) = gate {
            if let Some(reached) = gate.reached.take() {
                let _ = reached.send(());
            }
            gate.release.notified().await;
        }
    }

    pub(crate) fn arm_request_panic(id: &RequestId) {
        *REQUEST_PANIC
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(id.clone());
    }

    pub(crate) fn take_request_panic(id: &RequestId) -> bool {
        take_if_matches(&REQUEST_PANIC, |armed| armed == id)
    }

    pub(crate) fn arm_update_panic(uri: &Uri) {
        *UPDATE_PANIC
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(uri.clone());
    }

    pub(crate) fn take_update_panic(uri: &Uri) -> bool {
        take_if_matches(&UPDATE_PANIC, |armed| armed == uri)
    }

    pub(crate) fn maybe_panic_update(uri: &Uri) {
        if take_update_panic(uri) {
            panic!("injected update worker panic");
        }
    }

    pub(crate) fn arm_rebuild_failure(origin: &str) {
        *REBUILD_FAILURE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(origin.to_string());
    }

    pub(crate) fn take_rebuild_failure(origin: &str) -> bool {
        take_if_matches(&REBUILD_FAILURE, |armed| armed == origin)
    }

    fn take_if_matches<T>(slot: &Mutex<Option<T>>, matches: impl FnOnce(&T) -> bool) -> bool {
        let mut armed = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if armed.as_ref().is_some_and(matches) {
            *armed = None;
            true
        } else {
            false
        }
    }
}
