use lsp_types::InitializeParams;
use std::error::Error;
use tokio::sync::oneshot;

use crate::context;

use super::ExitError;
use super::connection::AsyncConnection;
use super::message_processor::ServerMessageProcessor;

/// LSP Server manages the entire server lifecycle
pub(super) struct LspServer {
    pub(super) connection: AsyncConnection,
    pub(super) server_context: context::ServerContext,
    pub(super) processor: ServerMessageProcessor,
}

impl LspServer {
    /// Create a new LSP server instance
    pub(super) fn new(
        connection: AsyncConnection,
        params: &InitializeParams,
        init_rx: oneshot::Receiver<()>,
    ) -> Self {
        let server_context =
            context::ServerContext::new(connection.connection.clone(), params.capabilities.clone());

        Self {
            connection,
            server_context,
            processor: ServerMessageProcessor::new(init_rx),
        }
    }

    /// Run the main server loop
    pub(super) async fn run(mut self) -> Result<(), Box<dyn Error + Sync + Send>> {
        // First, wait for initialization to complete while handling allowed messages
        self.wait_for_initialization().await?;
        if let Some(error) = self.server_context.fatal_error() {
            self.server_context.close().await;
            return Err(Box::new(ExitError(error)));
        }

        // Process all pending messages after initialization
        if self
            .processor
            .process_pending_messages(&mut self.connection, &mut self.server_context)
            .await?
        {
            self.server_context.close().await;
            return Ok(()); // Shutdown requested during pending message processing
        }

        let mut fatal = self.server_context.fatal_receiver();

        // Now focus on normal message processing
        loop {
            if let Some(error) = self.server_context.fatal_error() {
                log::error!("fatal error detected; stopping server loop: {error}");
                break;
            }
            tokio::select! {
                msg = self.connection.recv() => {
                    let Some(msg) = msg else { break };
                    if self
                        .processor
                        .process_message(msg, &mut self.connection, &mut self.server_context)
                        .await?
                    {
                        break; // Shutdown requested
                    }
                }
                changed = fatal.changed() => {
                    if changed.is_err() || fatal.borrow().is_some() {
                        break;
                    }
                }
            }
        }

        self.server_context.close().await;
        if let Some(error) = self.server_context.fatal_error() {
            return Err(Box::new(ExitError(error)));
        }
        Ok(())
    }

    /// Wait for initialization to complete while handling initialization-allowed messages
    async fn wait_for_initialization(&mut self) -> Result<(), Box<dyn Error + Sync + Send>> {
        loop {
            if let Some(error) = self.server_context.fatal_error() {
                return Err(Box::new(ExitError(error)));
            }
            // Check if initialization is complete
            if self.processor.check_initialization_complete()? {
                break; // Initialization completed
            }

            // Use a short timeout to check for messages during initialization
            match tokio::time::timeout(
                tokio::time::Duration::from_millis(50),
                self.connection.recv(),
            )
            .await
            {
                Ok(Some(msg)) => {
                    // Process message if allowed during initialization, otherwise queue it
                    if self.processor.can_process_during_init(&msg) {
                        self.processor
                            .handle_message(msg, &mut self.connection, &mut self.server_context)
                            .await?;
                    } else {
                        self.processor.pending_messages.push(msg);
                    }
                }
                Ok(None) => {
                    // Connection closed during initialization
                    return Ok(());
                }
                Err(_) => {
                    // Timeout - continue checking for initialization completion
                    continue;
                }
            }
        }
        Ok(())
    }
}
