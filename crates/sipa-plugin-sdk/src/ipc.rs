use std::collections::HashMap;
use std::sync::Arc;

use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Mutex, mpsc};
use tokio_util::codec::{FramedRead, FramedWrite, LengthDelimitedCodec};
use uuid::Uuid;

use crate::manifest::{KERNEL_API_VERSION, PluginManifest};
use crate::message::{PluginError, PluginRequest, PluginResponse, StreamCommand, StreamEvent};
use crate::plugin::ClientPlugin;
use crate::schema::FormSchema;
use crate::ui::{EditorState, EditorUpdate, PluginUiDefinition};

/// Length-delimited wire protocol exchanged between `sipa-kernel` and external
/// plugin processes over `tokio::process` stdio pipes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum IpcEnvelope {
    Handshake {
        kernel_api_version: u32,
    },
    HandshakeAck {
        manifest: PluginManifest,
        connection_schema: FormSchema,
        ui_definition: PluginUiDefinition,
    },
    Execute {
        request_id: Uuid,
        request: PluginRequest,
    },
    ExecuteResult {
        request_id: Uuid,
        result: Result<PluginResponse, PluginError>,
    },
    UpdateEditor {
        request_id: Uuid,
        update: EditorUpdate,
    },
    EditorUpdated {
        request_id: Uuid,
        result: Result<EditorState, PluginError>,
    },
    OpenStream {
        session_id: Uuid,
        request: PluginRequest,
    },
    StreamOpened {
        session_id: Uuid,
        result: Result<(), PluginError>,
    },
    StreamCommand {
        session_id: Uuid,
        command: StreamCommand,
    },
    StreamEvent {
        session_id: Uuid,
        event: StreamEvent,
    },
    Ping {
        request_id: Uuid,
    },
    Pong {
        request_id: Uuid,
    },
    Shutdown,
}

/// Runs a [`ClientPlugin`] over `stdin`/`stdout` using length-delimited JSON frames.
/// External plugin binaries can call this directly from `main()`.
pub async fn serve_stdio<P: ClientPlugin + 'static>(plugin: P) -> Result<(), PluginError> {
    serve_io(plugin, tokio::io::stdin(), tokio::io::stdout()).await
}

/// Runs a [`ClientPlugin`] over any async reader/writer pair (used by both stdio
/// binaries and in-memory duplex tests).
pub async fn serve_io<P, R, W>(plugin: P, reader: R, writer: W) -> Result<(), PluginError>
where
    P: ClientPlugin + 'static,
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let plugin = Arc::new(plugin);
    let mut framed_in = FramedRead::new(reader, LengthDelimitedCodec::new());
    let framed_out = Arc::new(Mutex::new(FramedWrite::new(
        writer,
        LengthDelimitedCodec::new(),
    )));
    let sessions: Arc<Mutex<HashMap<Uuid, mpsc::Sender<StreamCommand>>>> =
        Arc::new(Mutex::new(HashMap::new()));

    while let Some(frame) = framed_in.next().await {
        let bytes = frame.map_err(|e| PluginError::Ipc(e.to_string()))?;
        let envelope: IpcEnvelope =
            serde_json::from_slice(&bytes).map_err(|e| PluginError::Serialization(e.to_string()))?;

        match envelope {
            IpcEnvelope::Handshake { kernel_api_version } => {
                if kernel_api_version != KERNEL_API_VERSION {
                    return Err(PluginError::Ipc(format!(
                        "incompatible kernel API version {kernel_api_version} (expected {KERNEL_API_VERSION})"
                    )));
                }
                let ack = IpcEnvelope::HandshakeAck {
                    manifest: plugin.manifest(),
                    connection_schema: plugin.connection_schema(),
                    ui_definition: plugin.ui_definition(),
                };
                send_envelope(&framed_out, &ack).await?;
            }
            IpcEnvelope::Ping { request_id } => {
                send_envelope(&framed_out, &IpcEnvelope::Pong { request_id }).await?;
            }
            IpcEnvelope::UpdateEditor { request_id, update } => {
                let plugin = Arc::clone(&plugin);
                let out = Arc::clone(&framed_out);
                tokio::spawn(async move {
                    let result = plugin.update_editor(update).await;
                    let _ = send_envelope(&out, &IpcEnvelope::EditorUpdated { request_id, result }).await;
                });
            }
            IpcEnvelope::Execute {
                request_id,
                request,
            } => {
                let plugin = Arc::clone(&plugin);
                let out = Arc::clone(&framed_out);
                tokio::spawn(async move {
                    let result = plugin.execute(request).await;
                    let _ = send_envelope(
                        &out,
                        &IpcEnvelope::ExecuteResult { request_id, result },
                    )
                    .await;
                });
            }
            IpcEnvelope::OpenStream {
                session_id,
                request,
            } => {
                let plugin = Arc::clone(&plugin);
                let out = Arc::clone(&framed_out);
                let sessions = Arc::clone(&sessions);
                tokio::spawn(async move {
                    match plugin.open_stream(request).await {
                        Ok(mut stream) => {
                            sessions.lock().await.insert(session_id, stream.tx);
                            let _ = send_envelope(
                                &out,
                                &IpcEnvelope::StreamOpened {
                                    session_id,
                                    result: Ok(()),
                                },
                            )
                            .await;
                            while let Some(event) = stream.rx.recv().await {
                                let is_closed = matches!(event, StreamEvent::Closed { .. });
                                if send_envelope(
                                    &out,
                                    &IpcEnvelope::StreamEvent { session_id, event },
                                )
                                .await
                                .is_err()
                                {
                                    break;
                                }
                                if is_closed {
                                    break;
                                }
                            }
                            sessions.lock().await.remove(&session_id);
                        }
                        Err(err) => {
                            let _ = send_envelope(
                                &out,
                                &IpcEnvelope::StreamOpened {
                                    session_id,
                                    result: Err(err),
                                },
                            )
                            .await;
                        }
                    }
                });
            }
            IpcEnvelope::StreamCommand {
                session_id,
                command,
            } => {
                let sender = sessions.lock().await.get(&session_id).cloned();
                if let Some(tx) = sender {
                    let _ = tx.send(command).await;
                }
            }
            IpcEnvelope::Shutdown => break,
            _ => {}
        }
    }

    Ok(())
}

async fn send_envelope<W: AsyncWrite + Unpin>(
    framed_out: &Arc<Mutex<FramedWrite<W, LengthDelimitedCodec>>>,
    envelope: &IpcEnvelope,
) -> Result<(), PluginError> {
    let payload =
        serde_json::to_vec(envelope).map_err(|e| PluginError::Serialization(e.to_string()))?;
    let mut guard = framed_out.lock().await;
    guard
        .send(tokio_util::bytes::Bytes::from(payload))
        .await
        .map_err(|e| PluginError::Ipc(e.to_string()))
}
