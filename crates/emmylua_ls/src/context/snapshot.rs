use lsp_server::RequestId;
use lsp_types::{MessageType, ShowMessageParams};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;

use crate::context::{UpdateEvent, lsp_features::LspFeatures};

use super::{
    AnalysisState, RequestManager, client::ClientProxy, diagnostic_service::DiagnosticService,
    recovery::RecoverySettings, status_bar::StatusBar, workspace_manager::WorkspaceManager,
};

#[derive(Clone)]
pub struct ServerContextSnapshot {
    pub(super) inner: Arc<ServerContextInner>,
}

impl ServerContextSnapshot {
    pub fn new(inner: Arc<ServerContextInner>) -> Self {
        Self { inner }
    }

    pub fn analysis(&self) -> &AnalysisState {
        &self.inner.analysis
    }

    pub fn client(&self) -> &ClientProxy {
        &self.inner.client
    }

    pub fn file_diagnostic(&self) -> &DiagnosticService {
        &self.inner.file_diagnostic
    }

    pub fn workspace_manager(&self) -> &Mutex<WorkspaceManager> {
        &self.inner.workspace_manager
    }

    pub fn status_bar(&self) -> &StatusBar {
        &self.inner.status_bar
    }

    pub fn lsp_features(&self) -> &LspFeatures {
        &self.inner.lsp_features
    }

    pub fn request_manager(&self) -> &RequestManager {
        &self.inner.request_manager
    }

    pub fn update_tx(&self) -> &tokio::sync::mpsc::UnboundedSender<UpdateEvent> {
        &self.inner.update_tx
    }

    /// Wait until every document update queued before this call has been applied.
    ///
    /// Returns `false` when the caller is cancelled or the update worker is gone.
    pub(crate) async fn flush_updates(&self, cancel_token: &CancellationToken) -> bool {
        let (done, ready) = tokio::sync::oneshot::channel();
        if self.update_tx().send(UpdateEvent::Flush(done)).is_err() {
            return false;
        }
        tokio::select! {
            _ = cancel_token.cancelled() => false,
            result = ready => result.is_ok(),
        }
    }

    /// Records the arguments needed to reload the standard library when the
    /// analysis has to be rebuilt from disk after a panic.
    pub(crate) fn set_recovery_settings(&self, resources_path: Option<String>, load_stdlib: bool) {
        let mut settings = self
            .inner
            .recovery_settings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        settings.resources_path = resources_path;
        settings.load_stdlib = load_stdlib;
    }

    /// Reports an unrecoverable error: the client sees a window/showMessage
    /// error and the server main loop exits with this message.
    pub(crate) fn report_fatal(&self, message: impl Into<String>) {
        let message = message.into();
        log::error!("fatal: {message}");
        self.client().show_message(ShowMessageParams {
            typ: MessageType::ERROR,
            message: message.clone(),
        });
        let _ = self.inner.fatal_tx.send_replace(Some(message));
    }
}

pub struct ServerContextInner {
    pub analysis: Arc<AnalysisState>,
    pub client: Arc<ClientProxy>,
    pub file_diagnostic: Arc<DiagnosticService>,
    pub workspace_manager: Arc<Mutex<WorkspaceManager>>,
    pub status_bar: Arc<StatusBar>,
    pub lsp_features: Arc<LspFeatures>,
    pub request_manager: Arc<RequestManager>,
    pub update_tx: tokio::sync::mpsc::UnboundedSender<UpdateEvent>,
    pub cancellations: Arc<Mutex<HashMap<RequestId, CancellationToken>>>,
    pub recovery_lock: Arc<Mutex<()>>,
    pub recovery_settings: Arc<std::sync::Mutex<RecoverySettings>>,
    pub fatal_tx: watch::Sender<Option<String>>,
}
