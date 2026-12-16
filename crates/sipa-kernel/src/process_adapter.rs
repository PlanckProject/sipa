use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use sipa_plugin_sdk::{
    ClientPlugin, FormSchema, IpcEnvelope, KERNEL_API_VERSION, PluginError, PluginManifest,
    PluginRequest, PluginResponse, PluginStream, PluginUiDefinition, StreamCommand, StreamEvent,
};
use sipa_plugin_sdk::ui::{EditorState, EditorUpdate};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio_util::codec::{FramedRead, FramedWrite, LengthDelimitedCodec};
use uuid::Uuid;

use crate::error::KernelError;

struct PendingState {
    exec_waiters: HashMap<Uuid, oneshot::Sender<Result<PluginResponse, PluginError>>>,
    editor_waiters: HashMap<Uuid, oneshot::Sender<Result<EditorState, PluginError>>>,
    stream_open_waiters: HashMap<Uuid, oneshot::Sender<Result<(), PluginError>>>,
    stream_events: HashMap<Uuid, mpsc::Sender<StreamEvent>>,
}

/// Adapts an external plugin executable spawned via [`tokio::process::Command`]
/// into a [`ClientPlugin`] using length-delimited stdio IPC frames.
pub struct ProcessPluginAdapter {
    manifest: PluginManifest,
    connection_schema: FormSchema,
    ui_definition: PluginUiDefinition,
    outbound_tx: mpsc::Sender<IpcEnvelope>,
    pending: Arc<Mutex<PendingState>>,
    pid: Option<u32>,
    _child: Option<Mutex<Child>>,
}

impl ProcessPluginAdapter {
    /// Spawns an external plugin binary and completes the kernel handshake.
    pub async fn spawn(binary_path: &Path, args: &[String]) -> Result<Self, KernelError> {
        let mut command = Command::new(binary_path);
        command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command.spawn().map_err(|err| {
            KernelError::ProcessSpawn(format!("{}: {err}", binary_path.display()))
        })?;

        let stdin = child.stdin.take().ok_or_else(|| {
            KernelError::ProcessSpawn("failed to capture child stdin".to_string())
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            KernelError::ProcessSpawn("failed to capture child stdout".to_string())
        })?;

        Self::from_io(stdout, stdin, Some(child)).await
    }

    /// Connects to a plugin speaking the length-delimited IPC protocol over arbitrary
    /// async reader/writer streams (useful for both child stdio and in-memory tests).
    pub async fn from_io<R, W>(
        reader: R,
        writer: W,
        child: Option<Child>,
    ) -> Result<Self, KernelError>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let mut framed_in = FramedRead::new(reader, LengthDelimitedCodec::new());
        let mut framed_out = FramedWrite::new(writer, LengthDelimitedCodec::new());

        // Handshake
        let handshake = serde_json::to_vec(&IpcEnvelope::Handshake {
            kernel_api_version: KERNEL_API_VERSION,
        })
        .map_err(|e| PluginError::Serialization(e.to_string()))?;
        framed_out
            .send(tokio_util::bytes::Bytes::from(handshake))
            .await
            .map_err(|e| PluginError::Ipc(e.to_string()))?;

        let ack_frame = framed_in
            .next()
            .await
            .ok_or_else(|| PluginError::Ipc("plugin closed pipe before handshake ack".into()))?
            .map_err(|e| PluginError::Ipc(e.to_string()))?;

        let (manifest, connection_schema, ui_definition) =
            match serde_json::from_slice::<IpcEnvelope>(&ack_frame)
                .map_err(|e| PluginError::Serialization(e.to_string()))?
            {
                IpcEnvelope::HandshakeAck {
                    manifest,
                    connection_schema,
                    ui_definition,
                } => (manifest, connection_schema, ui_definition),
                other => {
                    return Err(KernelError::Plugin(PluginError::Ipc(format!(
                        "expected HandshakeAck, got {other:?}"
                    ))));
                }
            };

        let pending = Arc::new(Mutex::new(PendingState {
            exec_waiters: HashMap::new(),
            editor_waiters: HashMap::new(),
            stream_open_waiters: HashMap::new(),
            stream_events: HashMap::new(),
        }));

        let (outbound_tx, mut outbound_rx) = mpsc::channel::<IpcEnvelope>(64);

