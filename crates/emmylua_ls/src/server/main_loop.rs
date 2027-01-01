use lsp_types::InitializeParams;
use std::error::Error;
use tokio::sync::oneshot;

use crate::cmd_args::CmdArgs;
use crate::handlers::initialized_handler;
use crate::util;

use super::connection::AsyncConnection;
use super::lsp_server::LspServer;

pub(super) async fn main_loop(
    connection: AsyncConnection,
    params: InitializeParams,
    cmd_args: CmdArgs,
) -> Result<(), Box<dyn Error + Sync + Send>> {
    // Setup initialization completion signal
    let (init_tx, init_rx) = oneshot::channel::<()>();

    // Create and configure server instance
    let server = LspServer::new(connection, &params, init_rx);

    // Start initialization process
    let server_context_snapshot = server.server_context.snapshot();
    let recovery = server_context_snapshot.clone();
    tokio::spawn(async move {
        if let Err(payload) = util::catch_unwind(initialized_handler(
            server_context_snapshot,
            params,
            cmd_args,
        ))
        .await
        {
            let detail = util::describe_panic(payload.as_ref());
            log::error!("initialization handler panicked: {detail}");
            recovery.analysis().mark_poisoned();
            recovery.report_fatal(format!("initialization handler panicked: {detail}"));
        }
        let _ = init_tx.send(());
    });

    // Run the server
    server.run().await
}
