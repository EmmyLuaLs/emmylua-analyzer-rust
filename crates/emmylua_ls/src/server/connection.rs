use lsp_server::{Connection, Message, Response};
use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use super::error::ExitError;

/// Async wrapper for LSP Connection with tokio support
pub struct AsyncConnection {
    pub(crate) connection: Arc<Connection>,
    idle_polls: u8,
}

impl AsyncConnection {
    /// Create async version from sync Connection
    pub fn from_sync(connection: Connection) -> Self {
        Self {
            connection: Arc::new(connection),
            idle_polls: 0,
        }
    }

    /// Receive a message without leaving Tokio's scheduler.
    ///
    /// `lsp-server` only exposes a blocking receiver. Poll it with a short
    /// adaptive timer instead of dedicating an OS thread to the channel.
    pub async fn recv(&mut self) -> Option<Message> {
        loop {
            match self.connection.receiver.try_recv() {
                Ok(msg) => {
                    self.idle_polls = 0;
                    return Some(msg);
                }
                Err(error) if error.is_disconnected() => return None,
                Err(_) => {
                    let delay = match self.idle_polls {
                        0 => Duration::from_millis(1),
                        1 => Duration::from_millis(2),
                        _ => Duration::from_millis(5),
                    };
                    self.idle_polls = (self.idle_polls + 1).min(2);
                    tokio::time::sleep(delay).await;
                }
            }
        }
    }

    /// Send message to client
    pub fn send(&self, msg: Message) -> Result<(), Box<dyn Error + Send + Sync>> {
        self.connection
            .sender
            .send(msg)
            .map_err(|e| Box::new(e) as Box<dyn Error + Send + Sync>)
    }

    /// Handle shutdown request
    pub async fn handle_shutdown(
        &mut self,
        req: &lsp_server::Request,
    ) -> Result<bool, Box<dyn Error + Send + Sync>> {
        if req.method != "shutdown" {
            return Ok(false);
        }
        let resp = Response::new_ok(req.id.clone(), ());
        let _ = self.connection.sender.send(resp.into());
        match tokio::time::timeout(Duration::from_secs(30), self.recv()).await {
            Ok(Some(Message::Notification(n))) if n.method == "exit" => (),
            Ok(Some(msg)) => {
                return Err(Box::new(ExitError(format!(
                    "unexpected message during shutdown: {msg:?}"
                ))));
            }
            Ok(None) => {
                return Err(Box::new(ExitError(
                    "channel closed while waiting for exit notification".to_owned(),
                )));
            }
            Err(_) => {
                return Err(Box::new(ExitError(
                    "timed out waiting for exit notification".to_owned(),
                )));
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_server::Notification;

    #[tokio::test]
    async fn receives_messages_and_detects_disconnect() {
        let (server, client) = Connection::memory();
        let mut connection = AsyncConnection::from_sync(server);
        client
            .sender
            .send(Message::Notification(Notification {
                method: "test/message".to_string(),
                params: serde_json::Value::Null,
            }))
            .unwrap();
        let message = tokio::time::timeout(Duration::from_secs(1), connection.recv())
            .await
            .expect("message should arrive without a blocking pool");
        assert!(
            matches!(message, Some(Message::Notification(notification)) if notification.method == "test/message")
        );

        drop(client);
        let disconnected = tokio::time::timeout(Duration::from_secs(1), connection.recv())
            .await
            .expect("disconnect should be observed");
        assert!(disconnected.is_none());
    }
}
