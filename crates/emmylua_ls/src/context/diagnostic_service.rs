use std::{
    collections::HashMap,
    sync::Arc,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::Duration,
};

use emmylua_code_analysis::FileId;
use log::{debug, info};
use lsp_types::{Diagnostic, PublishDiagnosticsParams, Uri};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use super::{AnalysisState, ClientProxy, ProgressTask, StatusBar};

pub struct DiagnosticService {
    analysis: Arc<AnalysisState>,
    client: Arc<ClientProxy>,
    status_bar: Arc<StatusBar>,
    diagnostic_tasks: Arc<Mutex<HashMap<FileId, PendingDiagnostic>>>,
    next_diagnostic_generation: AtomicU64,
    workspace_diagnostic_token: Arc<Mutex<Option<CancellationToken>>>,
    workspace_run_lock: Arc<Mutex<()>>,
    workspace_diagnostic_done: AtomicBool,
    last_workspace_version: Arc<Mutex<Option<i64>>>,
}

struct PendingDiagnostic {
    generation: u64,
    token: CancellationToken,
}

impl DiagnosticService {
    pub fn new(
        analysis: Arc<AnalysisState>,
        status_bar: Arc<StatusBar>,
        client: Arc<ClientProxy>,
    ) -> Self {
        Self {
            analysis,
            client,
            diagnostic_tasks: Arc::new(Mutex::new(HashMap::new())),
            next_diagnostic_generation: AtomicU64::new(1),
            workspace_diagnostic_token: Arc::new(Mutex::new(None)),
            workspace_run_lock: Arc::new(Mutex::new(())),
            workspace_diagnostic_done: AtomicBool::new(false),
            last_workspace_version: Arc::new(Mutex::new(None)),
            status_bar,
        }
    }