        // Writer task
        tokio::spawn(async move {
            while let Some(envelope) = outbound_rx.recv().await {
                let Ok(bytes) = serde_json::to_vec(&envelope) else {
                    continue;
                };
                if framed_out
                    .send(tokio_util::bytes::Bytes::from(bytes))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });

        // Reader dispatch task
        let pending_reader = Arc::clone(&pending);
        tokio::spawn(async move {
            while let Some(Ok(frame)) = framed_in.next().await {
                let Ok(envelope) = serde_json::from_slice::<IpcEnvelope>(&frame) else {
                    continue;
                };
                match envelope {
                    IpcEnvelope::EditorUpdated { request_id, result } => {
                        if let Some(tx) = pending_reader.lock().await.editor_waiters.remove(&request_id) {
                            let _ = tx.send(result);
                        }
                    }
                    IpcEnvelope::ExecuteResult { request_id, result } => {
                        let waiter = pending_reader.lock().await.exec_waiters.remove(&request_id);
                        if let Some(tx) = waiter {
                            let _ = tx.send(result);
                        }
                    }
                    IpcEnvelope::StreamOpened { session_id, result } => {
                        let waiter = pending_reader
                            .lock()
                            .await
                            .stream_open_waiters
                            .remove(&session_id);
                        if let Some(tx) = waiter {
                            let _ = tx.send(result);
                        }
                    }
                    IpcEnvelope::StreamEvent { session_id, event } => {
                        let is_closed = matches!(event, StreamEvent::Closed { .. });
                        let sender = pending_reader
                            .lock()
                            .await
                            .stream_events
                            .get(&session_id)
                            .cloned();
                        if let Some(tx) = sender {
                            let _ = tx.send(event).await;
                        }
                        if is_closed {
                            pending_reader
                                .lock()
                                .await
                                .stream_events
                                .remove(&session_id);
                        }
                    }
                    _ => {}
                }
            }
            pending_reader.lock().await.editor_waiters.clear();
        });

        let pid = child.as_ref().and_then(Child::id);

        Ok(Self {
            manifest,
            connection_schema,
            ui_definition,
            outbound_tx,
            pending,
            pid,
            _child: child.map(Mutex::new),
        })
    }
}

#[async_trait]
impl ClientPlugin for ProcessPluginAdapter {
    fn manifest(&self) -> PluginManifest {
        self.manifest.clone()
    }

    fn connection_schema(&self) -> FormSchema {
        self.connection_schema.clone()
    }

    fn ui_definition(&self) -> PluginUiDefinition {
        self.ui_definition.clone()
    }

    fn process_id(&self) -> Option<u32> {
        self.pid
    }

