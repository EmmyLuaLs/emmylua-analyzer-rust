use emmylua_code_analysis::{Emmyrc, read_file_with_encoding, uri_to_file_path};
use lsp_types::{DidChangeWatchedFilesParams, FileChangeType, Uri};
use std::sync::Arc;

use crate::context::{ServerContextSnapshot, UpdateEvent};

pub async fn on_did_change_watched_files(
    context: ServerContextSnapshot,
    params: DidChangeWatchedFilesParams,
) -> Option<()> {
    let _ = context
        .update_tx()
        .send(UpdateEvent::DidChangeWatchedFiles(params));
    Some(())
}

pub async fn process_did_change_watched_files(
    context: ServerContextSnapshot,
    params: DidChangeWatchedFilesParams,
) -> Option<()> {
    // Read workspace state and collect file events only while holding the outer lock; don't hold the lock across await/update.
    let (encoding, interval, lsp_features) = {
        // let workspace = context.workspace_manager().lock().await;
        let emmyrc = context
            .analysis()
            .with_snapshot(|analysis| analysis.get_emmyrc())
            .unwrap_or_else(|| Arc::new(Emmyrc::default()));
        let encoding = emmyrc.workspace.encoding.clone();
        let interval = emmyrc.diagnostics.diagnostic_interval.unwrap_or(500);
        (encoding, interval, context.lsp_features())
    };

    let mut removed_uris: Vec<Uri> = Vec::new();
    let mut emmyrc_updates: Vec<std::path::PathBuf> = Vec::new();
    let mut pending_read_uris: Vec<Uri> = Vec::new();

    {
        let workspace = context.workspace_manager().lock().await;
        for file_event in params.changes.into_iter() {
            let file_type = get_file_type(&file_event.uri);
            match file_type {
                Some(WatchedFileType::Lua) => {
                    if file_event.typ == FileChangeType::DELETED {
                        removed_uris.push(file_event.uri.clone());
                        if !lsp_features.supports_pull_diagnostic() {
                            context
                                .file_diagnostic()
                                .clear_push_file_diagnostics(file_event.uri);
                        }
                        continue;
                    }

                    if !workspace.is_open_file(&file_event.uri) {
                        if !workspace.is_workspace_file(&file_event.uri) {
                            continue;
                        }

                        if matches!(
                            file_event.typ,
                            FileChangeType::CREATED | FileChangeType::CHANGED
                        ) {
                            pending_read_uris.push(file_event.uri);
                        }
                    }
                }
                Some(WatchedFileType::Emmyrc) => {
                    if file_event.typ == FileChangeType::DELETED {
                        continue;
                    }
                    if let Some(config_path) = uri_to_file_path(&file_event.uri) {
                        emmyrc_updates.push(config_path);
                    }
                }
                None => {}
            }
        }
    }

    // Reading changed files is blocking I/O. Do it off the async worker and
    // after releasing the workspace lock, so requests can still consult the
    // workspace while disk reads are in flight.
    let watched_lua_files: Vec<(Uri, Option<String>)> = if pending_read_uris.is_empty() {
        Vec::new()
    } else {
        match tokio::task::spawn_blocking(move || {
            let mut files = Vec::with_capacity(pending_read_uris.len());
            for uri in pending_read_uris {
                let Some(path) = uri_to_file_path(&uri) else {
                    continue;
                };
                if let Some(text) = read_file_with_encoding(&path, &encoding) {
                    files.push((uri, Some(text)));
                } else {
                    log::warn!("failed to read watched file: {}", path.display());
                }
            }
            files
        })
        .await
        {
            Ok(files) => files,
            Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
            Err(error) => {
                log::error!("watched-file read task failed: {error}");
                Vec::new()
            }
        }
    };

    // Config updates must happen after releasing the workspace lock, as they re-acquire it internally.
    for config_path in emmyrc_updates {
        context
            .workspace_manager()
            .lock()
            .await
            .add_update_emmyrc_task(context.clone(), config_path)
            .await;
    }

    let file_ids = context
        .analysis()
        .update(|analysis| {
            for uri in &removed_uris {
                analysis.remove_file_by_uri(uri);
            }
            analysis.update_files_by_uri(watched_lua_files)
        })
        .await;
    context
        .file_diagnostic()
        .add_files_diagnostic_task(file_ids, interval)
        .await;

    Some(())
}

enum WatchedFileType {
    Lua,
    Emmyrc,
}

fn get_file_type(uri: &Uri) -> Option<WatchedFileType> {
    let path = uri_to_file_path(uri)?;
    let file_name = path.file_name()?.to_str()?;
    match file_name {
        ".emmyrc.json" | ".luarc.json" | ".emmyrc.lua" => Some(WatchedFileType::Emmyrc),
        _ => Some(WatchedFileType::Lua),
    }
}
