use std::collections::HashMap;
use std::sync::Arc;

use sipa_plugin_sdk::{PluginStream, StreamCommand, StreamEvent};
use tokio::sync::{RwLock, mpsc};
use uuid::Uuid;

use crate::error::KernelError;

/// Metadata for an active streaming session managed by the kernel.
#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub session_id: Uuid,
    pub plugin_id: String,
    pub operation_id: String,
}

struct ActiveSession {
    info: SessionInfo,
    tx: mpsc::Sender<StreamCommand>,
}

/// Tracks active streaming sessions (WebSocket, Kafka consumers, RabbitMQ subscribers, etc.)
/// so the UI can dispatch commands and cleanly close sessions.
#[derive(Default, Clone)]
pub struct SessionManager {
    sessions: Arc<RwLock<HashMap<Uuid, ActiveSession>>>,
}

impl SessionManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an opened [`PluginStream`] and returns its `session_id` alongside
    /// the event receiver for the caller/UI to consume.
    pub async fn register(
        &self,
        plugin_id: impl Into<String>,
        operation_id: impl Into<String>,
        stream: PluginStream,
    ) -> (Uuid, mpsc::Receiver<StreamEvent>) {
        let session_id = Uuid::new_v4();
        let info = SessionInfo {
            session_id,
            plugin_id: plugin_id.into(),
            operation_id: operation_id.into(),
        };
        self.sessions
            .write()
            .await
            .insert(session_id, ActiveSession { info, tx: stream.tx });
        (session_id, stream.rx)
    }

    pub async fn send_command(
        &self,
        session_id: Uuid,
        command: StreamCommand,
    ) -> Result<(), KernelError> {
        let tx = self
            .sessions
            .read()
            .await
            .get(&session_id)
            .map(|s| s.tx.clone())
            .ok_or(KernelError::SessionNotFound(session_id))?;

        tx.send(command)
            .await
            .map_err(|_| KernelError::SessionNotFound(session_id))
    }

    pub async fn close_session(
        &self,
        session_id: Uuid,
        reason: Option<String>,
    ) -> Result<(), KernelError> {
        let session = self
            .sessions
            .write()
            .await
            .remove(&session_id)
            .ok_or(KernelError::SessionNotFound(session_id))?;

        let _ = session.tx.send(StreamCommand::Close { reason }).await;
        Ok(())
    }

    pub async fn list(&self) -> Vec<SessionInfo> {
        self.sessions
            .read()
            .await
            .values()
            .map(|s| s.info.clone())
            .collect()
    }
}
