use crate::util;
use std::error::Error;

use log::warn;
use lsp_server::Notification;
use lsp_types::{
    CancelParams, DidChangeConfigurationParams, NumberOrString,
    notification::{
        Cancel, DidChangeConfiguration, DidChangeTextDocument, DidChangeWatchedFiles,
        DidCloseTextDocument, DidOpenTextDocument, DidRenameFiles, DidSaveTextDocument,
        Notification as LspNotification, SetTrace,
    },
};

use crate::context::ServerContext;

use super::{
    configuration::on_did_change_configuration,
    text_document::{
        on_did_change_text_document, on_did_change_watched_files, on_did_close_document,
        on_did_open_text_document, on_did_save_text_document, on_set_trace,
    },
    workspace::on_did_rename_files_handler,
};

macro_rules! dispatch_notification {
    ($notification:expr, $context:expr, {
        sync: { $($sync_notif:ty => $sync_handler:expr),* $(,)? }
        async: { $($async_notif:ty => $async_handler:expr),* $(,)? }
    }) => {
        match $notification.method.as_str() {
            Cancel::METHOD => {
                if let Ok(params) = $notification.extract::<CancelParams>(Cancel::METHOD) {
                    handle_cancel($context, params).await;
                }
            }
            $(
                <$sync_notif>::METHOD => {
                    if let Ok(params) = $notification.extract::<<$sync_notif as LspNotification>::Params>(<$sync_notif>::METHOD) {
                        let snapshot = $context.snapshot();
                        let recovery = snapshot.clone();
                        // Catch panics locally so a handler cannot kill the main loop.
                        if let Err(payload) = crate::util::catch_unwind($sync_handler(snapshot, params)).await {
                            let detail = crate::util::describe_panic(payload.as_ref());
                            log::error!("notification {} panicked: {detail}", <$sync_notif>::METHOD);
                            if let Err(error) = recovery
                                .recover_after_panic(&format!("notification {}", <$sync_notif>::METHOD))
                                .await
                            {
                                recovery.report_fatal(format!(
                                    "notification {} panicked ({detail}) and analysis recovery failed: {error}",
                                    <$sync_notif>::METHOD
                                ));
                            }
                        }
                    }
                }
            )*
            $(
                <$async_notif>::METHOD => {
                    if let Ok(params) = $notification.extract::<<$async_notif as LspNotification>::Params>(<$async_notif>::METHOD) {
                        let snapshot = $context.snapshot();
                        let recovery = snapshot.clone();
                        if let Err(payload) = crate::util::catch_unwind($async_handler(snapshot, params)).await {
                            let detail = crate::util::describe_panic(payload.as_ref());
                            log::error!("notification {} panicked: {detail}", <$async_notif>::METHOD);
                            if let Err(error) = recovery
                                .recover_after_panic(&format!("notification {}", <$async_notif>::METHOD))
                                .await
                            {
                                recovery.report_fatal(format!(
                                    "notification {} panicked ({detail}) and analysis recovery failed: {error}",
                                    <$async_notif>::METHOD
                                ));
                            }
                        }
                    }
                }
            )*
            method => {
                warn!("Unhandled notification method: {}", method);
            }
        }
    };
}

pub async fn on_notification_handler(
    notification: Notification,
    server_context: &mut ServerContext,
) -> Result<(), Box<dyn Error + Sync + Send>> {
    if notification.method == DidChangeConfiguration::METHOD {
        if let Ok(params) =
            notification.extract::<DidChangeConfigurationParams>(DidChangeConfiguration::METHOD)
        {
            let snapshot = server_context.snapshot();
            let recovery = snapshot.clone();
            tokio::spawn(async move {
                if let Err(payload) =
                    util::catch_unwind(on_did_change_configuration(snapshot, params)).await
                {
                    let detail = util::describe_panic(payload.as_ref());
                    log::error!(
                        "notification {} panicked: {detail}",
                        DidChangeConfiguration::METHOD
                    );
                    if let Err(error) = recovery
                        .recover_after_panic(&format!(
                            "notification {}",
                            DidChangeConfiguration::METHOD
                        ))
                        .await
                    {
                        recovery.report_fatal(format!(
                            "notification {} panicked ({detail}) and analysis recovery failed: {error}",
                            DidChangeConfiguration::METHOD
                        ));
                    }
                }
            });
        }
        return Ok(());
    }

    dispatch_notification!(notification, server_context, {
        sync: {}
        async: {
            DidChangeTextDocument => on_did_change_text_document,
            DidOpenTextDocument => on_did_open_text_document,
            DidSaveTextDocument => on_did_save_text_document,
            DidCloseTextDocument => on_did_close_document,
            DidChangeWatchedFiles => on_did_change_watched_files,
            SetTrace => on_set_trace,
            DidRenameFiles => on_did_rename_files_handler,
        }
    });

    Ok(())
}

async fn handle_cancel(server_context: &mut ServerContext, params: CancelParams) {
    let req_id = match params.id {
        NumberOrString::Number(i) => i.into(),
        NumberOrString::String(s) => s.into(),
    };

    server_context.cancel(req_id).await;
}