    pub async fn add_diagnostic_task(&self, file_id: FileId, version: Option<i32>, interval: u64) {
        let generation = self
            .next_diagnostic_generation
            .fetch_add(1, Ordering::Relaxed);
        let cancel_token = CancellationToken::new();
        {
            let mut tasks = self.diagnostic_tasks.lock().await;
            if let Some(previous) = tasks.insert(
                file_id,
                PendingDiagnostic {
                    generation,
                    token: cancel_token.clone(),
                },
            ) {
                previous.token.cancel();
                debug!("cancel diagnostic: {:?}", file_id);
            }
        }

        let analysis = self.analysis.clone();
        let client = self.client.clone();
        let diagnostic_tasks = self.diagnostic_tasks.clone();
        let file_id_clone = file_id;
        let diagnostic_token = cancel_token.clone();

        tokio::spawn(async move {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(interval)) => {
                    let token_for_work = diagnostic_token.clone();
                    let result = analysis.run_blocking(move |analysis| {
                        if token_for_work.is_cancelled() {
                            return None;
                        }
                        let uri = analysis.get_uri(file_id_clone)?;
                        let diagnostics = analysis.diagnose_file(file_id_clone, token_for_work)?;
                        Some((uri, diagnostics))
                    })
                    .await;
                    #[cfg(test)]
                    if let Some((uri, _)) = &result {
                        crate::context::test_hooks::maybe_wait_diagnostic(uri, version).await;
                    }
                    let mut tasks = diagnostic_tasks.lock().await;
                    let is_current = tasks
                        .get(&file_id_clone)
                        .is_some_and(|task| task.generation == generation);
                    if is_current {
                        tasks.remove(&file_id_clone);
                    }
                    drop(tasks);
                    if !is_current {
                        return;
                    }
                    if let Some((uri, diagnostics)) = result {
                        client.publish_diagnostics(PublishDiagnosticsParams {
                            uri,
                            diagnostics,
                            version,
                        });
                    } else {
                        info!("file not found or cancelled: {:?}", file_id_clone);
                    }
                }
                _ = cancel_token.cancelled() => {
                    debug!("cancel diagnostic: {:?}", file_id_clone);
                }
            }
        });
    }

    // todo add message show
    pub async fn add_files_diagnostic_task(&self, file_ids: Vec<FileId>, interval: u64) {
        for file_id in file_ids {
            self.add_diagnostic_task(file_id, None, interval).await;
        }
    }

    /// Clear diagnostics for the given file.
    pub fn clear_push_file_diagnostics(&self, uri: Uri) {
        let diagnostic_param = PublishDiagnosticsParams {
            uri,
            diagnostics: vec![],
            version: None,
        };
        self.client.publish_diagnostics(diagnostic_param);
    }

    pub async fn add_workspace_diagnostic_task(&self, interval: u64, silent: bool) {
        let mut token = self.workspace_diagnostic_token.lock().await;
        if let Some(token) = token.as_ref() {
            token.cancel();
            debug!("cancel workspace diagnostic");
        }

        let cancel_token = CancellationToken::new();
        token.replace(cancel_token.clone());
        drop(token);

        let analysis = self.analysis.clone();
        let client_proxy = self.client.clone();
        let status_bar = self.status_bar.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(interval)) => {
                    let file_ids = analysis
                        .try_with_snapshot(|analysis| {
                            Some(analysis.db().main_workspace_file_ids())
                        })
                        .unwrap_or_default();
                    // Full-workspace diagnostics can be cancelled by semantic's pending-write
                    // (`cancel_others` triggered by Open/DidChange). Don't give up on a required
                    // full pass: after cancellation, wait and rerun with the latest snapshot until done or cancelled.
                    loop {
                        if cancel_token.is_cancelled() {
                            break;
                        }
                        let (result, completed) = run_workspace_batch(
                            analysis.clone(),
                            client_proxy.clone(),
                            status_bar.clone(),
                            file_ids.clone(),
                            cancel_token.clone(),
                            true,
                            !silent,
                        )
                        .await;
                        if completed {
                            let _ = result;
                        }
                        if completed || cancel_token.is_cancelled() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(interval)).await;
                    }
                }
                _ = cancel_token.cancelled() => {
                    log::info!("cancel workspace diagnostic");
                }
            }
        });
    }

    #[allow(unused)]
    pub async fn cancel_all(&self) {
        let mut tasks = self.diagnostic_tasks.lock().await;
        for task in tasks.values() {
            task.token.cancel();
        }
        tasks.clear();
    }

    pub async fn cancel_workspace_diagnostic(&self) {
        let mut token = self.workspace_diagnostic_token.lock().await;
        if let Some(token) = token.as_ref() {
            token.cancel();
            debug!("cancel workspace diagnostic");
        }
        token.take();
    }

    pub fn mark_workspace_diagnostic_done(&self) {
        self.workspace_diagnostic_done
            .store(true, Ordering::Release);
    }

    pub fn has_workspace_diagnostic_done(&self) -> bool {
        self.workspace_diagnostic_done.load(Ordering::Acquire)
    }

    pub async fn get_last_workspace_version(&self) -> Option<i64> {
        *self.last_workspace_version.lock().await
    }

    pub async fn set_last_workspace_version(&self, version: i64) {
        *self.last_workspace_version.lock().await = Some(version);
    }

    pub async fn pull_workspace_diagnostics_slow(
        &self,
        cancel_token: CancellationToken,
    ) -> Option<Vec<(Uri, Vec<Diagnostic>)>> {
        let mut token = self.workspace_diagnostic_token.lock().await;
        if let Some(token) = token.as_ref() {
            token.cancel();
            debug!("cancel workspace diagnostic");
        }
        token.replace(cancel_token.clone());
        drop(token);

        // Only one workspace diagnostic runner may run at a time; fast replaces slow.
        let _guard = self.workspace_run_lock.lock().await;

        let mut result = Vec::new();
        let main_workspace_file_ids = self
            .analysis
            .try_with_snapshot(|analysis| Some(analysis.db().main_workspace_file_ids()))
            .unwrap_or_default();

        for file_id in main_workspace_file_ids {
            if cancel_token.is_cancelled() {
                return None;
            }
            let token = cancel_token.clone();
            let (uri, diagnostics) = self
                .analysis
                .run_blocking(move |analysis| {
                    let uri = analysis.get_uri(file_id)?;
                    let diagnostics = analysis.diagnose_file(file_id, token)?;
                    Some((uri, diagnostics))
                })
                .await?;
            result.push((uri, diagnostics));
        }

        Some(result)
    }

    pub async fn pull_workspace_diagnostics_fast(
        &self,
        cancel_token: CancellationToken,
    ) -> Option<Vec<(Uri, Vec<Diagnostic>)>> {
        let mut token = self.workspace_diagnostic_token.lock().await;
        if let Some(token) = token.as_ref() {
            token.cancel();
            debug!("cancel workspace diagnostic");
        }
        token.replace(cancel_token.clone());
        drop(token);

        // Only one workspace diagnostic runner may run at a time; fast replaces slow.
        let _guard = self.workspace_run_lock.lock().await;

        let main_workspace_file_ids = self
            .analysis
            .try_with_snapshot(|analysis| Some(analysis.db().main_workspace_file_ids()))
            .unwrap_or_default();

        let (result, completed) = run_workspace_batch(
            self.analysis.clone(),
            self.client.clone(),
            self.status_bar.clone(),
            main_workspace_file_ids,
            cancel_token,
            false,
            true,
        )
        .await;

        if completed { Some(result) } else { None }
    }
}

