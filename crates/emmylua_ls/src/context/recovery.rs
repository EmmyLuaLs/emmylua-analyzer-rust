//! Panic supervisor for the shared analysis database.
//!
//! A panic while handling a request or an update event can leave the shared
//! [`EmmyLuaAnalysis`] half-updated (in-progress cache entries, a partially
//! applied batch, ...). After catching such a panic the supervisor:
//!
//! 1. marks the analysis poisoned so new queries and updates wait;
//! 2. cancels diagnostic tasks and in-flight request tokens belonging to the
//!    old state;
//! 3. holds the recovery write gate while rebuilding a brand new analysis from
//!    workspace files on disk plus the open-document text snapshot;
//! 4. atomically installs the rebuilt database and unblocks waiters.
//!
//! If the rebuild fails the analysis stays poisoned, the client receives an
//! explicit error and the server main loop observes the fatal state and exits
//! with an error.

use emmylua_code_analysis::{EmmyLuaAnalysis, build_workspace_folders, collect_workspace_files};
use lsp_types::Uri;

use super::snapshot::ServerContextSnapshot;
use crate::util;

/// Arguments captured during initialization that the supervisor needs to
/// recreate the standard library part of the database.
#[derive(Clone, Default)]
pub(crate) struct RecoverySettings {
    pub resources_path: Option<String>,
    pub load_stdlib: bool,
}

impl ServerContextSnapshot {
    /// Runs [`Self::recover_from_panic`] under a second panic guard so a bug
    /// in the recovery path itself still turns into an explicit error instead
    /// of silently killing the supervising task.
    pub(crate) async fn recover_after_panic(&self, origin: &str) -> Result<(), String> {
        match util::catch_unwind(self.recover_from_panic(origin)).await {
            Ok(result) => result,
            Err(payload) => Err(format!(
                "recovery supervisor panicked: {}",
                util::describe_panic(payload.as_ref())
            )),
        }
    }

    /// Rebuilds the shared analysis after a handler panic.
    ///
    /// Returns `Ok(())` after a fresh database has been installed. On failure
    /// the analysis remains poisoned and the caller is expected to report a
    /// fatal error via [`Self::report_fatal`] so the server exits in order.
    pub(crate) async fn recover_from_panic(&self, origin: &str) -> Result<(), String> {
        // Mark the state unusable before any await so requests which arrive
        // while the recovery runs wait instead of reading the broken database.
        self.analysis().mark_poisoned();
        let _recovery_guard = self.inner.recovery_lock.lock().await;
        if !self.analysis().is_poisoned() {
            // Another supervisor task already finished a rebuild.
            return Ok(());
        }

        let origin = origin.to_string();
        log::error!("panic supervisor: rebuilding analysis after panic in {origin}");

        // Cancel tasks that hold old FileIds or diagnostics from the broken
        // database. Requests waiting on the poison signal will resume against
        // the rebuilt state.
        {
            let cancellations = self.inner.cancellations.lock().await;
            for token in cancellations.values() {
                token.cancel();
            }
        }
        self.file_diagnostic().cancel_all().await;
        self.file_diagnostic().cancel_workspace_diagnostic().await;

        // Block updates until the rebuilt database is installed. An update
        // that already synced its workspace text blocks on this gate and will
        // apply to the new database after recovery.
        let gate = self.analysis().lock_recovery_gate().await;
        let emmyrc = self
            .analysis()
            .with_recovery_snapshot(|analysis| analysis.get_emmyrc());
        let file_id_watermark = self
            .analysis()
            .with_recovery_snapshot(|analysis| analysis.file_id_high_water_mark());
        let (workspace_folders, open_files) = {
            let workspace = self.workspace_manager().lock().await;
            (
                workspace.workspace_folders.clone(),
                workspace
                    .open_file_texts
                    .iter()
                    .map(|(uri, text)| (uri.clone(), text.clone()))
                    .collect::<Vec<(Uri, String)>>(),
            )
        };
        let (resources_path, load_stdlib) = {
            let settings = self
                .inner
                .recovery_settings
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (settings.resources_path.clone(), settings.load_stdlib)
        };

        let build_origin = origin.clone();
        let build_result = tokio::task::spawn_blocking(move || -> Option<EmmyLuaAnalysis> {
            if injected_rebuild_failure(&build_origin) {
                return None;
            }
            let folders = build_workspace_folders(&workspace_folders, &emmyrc);
            let files = collect_workspace_files(&folders, &emmyrc, None, None)
                .into_iter()
                .map(|file| file.into_tuple())
                .collect::<Vec<_>>();
            let mut analysis = EmmyLuaAnalysis::new();
            analysis.update_config(emmyrc.clone());
            analysis.reserve_file_ids_from(file_id_watermark);
            if load_stdlib {
                analysis.init_std_lib(resources_path);
            }
            for workspace in &folders {
                if workspace.is_library {
                    analysis.add_library_workspace(workspace);
                } else {
                    analysis.add_main_workspace(workspace.root.clone());
                }
            }
            analysis.reload_workspace_files(files, open_files);
            Some(analysis)
        })
        .await;

        match build_result {
            Ok(Some(analysis)) => {
                self.analysis().install_recovered(analysis);
                drop(gate);
                log::info!("panic supervisor: analysis rebuilt after panic in {origin}");
                self.refresh_diagnostics_after_recovery().await;
                Ok(())
            }
            Ok(None) => {
                drop(gate);
                Err("analysis rebuild returned no state".to_string())
            }
            Err(error) => {
                drop(gate);
                let detail = if error.is_panic() {
                    util::describe_panic(error.into_panic().as_ref())
                } else {
                    "analysis rebuild task was cancelled".to_string()
                };
                Err(format!("analysis rebuild task failed: {detail}"))
            }
        }
    }

