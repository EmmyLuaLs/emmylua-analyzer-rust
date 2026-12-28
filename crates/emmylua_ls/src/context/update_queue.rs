//! # File update queue
//!
//! All filesystem changes are enqueued and processed serially by one worker, guaranteeing:
//! - open/change/close/watch/rename ordering;
//! - the notification loop never blocks;
//! - `$/cancelRequest` is always handled promptly.

use std::sync::Arc;

use lsp_types::{
    DidChangeTextDocumentParams, DidChangeWatchedFilesParams, DidCloseTextDocumentParams,
    DidOpenTextDocumentParams, RenameFilesParams,
};
use tokio::sync::mpsc;

use crate::handlers;
use crate::util;

use super::snapshot::{ServerContextInner, ServerContextSnapshot};

pub enum UpdateEvent {
    DidOpen(DidOpenTextDocumentParams),
    DidChange(DidChangeTextDocumentParams),
    DidClose(DidCloseTextDocumentParams),
    DidChangeWatchedFiles(DidChangeWatchedFilesParams),
    DidRenameFiles(RenameFilesParams),
    /// Wake a request after every earlier document change is visible.
    Flush(tokio::sync::oneshot::Sender<()>),
    Shutdown,
}

impl UpdateEvent {
    fn description(&self) -> &'static str {
        match self {
            UpdateEvent::DidOpen(_) => "textDocument/didOpen",
            UpdateEvent::DidChange(_) => "textDocument/didChange",
            UpdateEvent::DidClose(_) => "textDocument/didClose",
            UpdateEvent::DidChangeWatchedFiles(_) => "workspace/didChangeWatchedFiles",
            UpdateEvent::DidRenameFiles(_) => "workspace/didRenameFiles",
            UpdateEvent::Flush(_) => "flush",
            UpdateEvent::Shutdown => "shutdown",
        }
    }
}

async fn handle_update_event(snapshot: ServerContextSnapshot, event: UpdateEvent) -> bool {
    match event {
        UpdateEvent::DidOpen(params) => {
            handlers::process_did_open_text_document(snapshot, params).await;
            false
        }
        UpdateEvent::DidChange(params) => {
            handlers::process_did_change_text_document(snapshot, params).await;
            false
        }
        UpdateEvent::DidClose(params) => {
            handlers::process_did_close_document(snapshot, params).await;
            false
        }
        UpdateEvent::DidChangeWatchedFiles(params) => {
            handlers::process_did_change_watched_files(snapshot, params).await;
            false
        }
        UpdateEvent::DidRenameFiles(params) => {
            handlers::process_did_rename_files_handler(snapshot, params).await;
            false
        }
        UpdateEvent::Flush(ready) => {
            let _ = ready.send(());
            false
        }
        UpdateEvent::Shutdown => true,
    }
}

pub fn spawn_update_queue(
    inner: Arc<ServerContextInner>,
    mut rx: mpsc::UnboundedReceiver<UpdateEvent>,
) {
    tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            let description = event.description();
            let snapshot = ServerContextSnapshot::new(inner.clone());
            let handled = util::catch_unwind(handle_update_event(snapshot.clone(), event)).await;
            let shutdown = match handled {
                Ok(shutdown) => shutdown,
                Err(payload) => {
                    let detail = util::describe_panic(payload.as_ref());
                    log::error!("update worker panicked while handling {description}: {detail}");
                    match snapshot
                        .recover_after_panic(&format!("update worker ({description})"))
                        .await
                    {
                        Ok(()) => {
                            log::warn!(
                                "update worker recovered after {description} panic; continuing with rebuilt analysis"
                            );
                            false
                        }
                        Err(error) => {
                            snapshot.report_fatal(format!(
                                "update worker panicked while handling {description} ({detail}) and analysis recovery failed: {error}"
                            ));
                            break;
                        }
                    }
                }
            };
            if shutdown {
                break;
            }
        }
    });
}