    async fn update_editor(&self, update: EditorUpdate) -> Result<EditorState, PluginError> {
        let request_id = Uuid::new_v4();
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.editor_waiters.insert(request_id, tx);
        let result = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            self.outbound_tx
                .send(IpcEnvelope::UpdateEditor { request_id, update })
                .await
                .map_err(|_| PluginError::Ipc("plugin IPC channel closed".into()))?;
            rx.await.map_err(|_| PluginError::Ipc("plugin closed its editor connection".into()))?
        }).await;
        self.pending.lock().await.editor_waiters.remove(&request_id);
        result.map_err(|_| PluginError::Timeout("updating plugin editor".into()))?
    }

    async fn execute(&self, request: PluginRequest) -> Result<PluginResponse, PluginError> {
        let request_id = Uuid::new_v4();
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.exec_waiters.insert(request_id, tx);

        self.outbound_tx
            .send(IpcEnvelope::Execute {
                request_id,
                request,
            })
            .await
            .map_err(|_| PluginError::Ipc("plugin IPC channel closed".into()))?;

        rx.await
            .map_err(|_| PluginError::Ipc("plugin exited before sending response".into()))?
    }

    async fn open_stream(&self, request: PluginRequest) -> Result<PluginStream, PluginError> {
        let session_id = Uuid::new_v4();
        let (open_tx, open_rx) = oneshot::channel();
        let (event_tx, event_rx) = mpsc::channel(64);
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<StreamCommand>(64);

        {
            let mut guard = self.pending.lock().await;
            guard.stream_open_waiters.insert(session_id, open_tx);
            guard.stream_events.insert(session_id, event_tx);
        }

        self.outbound_tx
            .send(IpcEnvelope::OpenStream {
                session_id,
                request,
            })
            .await
            .map_err(|_| PluginError::Ipc("plugin IPC channel closed".into()))?;

        let open_result = open_rx
            .await
            .map_err(|_| PluginError::Ipc("plugin exited before opening stream".into()))?;

        if let Err(err) = open_result {
            self.pending.lock().await.stream_events.remove(&session_id);
            return Err(err);
        }

        let outbound = self.outbound_tx.clone();
        tokio::spawn(async move {
            while let Some(command) = cmd_rx.recv().await {
                let is_close = matches!(command, StreamCommand::Close { .. });
                if outbound
                    .send(IpcEnvelope::StreamCommand {
                        session_id,
                        command,
                    })
                    .await
                    .is_err()
                {
                    break;
                }
                if is_close {
                    break;
                }
            }
        });

        Ok(PluginStream::new(cmd_tx, event_rx))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use sipa_plugin_sdk::ipc::serve_io;
    use sipa_plugin_sdk::{
        OperationKind, OperationSpec, Payload, PluginCapability, PluginCategory,
    };

    use super::*;

    struct DummyPlugin;

    #[async_trait]
    impl ClientPlugin for DummyPlugin {
        fn manifest(&self) -> PluginManifest {
            PluginManifest {
                id: "dummy".into(),
                name: "Dummy".into(),
                version: "0.1.0".into(),
                description: "In-memory IPC test plugin".into(),
                category: PluginCategory::Custom("test".into()),
                accent_color: "#4f8cff".into(),
                capabilities: vec![
                    PluginCapability::RequestResponse,
                    PluginCapability::Streaming,
                ],
                kernel_api_version: KERNEL_API_VERSION,
                operations: vec![OperationSpec {
                    id: "echo".into(),
                    label: "Echo".into(),
                    description: "Echoes text".into(),
                    kind: OperationKind::RequestResponse,
                    input_schema: FormSchema::default(),
                }],
            }
        }

        fn connection_schema(&self) -> FormSchema {
            FormSchema::default()
        }

        fn ui_definition(&self) -> PluginUiDefinition {
            PluginUiDefinition::slint(
                "dummy",
                "DummyPluginView",
                "export component DummyPluginView inherits Rectangle {}",
            )
        }

        async fn execute(&self, request: PluginRequest) -> Result<PluginResponse, PluginError> {
            Ok(PluginResponse {
                status: "OK".into(),
                ok: true,
                metadata: BTreeMap::new(),
                payload: Payload::Text(format!("ran:{}", request.operation_id)),
                elapsed_ms: 1,
                size_bytes: 8,
            })
        }

        async fn open_stream(&self, _request: PluginRequest) -> Result<PluginStream, PluginError> {
            let (cmd_tx, mut cmd_rx) = mpsc::channel(8);
            let (ev_tx, ev_rx) = mpsc::channel(8);
            tokio::spawn(async move {
                let _ = ev_tx
                    .send(StreamEvent::Connected {
                        metadata: BTreeMap::new(),
                    })
                    .await;
                while let Some(cmd) = cmd_rx.recv().await {
                    match cmd {
                        StreamCommand::Send { metadata, payload } => {
                            let _ = ev_tx
                                .send(StreamEvent::Message { metadata, payload })
                                .await;
                        }
                        StreamCommand::Close { reason } => {
                            let _ = ev_tx.send(StreamEvent::Closed { reason }).await;
                            break;
                        }
                        StreamCommand::Ping => {}
                    }
                }
            });
            Ok(PluginStream::new(cmd_tx, ev_rx))
        }
    }

    #[tokio::test]
    async fn test_ipc_handshake_execute_and_stream() {
        let (k2p_write, k2p_read) = tokio::io::duplex(4096);
        let (p2k_write, p2k_read) = tokio::io::duplex(4096);

        tokio::spawn(async move {
            let _ = serve_io(DummyPlugin, k2p_read, p2k_write).await;
        });

        let adapter = ProcessPluginAdapter::from_io(p2k_read, k2p_write, None)
            .await
            .unwrap();
        assert_eq!(adapter.manifest().id, "dummy");
        assert_eq!(adapter.ui_definition().component_name(), "DummyPluginView");

        let res = adapter.execute(PluginRequest::new("echo")).await.unwrap();
        assert!(res.ok);
        assert_eq!(res.payload, Payload::Text("ran:echo".into()));

        let mut stream = adapter
            .open_stream(PluginRequest::new("stream"))
            .await
            .unwrap();
        assert!(matches!(
            stream.rx.recv().await,
            Some(StreamEvent::Connected { .. })
        ));
        stream
            .tx
            .send(StreamCommand::Send {
                metadata: BTreeMap::new(),
                payload: Payload::Text("hello ipc".into()),
            })
            .await
            .unwrap();
        assert_eq!(
            stream.rx.recv().await,
            Some(StreamEvent::Message {
                metadata: BTreeMap::new(),
                payload: Payload::Text("hello ipc".into()),
            })
        );
        stream
            .tx
            .send(StreamCommand::Close {
                reason: Some("done".into()),
            })
            .await
            .unwrap();
        assert_eq!(
            stream.rx.recv().await,
            Some(StreamEvent::Closed {
                reason: Some("done".into()),
            })
        );
    }
}