    async fn refresh_diagnostics_after_recovery(&self) {
        if self.lsp_features().supports_pull_diagnostic() {
            self.client().refresh_workspace_diagnostics();
        } else {
            self.file_diagnostic()
                .add_workspace_diagnostic_task(0, false)
                .await;
        }
    }
}

#[cfg(test)]
fn injected_rebuild_failure(origin: &str) -> bool {
    use crate::context::test_hooks;

    test_hooks::take_rebuild_failure(origin)
}

#[cfg(not(test))]
fn injected_rebuild_failure(_origin: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use emmylua_code_analysis::{Emmyrc, WorkspaceFolder, file_path_to_uri};
    use lsp_server::{Connection, ErrorCode, Message, RequestId, Response};
    use lsp_types::{
        ClientCapabilities, DidChangeTextDocumentParams, MessageType, ShowMessageParams, Uri,
    };

    use crate::context::{
        RequestOutcome, ServerContext, ServerContextSnapshot, UpdateEvent, test_hooks,
    };

    static NEXT_WORKSPACE: AtomicUsize = AtomicUsize::new(0);

    struct TestWorkspace {
        root: PathBuf,
    }

    impl TestWorkspace {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "emmylua-panic-supervisor-{tag}-{}-{}",
                std::process::id(),
                NEXT_WORKSPACE.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).expect("create test workspace");
            Self { root }
        }

        fn write(&self, name: &str, text: &str) -> PathBuf {
            let path = self.root.join(name);
            std::fs::write(&path, text).expect("write test lua file");
            path
        }
    }

    impl Drop for TestWorkspace {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    struct TestContext {
        context: ServerContext,
        snapshot: ServerContextSnapshot,
        client: Connection,
        uri: Uri,
    }

    async fn setup(workspace: &TestWorkspace, file: &PathBuf, initial_text: &str) -> TestContext {
        let (server, client) = Connection::memory();
        let context = ServerContext::new(Arc::new(server), ClientCapabilities::default());
        let snapshot = context.snapshot();
        let uri = file_path_to_uri(file).expect("file uri");
        {
            let mut manager = snapshot.workspace_manager().lock().await;
            manager.workspace_folders = vec![WorkspaceFolder::new(workspace.root.clone(), false)];
        }
        snapshot
            .analysis()
            .update(|analysis| {
                analysis.update_config(Arc::new(Emmyrc::default()));
                analysis.add_main_workspace(workspace.root.clone());
                analysis.update_file_by_uri(&uri, Some(initial_text.to_string()));
            })
            .await;
        TestContext {
            context,
            snapshot,
            client,
            uri,
        }
    }

    async fn cleanup(ctx: &TestContext) {
        ctx.snapshot.file_diagnostic().cancel_all().await;
        ctx.snapshot
            .file_diagnostic()
            .cancel_workspace_diagnostic()
            .await;
        ctx.context.close().await;
    }

    fn decl_names(analysis: &EmmyLuaAnalysis, uri: &Uri) -> Option<Vec<String>> {
        let file_id = analysis.get_file_id(uri)?;
        let model = analysis.semantic_model(file_id);
        let decls = model.decls()?;
        Some(decls.iter().map(|decl| decl.name.to_string()).collect())
    }

    async fn query_names(snapshot: &ServerContextSnapshot, uri: &Uri) -> Option<Vec<String>> {
        let snapshot = snapshot.clone();
        let uri = uri.clone();
        snapshot
            .analysis()
            .run_blocking(move |analysis| decl_names(analysis, &uri))
            .await
    }

    async fn wait_for_names(
        snapshot: &ServerContextSnapshot,
        uri: &Uri,
        expected: &[&str],
    ) -> Vec<String> {
        let expected = expected
            .iter()
            .map(|name| (*name).to_string())
            .collect::<Vec<_>>();
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(names) = query_names(snapshot, uri).await {
                if names == expected {
                    return names;
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for {expected:?}; last result: {names:?}"
                );
            } else if Instant::now() >= deadline {
                panic!("timed out waiting for {expected:?}; analysis unavailable");
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn recv_responses(client: &Connection, ids: &[RequestId]) -> Vec<Response> {
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut responses = Vec::new();
        while responses.len() < ids.len() {
            let now = Instant::now();
            assert!(
                now < deadline,
                "timed out waiting for responses {ids:?}; got {responses:?}"
            );
            match client.receiver.recv_timeout(deadline - now) {
                Ok(Message::Response(response)) if ids.contains(&response.id) => {
                    responses.push(response);
                }
                Ok(_) => {}
                Err(error) => panic!("failed to receive response: {error}"),
            }
        }
        responses
    }

    fn did_change(uri: &Uri, version: i32, text: &str) -> DidChangeTextDocumentParams {
        serde_json::from_value(serde_json::json!({
            "textDocument": { "uri": uri.to_string(), "version": version },
            "contentChanges": [ { "text": text } ]
        }))
        .expect("valid didChange params")
    }

    struct CaptureLogger;

    static LOGS: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    static CAPTURE_LOGGER: CaptureLogger = CaptureLogger;

    impl log::Log for CaptureLogger {
        fn enabled(&self, _metadata: &log::Metadata<'_>) -> bool {
            true
        }

        fn log(&self, record: &log::Record<'_>) {
            if let Some(logs) = LOGS.get() {
                logs.lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(format!("{}: {}", record.level(), record.args()));
            }
        }

        fn flush(&self) {}
    }

    fn install_logger() {
        let _ = LOGS.get_or_init(|| Mutex::new(Vec::new()));
        static INSTALL: std::sync::Once = std::sync::Once::new();
        INSTALL.call_once(|| {
            let _ = log::set_logger(&CAPTURE_LOGGER);
            log::set_max_level(log::LevelFilter::Info);
        });
    }

    fn logs_contain(fragment: &str) -> bool {
        LOGS.get().is_some_and(|logs| {
            logs.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .iter()
                .any(|line| line.contains(fragment))
        })
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn request_panic_rebuilds_state_and_logs_error() {
        install_logger();
        let workspace = TestWorkspace::new("request");
        let file = workspace.write("a.lua", "local from_disk = 1");
        let ctx = setup(&workspace, &file, "local before_rebuild = 1").await;
        {
            let mut manager = ctx.snapshot.workspace_manager().lock().await;
            manager.sync_open_file(ctx.uri.clone(), "local from_open = 1".to_string());
        }

        let panic_id = RequestId::from(91_001);
        test_hooks::arm_request_panic(&panic_id);
        ctx.context
            .task(panic_id.clone(), |_token| async {
                RequestOutcome::<serde_json::Value>::Ready(serde_json::json!({
                    "should_not": "be sent"
                }))
            })
            .await;

        // Wait until the panic was caught. Recovery may still be running or
        // may already have finished by the time the follow-up request is sent;
        // either way it must never read the old broken state.
        let deadline = Instant::now() + Duration::from_secs(10);
        while !logs_contain("injected request handler panic") {
            assert!(Instant::now() < deadline, "request panic was not observed");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }

        // A request issued after the panic must wait for the rebuild and read
        // the rebuilt database, never the old broken state.
        let followup_id = RequestId::from(91_002);
        let followup_snapshot = ctx.snapshot.clone();
        let followup_uri = ctx.uri.clone();
        ctx.context
            .task::<Vec<String>, _, _>(followup_id.clone(), move |_token| async move {
                let snapshot = followup_snapshot;
                match snapshot
                    .analysis()
                    .run_blocking(move |analysis| decl_names(analysis, &followup_uri))
                    .await
                {
                    Some(names) => RequestOutcome::Ready(names),
                    None => RequestOutcome::Missing,
                }
            })
            .await;

        let responses = recv_responses(&ctx.client, &[panic_id.clone(), followup_id.clone()]);
        let panic_response = responses
            .iter()
            .find(|response| response.id == panic_id)
            .expect("panic response");
        match &panic_response.response_result {
            Err(error) => {
                assert_eq!(error.code, ErrorCode::InternalError as i32);
                assert!(
                    error.message.contains("internal error"),
                    "message: {}",
                    error.message
                );
            }
            Ok(value) => panic!("expected an internal error response, got {value}"),
        }

        let followup_response = responses
            .iter()
            .find(|response| response.id == followup_id)
            .expect("follow-up response");
        let names: Vec<String> = serde_json::from_value(
            followup_response
                .response_result
                .as_ref()
                .expect("follow-up request must succeed")
                .clone(),
        )
        .expect("declaration names");
        assert_eq!(names, vec!["from_open".to_string()]);
        assert!(!ctx.snapshot.analysis().is_poisoned());

        assert!(logs_contain("injected request handler panic"));
        assert!(logs_contain("panic supervisor: analysis rebuilt"));

        cleanup(&ctx).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn update_worker_panic_rebuilds_state_and_keeps_processing() {
        install_logger();
        let workspace = TestWorkspace::new("update");
        let file = workspace.write("a.lua", "local disk_value = 1");
        let ctx = setup(&workspace, &file, "local initial_value = 1").await;

        test_hooks::arm_update_panic(&ctx.uri);
        let change = did_change(&ctx.uri, 2, "local changed_value = 1");
        ctx.snapshot
            .update_tx()
            .send(UpdateEvent::DidChange(change))
            .expect("send didChange");

        // The handler synced the open-file text and then panicked before
        // touching the analysis. Recovery must rebuild from that open text.
        let names = wait_for_names(&ctx.snapshot, &ctx.uri, &["changed_value"]).await;
        assert_eq!(names, vec!["changed_value".to_string()]);

        // The update worker must still be alive and process later notifications.
        let followup = did_change(&ctx.uri, 3, "local after_recovery = 1");
        ctx.snapshot
            .update_tx()
            .send(UpdateEvent::DidChange(followup))
            .expect("send follow-up didChange");
        let names = wait_for_names(&ctx.snapshot, &ctx.uri, &["after_recovery"]).await;
        assert_eq!(names, vec!["after_recovery".to_string()]);

        assert!(logs_contain("update worker panicked"));
        assert!(logs_contain("panic supervisor: analysis rebuilt"));

        cleanup(&ctx).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_rebuild_is_reported_as_fatal() {
        let workspace = TestWorkspace::new("failure");
        let file = workspace.write("a.lua", "local value = 1");
        let ctx = setup(&workspace, &file, "local value = 1").await;

        let origin = "injected rebuild failure test";
        test_hooks::arm_rebuild_failure(origin);
        let error = ctx
            .snapshot
            .recover_from_panic(origin)
            .await
            .expect_err("rebuild must fail");
        assert!(
            error.contains("returned no state"),
            "unexpected error: {error}"
        );
        assert!(ctx.snapshot.analysis().is_poisoned());

        ctx.snapshot
            .report_fatal(format!("recovery failed: {error}"));
        assert!(ctx.context.fatal_error().is_some());
        assert!(
            ctx.client
                .receiver
                .recv_timeout(Duration::from_secs(5))
                .is_ok_and(|message| match message {
                    Message::Notification(notification) => {
                        notification.method == "window/showMessage"
                            && serde_json::from_value::<ShowMessageParams>(notification.params)
                                .is_ok_and(|params| {
                                    params.typ == MessageType::ERROR
                                        && params.message.contains("recovery failed")
                                })
                    }
                    _ => false,
                }),
            "expected an explicit window/showMessage error"
        );

        // Queries issued while poisoned wait and never observe the broken state.
        let query_snapshot = ctx.snapshot.clone();
        let query = async move { query_snapshot.analysis().run_blocking(|_| Some(1)).await };
        assert!(
            tokio::time::timeout(Duration::from_millis(100), query)
                .await
                .is_err(),
            "a poisoned analysis must not serve queries"
        );

        cleanup(&ctx).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn recovery_accepts_files_after_a_high_file_id_watermark() {
        install_logger();
        let workspace = TestWorkspace::new("high-watermark");
        let file = workspace.write("a.lua", "local from_disk = 1");
        let ctx = setup(&workspace, &file, "local from_disk = 1").await;
        ctx.snapshot
            .analysis()
            .update(|analysis| analysis.reserve_file_ids_from(65_537))
            .await;

        ctx.snapshot
            .recover_after_panic("high file-id watermark test")
            .await
            .expect("recovery must accept files above the reserved watermark");

        let names = wait_for_names(&ctx.snapshot, &ctx.uri, &["from_disk"]).await;
        assert_eq!(names, vec!["from_disk".to_string()]);
        let file_id = ctx
            .snapshot
            .analysis()
            .with_snapshot(|analysis| analysis.get_file_id(&ctx.uri))
            .flatten()
            .expect("rebuilt database must contain the workspace file");
        assert!(file_id.id >= 65_537);

        cleanup(&ctx).await;
    }
}