async fn run_workspace_batch(
    analysis: Arc<AnalysisState>,
    client: Arc<ClientProxy>,
    status_bar: Arc<StatusBar>,
    file_ids: Vec<FileId>,
    cancel_token: CancellationToken,
    publish: bool,
    progress: bool,
) -> (Vec<(Uri, Vec<Diagnostic>)>, bool) {
    let valid_file_count = file_ids.len();
    if progress {
        status_bar
            .create_progress_task(ProgressTask::DiagnoseWorkspace)
            .await;
    }

    let (tx, mut rx) = tokio::sync::mpsc::channel::<Option<(Uri, Vec<Diagnostic>)>>(100);
    let mut result = Vec::new();

    let queue = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from(
        file_ids,
    )));
    let worker_count = AnalysisState::analysis_parallelism().max(1);
    for _ in 0..worker_count {
        let analysis = analysis.clone();
        let token = cancel_token.clone();
        let client = client.clone();
        let tx = tx.clone();
        let queue = queue.clone();
        tokio::spawn(async move {
            loop {
                let file_id = {
                    let mut queue = queue
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    queue.pop_front()
                };
                let Some(file_id) = file_id else {
                    break;
                };
                if token.is_cancelled() {
                    break;
                }
                let file_token = token.clone();
                let result = analysis
                    .run_blocking(move |analysis| {
                        let diagnostics = analysis.diagnose_file(file_id, file_token)?;
                        let uri = analysis.get_uri(file_id)?;
                        Some((uri, diagnostics))
                    })
                    .await;
                let Some((uri, diagnostics)) = result else {
                    let _ = tx.send(None).await;
                    continue;
                };
                if publish {
                    client.publish_diagnostics(PublishDiagnosticsParams {
                        uri: uri.clone(),
                        diagnostics: diagnostics.clone(),
                        version: None,
                    });
                }
                let _ = tx.send(Some((uri, diagnostics))).await;
            }
        });
    }
    drop(tx);

    let mut count = 0;
    if valid_file_count != 0 {
        if progress {
            let mut last_percentage = 0;
            while let Some(item) = rx.recv().await {
                if cancel_token.is_cancelled() {
                    break;
                }
                if let Some((uri, diagnostics)) = item {
                    result.push((uri, diagnostics));
                }
                count += 1;
                let percentage_done = ((count as f32 / valid_file_count as f32) * 100.0) as u32;
                if last_percentage != percentage_done {
                    last_percentage = percentage_done;
                    status_bar.update_progress_task(
                        ProgressTask::DiagnoseWorkspace,
                        Some(percentage_done),
                        Some(format!("diagnostic {}%", percentage_done)),
                    );
                }
                if count == valid_file_count {
                    break;
                }
            }
        } else {
            while rx.recv().await.is_some() {
                count += 1;
                if count == valid_file_count {
                    break;
                }
            }
        }
    }

    if progress {
        status_bar.finish_progress_task(
            ProgressTask::DiagnoseWorkspace,
            Some("Diagnosis complete".to_string()),
        );
    }

    (result, count == valid_file_count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::{ServerContext, test_hooks};
    use lsp_server::{Connection, Message};
    use lsp_types::ClientCapabilities;
    use std::time::{Duration, Instant};

    fn recv_publish_diagnostics(
        client: &Connection,
        timeout: Duration,
    ) -> Option<PublishDiagnosticsParams> {
        let deadline = Instant::now() + timeout;
        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
            match client.receiver.recv_timeout(remaining) {
                Ok(Message::Notification(notification))
                    if notification.method == "textDocument/publishDiagnostics" =>
                {
                    return serde_json::from_value(notification.params).ok();
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        None
    }

    async fn open_test_file(context: &ServerContext, uri: &Uri, source: &str) -> FileId {
        let snapshot = context.snapshot();
        snapshot
            .analysis()
            .update(|analysis| {
                analysis.update_file_by_uri(uri, Some(source.to_string()));
            })
            .await;
        snapshot
            .analysis()
            .try_with_snapshot(|analysis| analysis.get_file_id(uri))
            .expect("file id")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stale_diagnostic_result_does_not_overwrite_newer_version() {
        let (server, client) = Connection::memory();
        let context = ServerContext::new(Arc::new(server), ClientCapabilities::default());
        let uri: Uri = "file:///stale-diagnostic-version.lua".parse().unwrap();
        let file_id = open_test_file(&context, &uri, "local x = 1").await;

        // Let version 1 finish its analysis, then keep it from publishing.
        let mut gate = test_hooks::arm_diagnostic_gate(&uri, Some(1));
        context
            .snapshot()
            .file_diagnostic()
            .add_diagnostic_task(file_id, Some(1), 0)
            .await;
        gate.wait_reached().await;

        context
            .snapshot()
            .file_diagnostic()
            .add_diagnostic_task(file_id, Some(2), 0)
            .await;
        let published =
            recv_publish_diagnostics(&client, Duration::from_secs(5)).expect("newer diagnostics");
        assert_eq!(published.uri, uri);
        assert_eq!(published.version, Some(2));

        gate.release();
        assert!(
            recv_publish_diagnostics(&client, Duration::from_millis(200)).is_none(),
            "a superseded diagnostic task must not publish"
        );
        context.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn diagnostic_publication_carries_document_version() {
        let (server, client) = Connection::memory();
        let context = ServerContext::new(Arc::new(server), ClientCapabilities::default());
        let uri: Uri = "file:///diagnostic-document-version.lua".parse().unwrap();
        let file_id = open_test_file(&context, &uri, "local x = 1").await;

        for version in 1..=5 {
            context
                .snapshot()
                .file_diagnostic()
                .add_diagnostic_task(file_id, Some(version), 0)
                .await;
        }
        loop {
            let published = recv_publish_diagnostics(&client, Duration::from_secs(5))
                .expect("diagnostics publication");
            assert!(
                published.version.is_some(),
                "push diagnostics must carry the document version"
            );
            if published.version == Some(5) {
                break;
            }
        }
        assert!(
            recv_publish_diagnostics(&client, Duration::from_millis(200)).is_none(),
            "no diagnostic may overwrite the latest version"
        );
        context.close().await;
    }
}
