# Writing a Sipa plugin

A Sipa plugin is an **executable that ships its own request editor**. The executable
implements `sipa_plugin_sdk::ClientPlugin`. Sipa starts it, asks for its manifest,
schemas and Slint source, embeds the editor in a tab, and routes requests back to
that process. You do not add a crate to the core workspace, register a protocol in
the app, or ship a DLL.

This guide builds **Echo**, a working plugin with two operations:

| Operation | What the user does | What the plugin does |
|---|---|---|
| `echo` | Enter a message, optionally select Uppercase, press Send | Return one text response with the channel in its metadata |
| `loopback` | Connect, send messages from the output dock, disconnect | Echo each payload over a live bidirectional session |

Both operations run locally. You can exercise the entire editor, IPC, persistence
and stream lifecycle without an account, service, or network. After that, replace
the local client with your protocol implementation. The example targets the
[SDK in this checkout](crates/sipa-plugin-sdk/src/lib.rs), **kernel API 1** and
the desktop host's **Slint 1.19** interactive editor.

**Build the example:** [How it runs](#how-a-plugin-runs) |
[Project setup](#create-the-project) | [Rust implementation](#implement-the-plugin) |
[Slint and editor state](#build-the-interactive-editor) |
[Tests](#test-the-example) | [Install and run](#install-and-run)

**Design your own:** [Manifest and fields](#manifest-and-request-reference) |
[Editor contract](#interactive-editor-reference) | [Simple editors](#simple-editors) |
[Responses and errors](#responses-and-errors) | [Real transports and streams](#real-transports-and-streams) |
[IPC](#ipc-and-process-lifecycle) | [Release checklist](#shipping-and-upgrades) |
[Troubleshooting](#troubleshooting) | [Source map](#source-map)

## How a plugin runs

```text
Desktop: sipa-app                  Kernel: sipa-kernel                 Your executable
-----------------                  -------------------                 ---------------
Start application  -------------> discover plugin.toml
                                   check API and checksum
                                   spawn process  ------------------> serve_stdio(plugin)
                                   Handshake  ----------------------> manifest()
                                                                      connection_schema()
                  <-------------- HandshakeAck  <------------------- ui_definition()

Open tab / edit    -------------> UpdateEditor  -------------------> update_editor()
Apply properties  <-------------- EditorUpdated  <------------------ request + draft + properties
Save              -------------> workspace stores PluginRequest
Send              -------------> Execute  ------------------------> execute()
Render response   <-------------- ExecuteResult  <------------------ PluginResponse or PluginError
Connect           -------------> OpenStream  ---------------------> open_stream()
Send / Disconnect -------------> StreamCommand  ------------------> session task
Render stream     <-------------- StreamEvent  <-------------------- session task
```

| Owner | Responsibilities |
|---|---|
| Plugin `src/` | Protocol types, validation, authentication, I/O, timeouts, response mapping, session cleanup |
| Plugin `ui/` | Slint layout, icons, edit callbacks, draft state, conversions between controls and `PluginRequest` |
| `sipa-plugin-sdk` | Shared Rust types, trait, serialization, stdio runner and editor helpers |
| `sipa-kernel` | Discovery, integrity check, process adapter, registry, session routing, workspace storage |
| `sipa-app` | Window, tabs, collections, history, compiling and embedding Slint, host actions and shared output dock |

There are **three different descriptions** of a plugin. They serve different purposes:

1. `Cargo.toml` builds a Rust package. Its name determines the default executable name.
2. `plugin.toml` tells the installed app which executable to launch. It lives **next to the installed binary**.
3. `PluginManifest` is returned by the running plugin. It describes the plugin and its operations to the app.

Keep the logical ID, version and API consistent across these boundaries. For Echo,
the package is `sipa-plugin-echo`, the Rust library is `sipa_plugin_echo`, the
plugin ID is `example.echo`, and the exported Slint component is `EchoView`.
These names are related by your code, not by automatic name conversion in Sipa.

### Choose an editor

| Approach | Best for | What you provide |
|---|---|---|
| Interactive Slint **(used below)** | Protocol-specific controls, dynamic layouts, lists, validation, stream actions | Slint source, `InteractiveEditor`, `update_editor`, all request toolbar controls |
| Simple Slint | A small custom editor whose state fits in the request | Slint source with `request-json` and `request-changed(string)`; the host adds its toolbar |
| SDK-generated simple Slint | Getting a schema-driven prototype running quickly | Explicitly call `sipa_plugin_sdk::editor::form_editor` in `ui_definition()` |

**A schema alone never creates a host editor.** All three choices return a
`PluginUiDefinition`. The generated form is plugin-supplied source, not a fallback
the host uses when an interactive component fails. See [Simple editors](#simple-editors)
if you want that path instead.

## Create the project

Use a current stable Rust toolchain supporting edition 2024, Cargo, and the native
linker for your platform. The sample needs no separate Slint SDK, `build.rs`,
Slint compiler executable, or running server. The app interprets the source at
runtime. Protocol libraries may have their own native build requirements.

Start in the directory that **contains** `core` and `plugins`. The commands below
use PowerShell. Keep the plugin in its own checkout alongside the other plugins.

```powershell
Set-Location .\plugins
cargo new --edition 2024 --lib --vcs none sipa-plugin-echo
Set-Location .\sipa-plugin-echo
New-Item -ItemType Directory -Force -Path .\ui\icons, .\tests | Out-Null
```

Use this layout. Replace the generated `Cargo.toml` and `src/lib.rs`; create the
remaining files under the plugin directory. Each file section below is complete.

```text
sipa/
  core/
    Cargo.toml
    crates/sipa-plugin-sdk/
  plugins/
    sipa-plugin-echo/
      Cargo.toml
      Cargo.lock             generated by Cargo
      src/
        lib.rs               module boundary and public plugin type
        main.rs              stdio entry point
        input.rs             typed decoding, defaults and validation
        client.rs            local operation and session implementation
        plugin.rs            SDK adapter, schema and manifest
      ui/
        mod.rs               editor package and event reducer
        echo_view.slint      embeddable component
        icons/echo.svg       bundled text asset
      tests/
        contract.rs          behavior and executable tests
```

### `Cargo.toml`

```toml
[package]
name = "sipa-plugin-echo"
version = "0.1.0"
edition = "2024"

[dependencies]
sipa-plugin-sdk = { path = "../../core/crates/sipa-plugin-sdk" }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
tokio = { version = "1", features = ["full"] }
```

The relative dependency is resolved from this manifest, not the shell's current
directory. It points to the SDK **crate**, not the workspace root. If you move
the checkout, adjust this one path. Keep the SDK revision compatible with the
host you distribute against. Neither `sipa-app` nor `sipa-kernel` belongs in
the plugin's dependencies. The SDK re-exports `async_trait`.

## Implement the plugin

### `src/lib.rs`

```rust
mod client;
mod input;
mod plugin;

#[path = "../ui/mod.rs"]
pub mod ui;

pub use plugin::EchoPlugin;
```

This makes the plugin usable from integration tests without starting a process.
The `#[path]` attribute keeps the Rust editor logic beside its Slint and SVG
files, while exposing it as `crate::ui`.

### `src/main.rs`

```rust
use sipa_plugin_echo::EchoPlugin;
use sipa_plugin_sdk::{PluginError, serve_stdio};

#[tokio::main]
async fn main() -> Result<(), PluginError> {
    serve_stdio(EchoPlugin).await
}
```

`EchoPlugin` is a unit struct. A real plugin can pass `MyPlugin::new()` instead.
Construction should be fast and independent of a remote server. Sipa must be
able to discover and display your editor even when the server is down.

**Never write banners, progress messages or logs to stdout.** The SDK owns stdin
and stdout. Use stderr for diagnostics and configure logging libraries accordingly.
Running the executable in a terminal and seeing it wait silently for input is normal.

### `src/input.rs`

The editor must accept incomplete text while the user types. The client must
reject an invalid request before it performs work. Split **decoding** (shape
and defaults) from **validation** (whether the operation may run). Both paths
use the same functions.

```rust
use serde::{Deserialize, Serialize};
use sipa_plugin_sdk::{FieldValue, PluginError, PluginRequest, ValueMap};

pub(crate) const ECHO: &str = "echo";
pub(crate) const LOOPBACK: &str = "loopback";
pub(crate) const DEFAULT_CHANNEL: &str = "local";

#[derive(Serialize, Deserialize)]
pub(crate) struct Input {
    pub channel: String,
    pub message: String,
    pub uppercase: bool,
}

fn text(fields: &ValueMap, key: &str, default: &str) -> Result<String, PluginError> {
    match fields.get(key) {
        None => Ok(default.to_owned()),
        Some(FieldValue::Text(value)) => Ok(value.clone()),
        Some(_) => Err(PluginError::InvalidInput(format!("{key} must be text"))),
    }
}

impl Input {
    pub fn read(request: &PluginRequest) -> Result<Self, PluginError> {
        let mut input = Self {
            channel: text(&request.connection, "channel", DEFAULT_CHANNEL)?,
            message: String::new(),
            uppercase: false,
        };
        match request.operation_id.as_str() {
            ECHO => {
                input.message = text(&request.params, "message", "")?;
                input.uppercase = match request.params.get("uppercase") {
                    None => false,
                    Some(FieldValue::Boolean(value)) => *value,
                    Some(_) => {
                        return Err(PluginError::InvalidInput("uppercase must be boolean".into()));
                    }
                };
            }
            LOOPBACK => {}
            _ => return Err(PluginError::UnsupportedOperation(request.operation_id.clone())),
        }
        Ok(input)
    }

    pub fn validate(&self, operation: &str) -> Result<(), PluginError> {
        if self.channel.trim().is_empty()
            || self.channel.len() > 64
            || self.channel.contains(['\r', '\n'])
        {
            return Err(PluginError::InvalidInput(
                "Enter a single-line channel of 1 to 64 bytes.".into(),
            ));
        }
        if operation == ECHO && (self.message.trim().is_empty() || self.message.len() > 4096) {
            return Err(PluginError::InvalidInput(
                "Enter a message of 1 to 4096 bytes.".into(),
            ));
        }
        Ok(())
    }

    pub fn write(&self, request: &mut PluginRequest) {
        request.connection.insert("channel".into(), FieldValue::Text(self.channel.clone()));
        if request.operation_id == ECHO {
            request.params.insert("message".into(), FieldValue::Text(self.message.clone()));
            request.params.insert("uppercase".into(), FieldValue::Boolean(self.uppercase));
        } else {
            request.params.remove("message");
            request.params.remove("uppercase");
        }
    }
}
```

`channel` is a shared connection setting. The other two fields belong to `echo`.
Switching to `loopback` removes them from the **request**, not from the open
tab's **draft**. Switching back restores the unfinished message. Saving while in
loopback mode does not persist those inactive fields. `write` only changes keys
this plugin owns; it does not discard unrelated keys on every keystroke.

### `src/client.rs`

The local client has no knowledge of Slint. The stream has two bounded channels:
the caller sends commands to the worker and receives events from it. The worker
owns the other two ends. It stops if its consumer disappears and emits one
terminal `Closed` event on normal shutdown.

```rust
use sipa_plugin_sdk::{Payload, PluginStream, StreamCommand, StreamEvent};
use tokio::sync::mpsc;

pub(crate) fn echo(message: String, uppercase: bool) -> String {
    if uppercase { message.to_uppercase() } else { message }
}

pub(crate) fn loopback(channel: String) -> PluginStream {
    let (tx, mut commands) = mpsc::channel::<StreamCommand>(16);
    let (events, rx) = mpsc::channel::<StreamEvent>(16);

    tokio::spawn(async move {
        let connected = StreamEvent::Connected {
            metadata: [("channel".into(), channel)].into(),
        };
        if events.send(connected).await.is_err() {
            return;
        }

        let reason = loop {
            let command = tokio::select! {
                command = commands.recv() => command,
                _ = events.closed() => return,
            };
            let event = match command {
                Some(StreamCommand::Send { metadata, payload }) => {
                    StreamEvent::Message { metadata, payload }
                }
                Some(StreamCommand::Ping) => StreamEvent::Message {
                    metadata: Default::default(),
                    payload: Payload::Text("pong".into()),
                },
                Some(StreamCommand::Close { reason }) => break reason,
                None => break None,
            };
            if events.send(event).await.is_err() {
                return;
            }
        };
        let _ = events.send(StreamEvent::Closed { reason }).await;
    });

    PluginStream::new(tx, rx)
}
```

The final send can fail if the receiver has already gone away; there is no more
work to do in that case. The example's `"pong"` is an application-level choice,
not an extra SDK event type. With a real protocol, map `Ping` to its heartbeat
mechanism where supported.

### `src/plugin.rs`

The manifest declares **both** operations. `OperationKind`, not the button label
or capability list, selects `execute` versus `open_stream`. Reject the wrong
operation at each entry point even if the current host normally routes it correctly.

```rust
use std::time::Instant;

use sipa_plugin_sdk::ui::{EditorState, EditorUpdate};
use sipa_plugin_sdk::{
    ClientPlugin, FieldSpec, FieldType, FieldValue, FormSchema, KERNEL_API_VERSION,
    OperationKind, OperationSpec, Payload, PluginCapability, PluginCategory,
    PluginError, PluginManifest, PluginRequest, PluginResponse, PluginStream,
    PluginUiDefinition, async_trait,
};

use crate::input::{DEFAULT_CHANNEL, ECHO, Input, LOOPBACK};
use crate::{client, ui};

pub(crate) const ID: &str = "example.echo";
pub struct EchoPlugin;

#[async_trait]
impl ClientPlugin for EchoPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            id: ID.into(),
            name: "Echo".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            description: "Local text and streaming echo".into(),
            category: PluginCategory::Custom("Echo".into()),
            accent_color: "#0d9488".into(),
            capabilities: vec![
                PluginCapability::RequestResponse,
                PluginCapability::Streaming,
                PluginCapability::BidirectionalStream,
            ],
            kernel_api_version: KERNEL_API_VERSION,
            operations: vec![
                OperationSpec {
                    id: ECHO.into(),
                    label: "Echo".into(),
                    description: "Return one message".into(),
                    kind: OperationKind::RequestResponse,
                    input_schema: FormSchema::new(vec![
                        FieldSpec::new("message", "Message", FieldType::Text)
                            .required()
                            .with_placeholder("Hello"),
                        FieldSpec::new("uppercase", "Uppercase", FieldType::Boolean)
                            .with_default(FieldValue::Boolean(false)),
                    ]),
                },
                OperationSpec {
                    id: LOOPBACK.into(),
                    label: "Loopback".into(),
                    description: "Echo messages until disconnected".into(),
                    kind: OperationKind::Stream,
                    input_schema: FormSchema::default(),
                },
            ],
        }
    }

    fn connection_schema(&self) -> FormSchema {
        FormSchema::new(vec![
            FieldSpec::new("channel", "Channel", FieldType::Text)
                .required()
                .with_default(FieldValue::Text(DEFAULT_CHANNEL.into()))
                .with_help("Shown in the response details for both operations."),
        ])
    }

    fn ui_definition(&self) -> PluginUiDefinition {
        ui::definition()
    }

    async fn update_editor(&self, update: EditorUpdate) -> Result<EditorState, PluginError> {
        ui::update_editor(update)
    }

    async fn execute(&self, request: PluginRequest) -> Result<PluginResponse, PluginError> {
        if request.operation_id != ECHO {
            return Err(PluginError::UnsupportedOperation(request.operation_id));
        }
        let input = Input::read(&request)?;
        input.validate(ECHO)?;
        let started = Instant::now();
        let output = client::echo(input.message, input.uppercase);
        Ok(PluginResponse {
            status: "OK".into(),
            ok: true,
            metadata: [("channel".into(), input.channel)].into(),
            elapsed_ms: started.elapsed().as_millis() as u64,
            size_bytes: output.len(),
            payload: Payload::Text(output),
        })
    }

    async fn open_stream(&self, request: PluginRequest) -> Result<PluginStream, PluginError> {
        if request.operation_id != LOOPBACK {
            return Err(PluginError::UnsupportedOperation(request.operation_id));
        }
        let input = Input::read(&request)?;
        input.validate(LOOPBACK)?;
        Ok(client::loopback(input.channel))
    }
}
```

For a unary-only plugin, remove the stream operation, streaming capabilities,
stream controls and `open_stream` implementation. The trait's default rejects
streaming. For a stream-only plugin, `execute` is still required; return
`Err(PluginError::UnsupportedOperation(request.operation_id))`. Do not invent a
dummy unary operation to satisfy the trait.

## Build the interactive editor

Think of `update_editor` as a function from **previous request + optional draft +
optional event** to **next request + next draft + visible properties**. Do not
store a single current request in the plugin object. Multiple tabs share the same
process, and a tab can be unmounted and mounted again.

### `ui/mod.rs`

```rust
use serde_json::{Value, json};
use sipa_plugin_sdk::ui::{EditorState, EditorUpdate, InteractiveEditor};
use sipa_plugin_sdk::{PluginError, PluginUiDefinition};

use crate::input::{ECHO, Input, LOOPBACK};
use crate::plugin::ID;

const INLINE_LIMIT: usize = 4096;

pub fn definition() -> PluginUiDefinition {
    PluginUiDefinition::slint(ID, "EchoView", include_str!("echo_view.slint"))
        .with_interactive_editor(InteractiveEditor {
            assets: [("icons/echo.svg".into(), include_str!("icons/echo.svg").into())].into(),
            display_order: 20,
            details_label: "Details".into(),
            count_details: true,
            dump_note: "Reconstructed status, channel metadata and payload".into(),
        })
}

pub fn update_editor(update: EditorUpdate) -> Result<EditorState, PluginError> {
    let initial = Input::read(&update.request)?;
    let mut draft = update.resolve(|_| initial)?;
    let mut request = update.request;

    if let Some(event) = update.event {
        match (event.name.as_str(), event.args.as_slice()) {
            ("mode-changed", [Value::Bool(stream)]) => {
                request.operation_id = if *stream { LOOPBACK } else { ECHO }.into();
            }
            ("channel-edited", [Value::String(value)]) => draft.channel.clone_from(value),
            ("message-edited", [Value::String(value)]) => draft.message.clone_from(value),
            ("uppercase-edited", [Value::Bool(value)]) => draft.uppercase = *value,
            _ => return Err(PluginError::InvalidInput(format!("Bad editor event: {}", event.name))),
        }
    }

    if draft.channel.chars().count() > INLINE_LIMIT || draft.message.chars().count() > INLINE_LIMIT {
        return Err(PluginError::InvalidInput("Input too large for the Echo editor".into()));
    }
    let problem = match draft.validate(&request.operation_id) {
        Ok(()) => String::new(),
        Err(PluginError::InvalidInput(message)) => message,
        Err(error) => return Err(error),
    };
    draft.write(&mut request);
    let properties = json!({
        "streaming": request.operation_id == LOOPBACK,
        "inline-limit": INLINE_LIMIT,
        "channel": draft.channel,
        "message": draft.message,
        "uppercase": draft.uppercase,
        "problem": problem,
    });
    EditorState::new(request, draft, properties)
}
```

`resolve` deserializes the previous draft when present. Otherwise it calls the
initializer with the request. Here `Input::read` checks the typed request first,
so malformed saved values are not silently changed to defaults. The draft is small
enough to carry all three fields. For a large editor, store only information that
cannot be recovered from the request; see [IPC size limits](#ipc-size-limits).

**An empty message is an ordinary edit, not a broken editor.** Return a valid
state with `problem` and let the user keep typing. Return `Err` for a malformed
event, unknown operation or unreadable draft. Returning an error on every partial
input leaves the host with the last accepted request.

### `ui/icons/echo.svg`

```svg
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24">
  <path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"
        d="M4 10v4 M8 6v12 M12 3v18 M16 6v12 M20 10v4"/>
</svg>
```

### `ui/echo_view.slint`

Export an embeddable `Rectangle`, **not** a `Window`. The component name must
match `"EchoView"` in `definition()`. The title and actions stay visible while
the operation-specific body scrolls. Standard controls provide keyboard input and
focus behavior without a custom mouse-only toolbar.

```slint
import { Button, CheckBox, ComboBox, LineEdit, ScrollView } from "std-widgets.slint";

export component EchoView inherits Rectangle {
    in property <color> theme-surface;
    in property <color> theme-text;
    in property <color> theme-text-muted;
    in property <color> plugin-accent;
    in-out property <string> request-name;
    in property <bool> is-loading;
    in property <bool> is-connected;

    in property <bool> streaming;
    in property <int> inline-limit;
    in property <string> channel;
    in property <string> message;
    in property <bool> uppercase;
    in property <string> problem;
    private property <bool> rejected;
    private property <bool> can-run: !root.is-loading && !root.rejected && root.problem == "";
    private property <bool> locked: root.is-loading || root.is-connected;

    callback request-name-changed(string);
    callback save-clicked();
    callback send-clicked();
    callback connect-clicked();
    callback disconnect-clicked();
    callback mode-changed(bool);
    callback channel-edited(string);
    callback message-edited(string);
    callback uppercase-edited(bool);

    function accept-edit(value: string) -> bool {
        let separated = value.replace-all("", "\u{9}");
        root.rejected = separated.character-count > 2 * root.inline-limit + 1;
        return !root.rejected;
    }

    background: root.theme-surface;
    VerticalLayout {
        width: root.width;
        height: root.height;
        padding: root.width < 600px ? 8px : 12px;
        spacing: 8px;

        HorizontalLayout {
            spacing: 8px;
            cross-axis-alignment: center;
            Image {
                width: 20px;
                height: 20px;
                source: @image-url("icons/echo.svg");
                colorize: root.plugin-accent;
            }
            LineEdit {
                horizontal-stretch: 1;
                min-width: 0px;
                accessible-label: "Request name";
                text <=> root.request-name;
                edited(value) => { root.request-name-changed(value); }
            }
            Button {
                text: "Save";
                enabled: !root.rejected;
                clicked => { root.save-clicked(); }
            }
        }

        HorizontalLayout {
            spacing: 8px;
            ComboBox {
                accessible-label: "Operation";
                model: ["Echo", "Loopback"];
                current-index: root.streaming ? 1 : 0;
                enabled: !root.locked;
                selected(_) => {
                    root.rejected = false;
                    root.mode-changed(self.current-index == 1);
                }
            }
            LineEdit {
                horizontal-stretch: 1;
                min-width: 0px;
                accessible-label: "Channel";
                placeholder-text: "Channel";
                enabled: !root.locked;
                text: root.channel;
                edited(value) => {
                    if root.accept-edit(value) { root.channel-edited(value); }
                    else { self.text = root.channel; }
                }
            }
            if root.is-connected: Button {
                text: "Disconnect";
                enabled: !root.is-loading;
                clicked => { root.disconnect-clicked(); }
            }
            Button {
                text: root.is-loading ? "Working..." : root.is-connected ? "Reconnect"
                    : root.streaming ? "Connect" : "Send";
                enabled: root.can-run;
                clicked => {
                    if root.streaming {
                        root.connect-clicked();
                    } else {
                        root.send-clicked();
                    }
                }
            }
        }

        ScrollView {
            vertical-stretch: 1;
            content-width: self.visible-width;
            VerticalLayout {
                alignment: start;
                spacing: 6px;
                if !root.streaming: LineEdit {
                    accessible-label: "Message";
                    placeholder-text: "Enter a message";
                    enabled: !root.is-loading;
                    text: root.message;
                    edited(value) => {
                        if root.accept-edit(value) { root.message-edited(value); }
                        else { self.text = root.message; }
                    }
                    accepted(_) => { if root.can-run { root.send-clicked(); } }
                }
                if !root.streaming: CheckBox {
                    text: "Uppercase reply";
                    checked: root.uppercase;
                    enabled: !root.is-loading;
                    toggled => { root.uppercase-edited(self.checked); }
                }
                if root.streaming: Text {
                    text: root.is-connected ? "Send a message in the output dock."
                        : "Connect to start a local loopback session.";
                    color: root.theme-text;
                    wrap: word-wrap;
                }
                if root.rejected || root.problem != "": Text {
                    text: root.rejected ? "Edit too large. Previous value kept; enter shorter text."
                        : root.problem;
                    color: root.theme-text-muted;
                    wrap: word-wrap;
                }
            }
        }
    }
}
```

The two protocol inputs use one-way bindings to the last accepted strings.
`accept-edit` rejects a huge paste **before** sending an IPC event, restores the
previous value, and blocks Send and Save until an accepted text edit or a mode change.
Slint counts grapheme clusters; inserting a tab at each Unicode scalar boundary
gives `2 * scalar_count + 1` separate characters, including for combining marks.
This matches Rust's `chars().count()` guard for restored input. The inline cap is
not protocol validation: Rust still checks the tighter channel limit and the
actual UTF-8 byte counts. See the Kafka editor for a large-value alternative
that keeps the original body available without inline editing.

### Follow one edit end to end

1. A new tab starts at the manifest's **first** operation: `PluginRequest::new("echo")`. Both maps are empty. On mount, `event` and `draft` are `None`.
2. The editor displays the default channel `local`, shows a message hint and disables Send. It has not called the protocol client.
3. Typing `Hello` emits `message-edited("Hello")`. The host sends the previous request, the draft and that event to `update_editor`.
4. The plugin updates the draft, writes the active fields to the request, clears `problem`, and returns properties. The host applies the properties and accepts the new request for the active tab.
5. Selecting Uppercase emits `uppercase-edited(true)`. The tab now holds the following request:

```json
{
  "operation_id": "echo",
  "connection": { "channel": { "Text": "local" } },
  "params": {
    "message": { "Text": "Hello" },
    "uppercase": { "Boolean": true }
  }
}
```

6. `send-clicked()` is a **host action**. It does not go through the event reducer. The host looks up `echo`, calls `execute` with the tab's request, and displays `HELLO`, `OK`, 5 bytes, and `channel: local`.
7. `save-clicked()` saves the tab title, plugin ID and request in the workspace. Reopening the saved request starts with no draft. `Input::read` restores the visible fields.

**Important first-send rule:** mounting seeds the editor instance, not the tab's
stored request or draft. Only a successful non-host edit updates both on the tab.
Switching tabs before that can discard a mount-only draft. A user can also send
or save without editing anything. Never rely on a schema default, Slint
initializer, or first `EditorState` to have populated the request. Decode
missing fields correctly in `execute` and `open_stream` too.

## Test the example

### `tests/contract.rs`

These tests exercise editing, switching operations, reopening a saved request,
invalid input, stream shutdown and a real subprocess handshake. They use only
the dependencies already listed.

```rust
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use sipa_plugin_echo::EchoPlugin;
use sipa_plugin_sdk::ui::{EditorEvent, EditorState, EditorUpdate};
use sipa_plugin_sdk::{
    ClientPlugin, IpcEnvelope, KERNEL_API_VERSION, Payload, PluginError, PluginRequest,
    StreamCommand, StreamEvent,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::timeout;

async fn mount(request: PluginRequest) -> EditorState {
    EchoPlugin.update_editor(EditorUpdate { request, draft: None, event: None }).await.unwrap()
}

async fn edit(state: EditorState, name: &str, arg: Value) -> EditorState {
    EchoPlugin.update_editor(EditorUpdate {
        request: state.request,
        draft: Some(state.draft),
        event: Some(EditorEvent { name: name.into(), args: vec![arg] }),
    }).await.unwrap()
}

#[tokio::test]
async fn edits_survive_mode_switch_and_reopen() {
    let state = mount(PluginRequest::new("echo")).await;
    let state = edit(state, "message-edited", json!("Hello")).await;
    let state = edit(state, "uppercase-edited", json!(true)).await;
    let state = edit(state, "mode-changed", json!(true)).await;
    assert_eq!(state.request.operation_id, "loopback");
    assert!(!state.request.params.contains_key("message"));
    let state = edit(state, "mode-changed", json!(false)).await;
    let reopened = mount(state.request).await;
    assert_eq!(reopened.properties["message"], "Hello");
    let reply = EchoPlugin.execute(reopened.request).await.unwrap();
    assert_eq!(reply.payload, Payload::Text("HELLO".into()));
    assert_eq!(reply.size_bytes, 5);
}

#[tokio::test]
async fn empty_text_is_editable_but_not_executable() {
    let state = mount(PluginRequest::new("echo")).await;
    let state = edit(state, "message-edited", json!(" ")).await;
    assert_ne!(state.properties["problem"], "");
    assert!(matches!(
        EchoPlugin.execute(state.request).await,
        Err(PluginError::InvalidInput(_))
    ));
}

#[tokio::test]
async fn loopback_preserves_json_and_closes() {
    timeout(Duration::from_secs(3), async {
        let mut stream = EchoPlugin.open_stream(PluginRequest::new("loopback")).await.unwrap();
        let Some(StreamEvent::Connected { metadata }) = stream.rx.recv().await else {
            panic!("missing Connected");
        };
        assert_eq!(metadata["channel"], "local");
        let payload = Payload::Json(json!({"n": 7}));
        stream.tx.send(StreamCommand::Send {
            metadata: Default::default(),
            payload: payload.clone(),
        }).await.unwrap();
        assert_eq!(stream.rx.recv().await, Some(StreamEvent::Message {
            metadata: Default::default(),
            payload,
        }));
        let reason = Some("done".to_owned());
        stream.tx.send(StreamCommand::Close { reason: reason.clone() }).await.unwrap();
        assert_eq!(stream.rx.recv().await, Some(StreamEvent::Closed { reason }));
        assert!(stream.rx.recv().await.is_none());
    }).await.expect("loopback timed out");
}

#[tokio::test]
async fn binary_returns_its_editor_over_stdio() {
    timeout(Duration::from_secs(10), async {
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_sipa-plugin-echo"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        let hello = serde_json::to_vec(&IpcEnvelope::Handshake {
            kernel_api_version: KERNEL_API_VERSION,
        }).unwrap();
        input.write_u32(hello.len() as u32).await.unwrap();
        input.write_all(&hello).await.unwrap();
        input.flush().await.unwrap();
        let len = output.read_u32().await.unwrap() as usize;
        assert!((1..=8 * 1024 * 1024).contains(&len));
        let mut bytes = vec![0; len];
        output.read_exact(&mut bytes).await.unwrap();
        let IpcEnvelope::HandshakeAck { manifest, ui_definition, .. } =
            serde_json::from_slice(&bytes).unwrap() else {
                panic!("expected HandshakeAck");
            };
        assert_eq!(manifest.id, "example.echo");
        assert_eq!(manifest.id, ui_definition.plugin_id);
        assert_eq!(ui_definition.component_name(), "EchoView");
        assert!(ui_definition.interactive_editor.unwrap().assets.contains_key("icons/echo.svg"));
        drop(input);
        assert!(child.wait().await.unwrap().success());
    }).await.expect("plugin handshake or shutdown timed out");
}
```

### Run from the plugin directory

```powershell
cargo fmt
cargo test
cargo clippy --locked --all-targets -- -D warnings
cargo build --release --locked
```

The first `cargo test` creates `Cargo.lock`. Keep the lockfile for this executable
so release builds resolve the same dependencies. For subsequent runs use
`cargo test --locked` and `cargo fmt --check`. Run Cargo **from the plugin
checkout**: plugin-local `.cargo/config.toml` settings can be missed if you run
from a different directory with just `--manifest-path`.

### Test the Slint source separately

`include_str!` checks that the file exists, not that Slint can compile it. The
subprocess test checks delivery, not rendering. For a compiler test, optionally
add this section to `Cargo.toml`, regenerate the lockfile with `cargo test`, and
keep these dependencies out of the runtime path:

```toml
[dev-dependencies]
slint-interpreter = { version = "=1.19.1", features = ["internal"] }
tempfile = "3"
```

Optional `tests/editor.rs`:

```rust
use sipa_plugin_echo::EchoPlugin;
use sipa_plugin_sdk::ClientPlugin;
use slint_interpreter::Compiler;

#[tokio::test]
async fn packaged_view_compiles_without_the_source_tree() {
    let definition = EchoPlugin.ui_definition();
    let editor = definition.interactive_editor.as_ref().unwrap();
    let dir = tempfile::tempdir().unwrap();
    for (name, contents) in &editor.assets {
        let relative = std::path::Path::new(name);
        assert!(!name.is_empty() && relative.components().all(|part| {
            matches!(part, std::path::Component::Normal(_))
        }));
        let path = dir.path().join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }
    let mut compiler = Compiler::default();
    compiler.set_edition((1, 19));
    let result = compiler.build_from_source(
        definition.slint_source().to_owned(),
        dir.path().join("editor.slint"),
    ).await;
    assert!(
        result.component(definition.component_name()).is_some(),
        "{:?}", result.diagnostics().collect::<Vec<_>>()
    );
}
```

Use the interpreter version and edition used by the target app. Compiling in a
fresh directory catches dependencies on files that happen to exist in the
checkout. This does not check a clicked callback or a property name supplied by
Rust. Test those in the app as well. For a headless rendering and pointer-input
test pattern, see [the app's visual test](crates/sipa-app/src/visual_tests.rs).

## Install and run

Close Sipa before replacing a loaded plugin. Windows can lock a running executable;
on any OS an already running process will keep its old code and handshake data.
The desktop app discovers plugins at startup. It does not watch your build output.

### Package layout

```text
~/.sipa/plugins/
  example.echo/
    0.1.0/
      plugin.toml
      sipa-plugin-echo.exe      Windows
```

On Linux and macOS the binary is normally `sipa-plugin-echo` without `.exe` and
must have execute permission. Ship the binary for the correct OS and CPU. The
Slint source and SVG in this example are already inside it.

The host resolves `.sipa` under `USERPROFILE`, then `HOME` if `USERPROFILE` is
absent, then the current directory if neither is set. Changing the workspace
storage preference does not move the plugin directory.

`plugin.toml` has this shape. The digest below is a placeholder; the scripts
generate the actual file from the installed bytes.

```toml
id = "example.echo"
version = "0.1.0"
binary = "sipa-plugin-echo.exe"
args = []
kernel_api_version = 1
sha256 = "<64 hexadecimal characters from the final executable>"
```

| Key | Meaning |
|---|---|
| `id` | Stable logical plugin ID; match `PluginManifest.id`, `PluginUiDefinition.plugin_id` and the directory name |
| `version` | String matching the release and version directory; use the Cargo package version |
| `binary` | File name relative to the directory containing `plugin.toml`; not a shell command |
| `args` | Optional array of separate process arguments, default `[]`; do not put secrets here |
| `kernel_api_version` | Integer matching the host and `KERNEL_API_VERSION`, not the plugin's package version |
| `sha256` | Optional in the loader, strongly recommended; SHA-256 of the final executable, not a zip, directory, or source file |

**Keep one installed version per ID.** The manager scans every matching
`<id>/<version>/plugin.toml`. It does not choose the highest semantic version.
Two executables advertising the same runtime ID cause a duplicate registration.
Move old releases outside the scanned tree before upgrading. A malformed manifest
or a failed load can stop other plugins from loading in the same startup pass.

### Install with PowerShell 7

Run in `sipa-plugin-echo` after the release build. This script targets a native
build, reads Cargo's target directory, and replaces only this example's files
at the current version. For a cross-build, select the target triple's release
directory and the target platform's executable name explicitly.

```powershell
$ErrorActionPreference = 'Stop'
$id = 'example.echo'
$metadata = cargo metadata --locked --no-deps --format-version 1
if ($LASTEXITCODE -ne 0) { throw 'Could not read Cargo metadata' }
$project = $metadata | ConvertFrom-Json
$package = $project.packages | Where-Object name -eq 'sipa-plugin-echo'
if (-not $package) { throw 'Run this from the Echo checkout' }
$version = $package.version
$binary = if ($IsWindows) { 'sipa-plugin-echo.exe' } else { 'sipa-plugin-echo' }
$source = Join-Path $project.target_directory 'release' $binary
if (-not (Test-Path -LiteralPath $source -PathType Leaf)) { throw "Missing $source" }

$userHome = if ($env:USERPROFILE) { $env:USERPROFILE } else { $env:HOME }
if (-not $userHome) { throw 'No user home directory' }
$base = Join-Path $userHome '.sipa' 'plugins' $id
if (Test-Path -LiteralPath $base) {
    $other = Get-ChildItem -LiteralPath $base -Directory | Where-Object {
        $_.Name -ne $version -and (Test-Path -LiteralPath (Join-Path $_.FullName 'plugin.toml'))
    }
    if ($other) { throw "Move older releases outside $base before installing" }
}
$dest = Join-Path $base $version
New-Item -ItemType Directory -Force -Path $dest | Out-Null
$installed = Join-Path $dest $binary
Copy-Item -LiteralPath $source -Destination $installed -Force
$hash = (Get-FileHash -LiteralPath $installed -Algorithm SHA256).Hash.ToLowerInvariant()
if ($hash -ne (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash) {
    throw 'The installed executable does not match the release build'
}
@"
id = "$id"
version = "$version"
binary = "$binary"
args = []
kernel_api_version = 1
sha256 = "$hash"
"@ | Set-Content -LiteralPath (Join-Path $dest 'plugin.toml') -Encoding utf8NoBOM
Get-ChildItem -LiteralPath $dest
```

### Install with a POSIX shell

For the sample version and Cargo's default native target directory, after checking
there is no other installed version:

```sh
set -eu
dest="${USERPROFILE:-$HOME}/.sipa/plugins/example.echo/0.1.0"
binary=sipa-plugin-echo
mkdir -p "$dest"
install -m 755 "target/release/$binary" "$dest/$binary"
if command -v sha256sum >/dev/null 2>&1; then
    digest=$(sha256sum "$dest/$binary")
else
    digest=$(shasum -a 256 "$dest/$binary")
fi
printf '%s\n' \
    'id = "example.echo"' \
    'version = "0.1.0"' \
    "binary = \"$binary\"" \
    'kernel_api_version = 1' \
    "sha256 = \"${digest%% *}\"" > "$dest/plugin.toml"
```

### Launch and check the result

Start the installed desktop app or, from the example checkout, run the host:

```powershell
Push-Location ..\..\core
try { cargo run --locked -p sipa-app } finally { Pop-Location }
```

| Action | Expected result |
|---|---|
| Open an Echo tab in a multi-plugin workspace | An Echo editor appears with `local` and a message hint; no editor error |
| Check Uppercase, type `Hello` in Message and press Enter there | `OK`, body `HELLO`, size `5 B`, and `channel: local` under Details |
| Paste 5,000 letters into Message, then type a shorter value | The rejected paste leaves the previous value visible and blocks submission; a valid edit clears the warning |
| Change the channel, rename the request, Save, close and reopen | Title, channel, message and checkbox survive without a draft |
| Switch to Loopback, then back before saving | The previous message is still editable |
| Connect in Loopback, send `{"n":7}` in the dock | A connected session, a sent entry and a received JSON entry |
| Disconnect, then connect again | The old session stops and the new session can exchange messages |
| Open a second Echo tab and change its message | The first tab keeps its own draft |
| Resize the window, open the sidebar, change themes | Controls remain reachable, text readable, focus visible and the body scrollable |

For each iteration: change the plugin, run its tests, build the release, close
the host, reinstall **both** the executable and checksum, and restart the host.
An edit to an `include_str!` file also requires a new binary. No core rebuild is
needed for a plugin-only change when using an existing compatible app.

## Manifest and request reference

### `ClientPlugin` entry points

| Method | Called for | Authoring rule |
|---|---|---|
| `manifest()` | Handshake and identification | Return stable metadata and at least one usable operation. Keep it deterministic and local. |
| `connection_schema()` | Shared settings | Return `FormSchema::default()` when there are no shared fields. |
| `ui_definition()` | Handshake | Always return the editor package. Do not read paths relative to the host's working directory. |
| `update_editor(update)` | Interactive mount and edits | Required for an interactive editor. The default returns `UnsupportedOperation`. |
| `execute(request)` | Unary work | Required even for stream-only plugins. Check the ID, decode and validate, then perform work. |
| `open_stream(request)` | Start a session | Override for each supported `Stream` operation. Return a channel pair, not a completed transcript. |
| `process_id()` | Host profiling and diagnostics | Leave the default for an ordinary external plugin. The process adapter knows the child PID. |

`ClientPlugin: Send + Sync`. The stdio runner shares the instance through an
`Arc` and can execute several calls concurrently. A thread-safe connection pool
or immutable client configuration can live on the plugin. User input, credentials
for one request, and one stream's socket do not belong in a global current-tab
variable. Keep locks short; do not hold a blocking lock over network I/O.

### Identity, capabilities and operations

- Use a unique, stable, filesystem-safe plugin ID such as `example.echo`. A workspace references it independently of the plugin's version. Changing the ID creates a different plugin from the workspace's point of view.
- `name` and `description` are user-facing. `accent_color` is the plugin's brand color, for example `#0d9488`. It is distinct from the host's current action accent.
- Categories map to short badges: `Http` -> `HTTP`, `WebSocket` -> `WS`, `Rpc` -> `RPC`, `Messaging` -> `MSG`, `Database` -> `DB`, `Ai` -> `AI`. `Custom(String)` is uppercased. Keep it short.
- Declare `RequestResponse`, `Streaming`, `PubSub`, `BidirectionalStream` and/or `SchemaDiscovery` only when implemented. Capabilities describe the plugin; they do not generate a schema-discovery method, a stream, or a control.
- Each `OperationSpec` has a stable `id`, user-facing `label` and `description`, `kind`, and `input_schema`. IDs must be unique within the plugin. Put the safest, most useful initial operation first.
- A dropdown label is not an operation ID. Convert the selected value explicitly. If the editor returns an unknown operation, the app rejects that request. An old saved ID removed from the manifest cannot be dispatched normally.
- Do not use a long-running `execute` as a stream. If the user needs incremental events or a live sender, declare `OperationKind::Stream` and implement `open_stream`.

### What crosses the boundary

`PluginRequest` contains exactly `operation_id: String`, `connection: ValueMap`
and `params: ValueMap`. The host routes by plugin ID separately. A `ValueMap`
is a `BTreeMap<String, FieldValue>`. Connection and operation keys are separate
namespaces. Use one representation consistently in the manifest, editor, parser,
tests and saved requests.

| `FieldType` hint | Usual `FieldValue` | Notes |
|---|---|---|
| `Text` | `Text(String)` | Preserve meaningful whitespace. Trim only where the protocol permits. |
| `Secret` | `Text(String)` | Mask in the widget. This does not encrypt or redact the value. |
| `Number` | `Number(f64)` | Keep partial or exact large integer input as text when necessary. Validate units, finiteness, integerness and range before conversion. |
| `Boolean` | `Boolean(bool)` | Do not send `"false"` as text when the parser expects a Boolean. |
| `Select { options }` | `Text(String)` | `SelectOption::new(value, label)` separates the stable value from its display label. |
| `KeyValueList` | `KeyValues(Vec<(String, String)>)` | Preserves insertion order and repeated keys. Do not turn repeatable headers into a map. |
| `CodeEditor { format }` | `Text(String)` or `Json(Value)` | Keep incomplete input editable as text. Parse at execution or on an explicit validation action. |
| `FilePath` | `Text(String)` | A path is not file content. Validate it and open it only when needed. |

`FieldValue::Null`, `Bytes(Vec<u8>)` and `Json(serde_json::Value)` are also
available. A missing key, `Null`, an empty string, an empty binary payload and
zero can have different protocol meanings. For example, a tombstone should not
be converted into an empty record. Document those distinctions per operation.

`FieldSpec::new(key, label, field_type)` starts optional. Chain `.required()`,
`.with_default(...)`, `.with_placeholder(...)` and `.with_help(...)` as needed.
`CodeFormat` supports `PlainText`, `Json`, `Xml`, `Yaml`, `Toml`, `GraphQl` and
`Sql`. These are hints, not parsers or automatic validation. A placeholder is
not a value.

Useful accessors on `FieldValue`:

| Accessor | Accepts |
|---|---|
| `as_str()` | `Text` only |
| `as_bool()` | `Boolean` only |
| `as_key_values()` | `KeyValues` as an ordered slice |
| `as_json()` | `Json` only; does not parse `Text` |
| `as_bytes()` | `Bytes` or the UTF-8 bytes of `Text`; does not decode Base64 |
| `as_u64()` | Nonnegative `Number` via a Rust cast, or parseable decimal `Text` |

`as_u64()` is not a strict integer validator. A fractional number can be truncated,
and `f64` cannot represent every large integer exactly. For offsets, sequence
numbers and IDs that need exactness, store decimal text and parse directly into
the protocol's integer type. Reject negative timeouts, unsupported enum values
and out-of-range ports explicitly instead of silently choosing another value.

The SDK uses Serde's externally tagged enum representation. `Text("x")` is
`{"Text":"x"}`, not `"x"`; a pair list is
`{"KeyValues":[["x-tag","a"],["x-tag","b"]]}`. `Null` is the enum string
`"Null"`, not JSON `null`. Prefer SDK serialization over hand-written JSON.

## Interactive editor reference

### Three kinds of state

| State | Lifetime | Put here | Do not put here |
|---|---|---|---|
| `EditorState.request` | Tab, execution, saved request and history | Stable operation ID, shared settings, active protocol inputs | Raw widget indices, open menus, a process handle |
| `EditorState.draft` | Mounted editor; after an accepted edit, the open tab across remounts | Incomplete rows, inactive operation fields, original text, editable state not yet in the request | A required execution value that cannot be restored from the saved request |
| `EditorState.properties` | Current Slint instance | Display values, row models, flags, validation text | The only copy of an edit; host-owned control values |

The request name, loading state, connected state, theme and active session are
host-owned. A purely visual selection can stay in a Slint `private property`;
if it should survive a remount, put it in the draft and return it as a property.
Changing a draft can mark the tab dirty even if the request itself did not change.
Saving persists the request, **not** that draft.

`EditorUpdate` has `request: PluginRequest`, `draft: Option<serde_json::Value>`
and `event: Option<EditorEvent>`. Treat `event: None` as initialization or a
remount, not an instruction to reset the tab. With a draft, `update.resolve`
deserializes it and reports `PluginError::Serialization` on a shape mismatch.
`EditorState::new(request, serializable_draft, json!({...}))` serializes the draft
and expects a JSON **object** for the properties map.

The app applies properties and ignores callbacks during its own synchronization.
On a normal editor event it serializes the returned request and draft, verifies
the active tab and operation, and updates that tab. Do not call the network,
start a subprocess, or scan a large filesystem from this path. The UI waits
synchronously and the external adapter imposes a **two-second editor timeout**.
Aim for a small fraction of that per keystroke.

### Host action callbacks

These exact top-level callback names are reserved in interactive mode. Declare
the ones you need in the exported component. The host handles them directly;
they are not sent to `update_editor`.

| Slint declaration | Host action |
|---|---|
| `callback request-name-changed(string);` | Change the tab/request title and mark it dirty |
| `callback save-clicked();` | Save the current tab's request to its workspace |
| `callback send-clicked();` | Execute the active operation |
| `callback connect-clicked();` | Same execute action; the manifest must identify the operation as `Stream` |
| `callback disconnect-clicked();` | Close the active stream for this tab |

The host does not draw a second toolbar for interactive editors. If you omit
Save or Disconnect, the corresponding control will be missing from your editor.
Emit edits as they happen (`edited`, `toggled`, `selected`), not only on blur:
pressing Enter or clicking Send must not dispatch the previous value.

All other exported callbacks become `EditorEvent { name, args }`. A callback
on a nested component must be forwarded to the exported root. Use callbacks
with no return value; the interactive bridge returns `Void`. Pass strings,
numbers and bools. Other argument types become JSON `null`. Pass an index and
the new string for a row edit, not the entire Slint model.

### Host-provided properties

Declare these on the top-level component with `in` or `in-out` as appropriate.
The host sets matching properties; you do not have to declare unused ones.
Do not write them from your editor property map.

| Name | Slint type | Purpose |
|---|---|---|
| `request-name` | `string` | Editable tab name; use `in-out` for a two-way `LineEdit` binding |
| `is-loading` | `bool` | Unary work or stream opening in progress; disable duplicate execution |
| `is-connected` | `bool` | The tab has an active session; show Disconnect and optionally Reconnect |
| `theme-surface`, `theme-surface-alt`, `theme-card` | `color` | Main background, secondary panels and raised controls |
| `theme-border` | `color` | Separators and outlines |
| `theme-text`, `theme-text-muted` | `color` | Primary and supporting text |
| `theme-accent`, `theme-accent-bg` | `color` | Primary actions and selected-state background |
| `plugin-accent` | `color` | Plugin-specific brand accent from the manifest |

The host injects a global named `SipaEditorTheme` to synchronize standard
widgets. Do not define another global with that name. Dark and Midnight use the
dark widget scheme; Light, Woods and Bubblegum use the light scheme. Prefer the
resolved palette over hard-coded background and text colors.

`PluginUiDefinition::with_theme_override` accepts `PluginThemeOverride` with
optional `surface`, `surface_alt`, `border`, `text`, `text_muted` and `accent`
hex strings (`#RRGGBB` or `#RRGGBBAA`). Unset entries inherit the current
theme. This does not globally change the shell, override `plugin-accent`, or
provide a separate override for `card` or `accent_bg`.

### Mapping properties to Slint

| Rust JSON property | Slint destination | Example |
|---|---|---|
| String | `string` | `"server-uri": "https://example.test"` |
| Boolean | `bool` | `"verify-tls": true` |
| Number | Numeric property, such as `int` | `"operation-index": 1` |
| Object | Struct with matching field names and types | `"selection": {"key":"a","value":"b"}` |
| Top-level array | Model such as `[string]` or `[Pair]` | `"headers": [{"key":"x","value":"1"}]` |

Use the exported Slint property names, including hyphens, in `json!`. Do not
assume a snake_case request key maps itself to a Slint name. Missing properties
can be skipped silently; a failed assignment can produce a host warning. Return
`""`, `false`, `0` or `[]` deliberately when clearing a value. Omission can
leave the previous property on screen. JSON `null` and nested arrays are not a
general-purpose optional or nested model mechanism in this bridge.

For scalar helpers, `event.text(n)` returns an empty string for a missing or
non-string argument, `event.checked()` reads the first bool or `false`, and
`event.index()` reads the first nonnegative number or `usize::MAX` if missing,
negative or of the wrong type. Check bounds before indexing. When missing and
empty are not equivalent, match the `args` slice explicitly as Echo does.

### Repeated key/value rows

Suppose a connector needs ordered headers with duplicate names. Keep a
`Vec<(String, String)>` in its draft. Use a typed Slint model rather than
rebuilding widgets or joining everything into a string.

```slint
export struct Pair { key: string, value: string }

export component PairEditor inherits Rectangle {
    in property <[Pair]> headers;
    callback add-header();
    callback update-header-key(int, string);
    callback update-header-value(int, string);
    callback remove-header(int);

    VerticalLayout {
        Button { text: "Add header"; clicked => { root.add-header(); } }
        for row[index] in root.headers: HorizontalLayout {
            LineEdit {
                text: row.key;
                edited(value) => { root.update-header-key(index, value); }
            }
            LineEdit {
                text: row.value;
                edited(value) => { root.update-header-value(index, value); }
            }
            Button { text: "Remove"; clicked => { root.remove-header(index); } }
        }
    }
}
```

This fragment assumes the same `Button` and `LineEdit` imports as Echo. If
`PairEditor` is a child of your main editor, expose and forward its callbacks
on the main component. In the Rust reducer, after resolving a draft with a
`headers` field, handle only the intended names:

```rust
match event.name.as_str() {
    "add-header" | "update-header-key" | "update-header-value" | "remove-header" => {
        event.edit_pairs(&mut draft.headers);
    }
    _ => return Err(PluginError::InvalidInput("Unknown header edit".into())),
}
let properties = serde_json::json!({
    "headers": sipa_plugin_sdk::ui::editor_rows(&draft.headers),
});
```

`edit_pairs` recognizes `add-...`, `remove-...`, `...-key` and `...-value`.
An update takes `(index, text)`; remove takes `(index)`. New rows start as two
empty strings. `editor_rows` converts tuples into `{key, value}` objects. Keep
unfinished rows in the draft so an empty row does not vanish while being edited.
Decide explicitly which rows belong in `FieldValue::KeyValues` and validate
half-complete rows before sending. Do not drop valid empty values or collapse
duplicate names. The bridge updates existing row models in place to preserve
focus. Keep row order stable.

### Assets and presentation settings

`PluginUiDefinition::slint(plugin_id, component_name, slint_source)` carries the
entry source directly. `.with_interactive_editor(...)` adds:

| Field | Type | Effect |
|---|---|---|
| `assets` | `BTreeMap<String, String>` | Relative file names and their UTF-8 contents, not absolute paths |
| `display_order` | `u8` | Lower values first. Ties sort by manifest name then ID. Simple editors sort as `255`. |
| `details_label` | `String` | Name of the metadata tab in the response dock, e.g. `Headers` |
| `count_details` | `bool` | Append the number of displayed field rows to that label |
| `dump_note` | `String` | Explain what the Raw Response view actually represents |

The host creates a temporary directory, writes the asset map under it, and
compiles the main source as `editor.slint` there. The directory is scoped to the
editor, not durable storage. Bundle imported `.slint` files, SVGs, and their
transitive dependencies. For example, `import { MyButton } from "controls.slint";`
requires a `"controls.slint"` entry with `include_str!("controls.slint")`.
`std-widgets.slint` is provided by Slint.

Use normal, relative names such as `icons/send.svg`. Avoid empty paths, absolute
paths, drive prefixes, `.` or `..` components, and backslash-only conventions.
Match case exactly for case-sensitive systems. `include_str!` paths are relative
to the Rust source file; Slint asset URLs are relative to the Slint file
referencing them. This bundle is text, not a binary resource archive. Never
embed credentials, private keys or user data as assets.

### Make the editor feel native

Use the HTTP plugin's `ui/http_view.slint` as a layout reference, not as a
runtime dependency. A useful starting order is:

1. **Identity:** a compact plugin mark, an editable request name and Save. Let an unusually long title shrink or elide instead of pushing actions out of view.
2. **Primary action:** operation or method, the stretchable target field, then Send or Connect. Use a short loading label, guard Enter and clicks with the same predicate, and keep Disconnect reachable while connected.
3. **Details:** show only relevant parameters. Group advanced settings, authentication, headers and body in secondary panels or tabs. Put meaningful empty states and Add actions next to lists.
4. **Result:** leave the response, metadata, raw view and live message sender to the shared output dock. Do not open another window or duplicate the dock in the plugin.

Use consistent spacing, `min-width: 0px` on shrinking inputs, responsive padding,
and a scrollable lower region. Test with the sidebar open and the output dock
expanded, not just on a large blank window. Preserve focus when updating row
models. Give icon-only actions accessible labels and keyboard focus, not just a
`TouchArea`. Show why a field is locked when another setting controls it.
Do not communicate validation, connection state or selection through color alone.

## Simple editors

### Generate a form in the plugin

For a quick, schema-based version, replace the interactive `ui_definition` with:

```rust
fn ui_definition(&self) -> PluginUiDefinition {
    sipa_plugin_sdk::editor::form_editor(
        self.manifest(),
        self.connection_schema(),
        "EchoForm",
    )
}
```

This returns a complete simple Slint definition. Omit the interactive
`update_editor` implementation if you no longer need it. The generator creates
an operation selector for multiple operations, shared connection fields and the
active operation's inputs. It uses standard controls, including a password input
for secrets, multiline text for code and `name: value` lines for pairs. It is not
a protocol-aware validator, file browser or syntax-aware parser. Switching
operations changes the ID; do not assume irrelevant parameters are removed.

If converting Echo, change the handshake test to expect `EchoForm` and
`ui_definition.interactive_editor.is_none()`. Skip the interactive asset setup
in the compiler test; compile the generated source with `Compiler::default()`.
Replace reducer tests with checks that editing emits a complete, deserializable
`PluginRequest` via `request-changed`. Keep the execution and stream tests.

### Supply your own simple Slint source

Return `PluginUiDefinition::slint(ID, "SimpleEcho", include_str!("simple.slint"))`
from a Rust file beside `simple.slint`, **without** `.with_interactive_editor`.
Here is a minimal message field for a single `echo` operation:

```slint
import { LineEdit } from "std-widgets.slint";

export component SimpleEcho inherits Rectangle {
    in-out property <string> request-json;
    callback request-changed(string);
    pure callback request-value(string, string, string, string) -> string;
    callback with-request-value(string, string, string, string, string) -> string;

    LineEdit {
        placeholder-text: "Message";
        text: root.request-value(root.request-json, "params", "message", "");
        edited(value) => {
            root.request-json = root.with-request-value(
                root.request-json, "params", "message", "text", value
            );
            root.request-changed(root.request-json);
        }
    }
}
```

The first two members are required. The host initializes `request-json` with a
serialized `PluginRequest`. Emit the **entire updated request**, not a patch or
just the changed string. Preserve `operation_id`, both maps and unrelated fields.
In simple mode, the host provides the title, Save, Send/Reconnect and Disconnect
controls. The interactive property and event bridge is not installed.

The two optional helper callbacks avoid parsing JSON in Slint:

- `request-value(json, scope, key, fallback)` reads `"connection"`, `"params"` or `"operation"` as text. Use an empty key for the operation. It formats numbers and booleans, renders pairs as lines, serializes JSON and Base64-encodes bytes for display.
- `with-request-value(json, scope, key, kind, text)` returns the new JSON. `"boolean"` uses `"true"` for true. `"number"` stores a finite number when parseable and otherwise keeps editable text. `"pairs"` splits nonempty lines at the first colon. Other kinds store `Text`. Scope `"operation"` sets the ID from `text`.

These helpers do not round-trip arbitrary binary or structured values as their
original types. Use an interactive editor when preserving those types, complex
drafts, separate assets or conditional behavior matters.

## Responses and errors

### Return a useful `PluginResponse`

| Field | What the host needs |
|---|---|
| `status: String` | Short result such as `200 OK`, `Published` or `Not Found` |
| `ok: bool` | Whether this was a successful protocol result; independent of whether Rust returned `Ok` |
| `metadata: BTreeMap<String, String>` | Inspectable fields such as negotiated protocol, headers, partition or record count |
| `payload: Payload` | `Empty`, `Text(String)`, `Json(Value)` or `Binary(Vec<u8>)` |
| `elapsed_ms: u64` | Measured elapsed time in milliseconds; `Instant` is appropriate |
| `size_bytes: usize` | Byte count for the result, not character count, widget size or IPC envelope length |

If the peer returns a valid error response with useful headers and body, return
`Ok(PluginResponse { ok: false, ... })` so the user can inspect it. If you cannot
construct a protocol response, return `Err(PluginError::...)`. In the latter
case the app displays the error rather than a body with fabricated success data.

Prefer `Payload::Json(value)` for structured JSON, not `Text(value.to_string())`
or a string embedded inside another JSON value. Use `Binary` for arbitrary
bytes; lossy UTF-8 conversion destroys information. Document whether size means
original, decoded or reserialized bytes. Use the same convention across operations.

### Response presentation metadata

The current [response viewer](crates/sipa-app/src/response_view.rs) strips
`header.` and `metadata.` from displayed field names, hides keys beginning with
`sipa.presentation.`, and splits newline-separated values into repeated rows.
For fields whose protocol forbids literal line feeds, use
`sipa_plugin_sdk::message::append_metadata(&mut fields, key, value)` to preserve
repeated values under one map key. Do not use it to join arbitrary multiline data.

| Optional key | Meaning in the current app |
|---|---|
| `sipa.presentation.status-line` | Unary status line for reconstructed raw bytes; otherwise `response.status` |
| `sipa.presentation.fields-base64` | Standard Base64 of the original field block; otherwise reconstructed `name: value` lines |
| `sipa.presentation.body-base64` | Standard Base64 of body bytes for the unary viewer; otherwise bytes derived from the payload |
| `sipa.presentation.content-type` | MIME hint for formatting. Unary fallback keys are `content-type`, then `header.content-type`. |
| `sipa.presentation.raw-text` | On a stream `Message`, preserves the original text when the payload is also represented as parsed JSON |

These keys are viewer conventions, not additional required SDK fields. Avoid
duplicating a large body just to fill them. Raw Response may be a reconstruction
of status, fields and decoded payload, not a byte-for-byte network capture.
Describe that distinction accurately in `dump_note`. Hidden presentation fields
are **not** a safe place for secrets.

### Pick the right error

| `PluginError` variant | Use it for |
|---|---|
| `InvalidInput` | Missing or wrong-typed field, malformed user JSON, invalid combination or out-of-range value |
| `UnsupportedOperation` | Unknown operation ID or a stream operation passed to `execute` |
| `ConnectionFailed` | Failure to establish a protocol connection or complete its handshake |
| `ExecutionFailed` | Operation failed after connection and there is no normal result to present |
| `Timeout` | An explicit connect, request, read or shutdown deadline expired |
| `StreamClosed` | A caller attempted work on an unavailable session |
| `Serialization` | An internal data structure could not be encoded or decoded |
| `Ipc` | Failure of the Sipa process channel, not an arbitrary remote network error |
| `Internal` | A plugin invariant failed and a more specific category does not fit |

Include the stage, field or operation and a corrective action where possible.
`"timeout_ms must be an integer between 1 and 60000"` is better than `"bad input"`.
Avoid raw authorization headers, credential-bearing URLs, request bodies and
unfiltered third-party error dumps in messages. The host can log errors and
store them as history.

## Real transports and streams

### Replace the local client

Keep the editor and manifest independent of a specific networking library:

1. Decode shared connection options and operation-specific parameters into Rust types. Model mutually exclusive choices, such as anonymous versus authenticated connections, as enums.
2. Validate the selected transport, required fields, limits and incompatible settings before I/O. Decide what absence means separately from an explicitly empty value.
3. Build the client in `execute` or `open_stream`, or borrow a compatible pooled client. Isolate different endpoints, trust settings and identities. Do not share one tab's authenticated session with another by accident.
4. Apply deadlines and size limits. Convert client errors into the most precise `PluginError`. Preserve a normal negative protocol response rather than throwing it away.
5. Convert results into SDK payloads and metadata. Release resources on success, failure and cancellation. Retry only where the protocol and operation make that safe.

For a client whose async `send` returns `Result<Reply, ClientError>`, the two
failure layers of a deadline look like this **inside your async adapter**:

```rust
let reply = tokio::time::timeout(
    std::time::Duration::from_millis(timeout_ms),
    client.send(input),
)
.await
.map_err(|_| PluginError::Timeout(format!("send exceeded {timeout_ms} ms")))?
.map_err(|error| PluginError::ExecutionFailed(error.to_string()))?;
```

Here `client`, `input` and the validated `timeout_ms` come from your connector.
Use a sanitized client error in production. A timeout drops the awaited future;
it does not prove the remote operation did not happen or that work delegated to
a separate task stopped. Give connection setup, reads and shutdown appropriate
budgets. Do not block the Tokio executor with synchronous network calls.

Test plaintext and TLS **separately**. A dependency feature enabling HTTP
transport may not enable HTTPS. Verify the actual release dependency features,
trusted certificate path and failure for an untrusted certificate. Do not fix
TLS by globally disabling certificate validation. If an encoder owns framing
such as a multipart boundary, let it generate the corresponding header.

### Stream lifecycle

| Stage | Plugin responsibility |
|---|---|
| Open | Validate the operation, establish the connection or subscription with a deadline, return `Err` if setup fails. The app treats a successful open as connected. |
| Ready | Send `StreamEvent::Connected { metadata }` before messages so the dock can show connection details. |
| Inbound | Send `StreamEvent::Message { metadata, payload }` for each frame or record. Preserve binary data and original message boundaries. |
| Outbound | Handle `StreamCommand::Send { metadata, payload }`. Clearly report unsupported sends on receive-only subscriptions. |
| Heartbeat | Map `StreamCommand::Ping` to the protocol's heartbeat or report unsupported behavior. This is separate from IPC `Ping`/`Pong`. |
| Recoverable fault | Send `StreamEvent::Error { message }` and continue only if the session is actually usable. |
| Terminal fault | Report the error, release the resource, then emit `StreamEvent::Closed { reason }`. An `Error` alone does not mark the tab closed. |
| Disconnect or EOF | Handle `StreamCommand::Close`, remote close and dropped channels. Cancel reader/writer tasks and emit one final `Closed` when a receiver remains. |

With a real socket, wait for commands and incoming data concurrently. Use
`tokio::select!` with cancellation-safe operations or split reader and writer
tasks with coordinated shutdown. Have one owner decide when the session is
terminal. Avoid a worker waiting forever on an idle network read after the user
disconnects. Avoid unbounded queues on a high-volume consumer; decide how to
pause reads or report overload rather than silently losing records.

The app registers successful streams with `SessionManager`. Reconnecting a tab
closes its preceding session. The dock's sender skips empty text, parses valid
JSON into `Payload::Json`, otherwise sends `Payload::Text`, and supplies an empty
metadata map. The SDK also supports binary payloads; do not assume the current
text sender creates them. A sent entry means the host queued the command, not
that the remote peer acknowledged delivery. Surface protocol acknowledgements
as events when they matter.

## IPC and process lifecycle

Rust plugins should use `serve_stdio`, not hand-roll the protocol. The kernel
starts the executable with piped stdin/stdout, inherits stderr, and retains the
child handle. An external plugin is a normal native process, **not a security
sandbox**. Only install trusted binaries. Use absolute paths or packaged assets
instead of assuming the working directory is the installation directory.

The SDK and process adapter use `tokio_util::codec::LengthDelimitedCodec::new()`.
Each message is a four-byte unsigned **big-endian** length followed by exactly
that many bytes of UTF-8 Serde JSON. The length excludes the prefix. It is not
newline-delimited JSON. A read may return fewer bytes than requested. The SDK
handles framing and concurrent writes.

| Kernel to plugin | Plugin to kernel | Correlation |
|---|---|---|
| `Handshake { kernel_api_version }` | `HandshakeAck { manifest, connection_schema, ui_definition }` | First exchange |
| `UpdateEditor { request_id, update }` | `EditorUpdated { request_id, result }` | Request UUID |
| `Execute { request_id, request }` | `ExecuteResult { request_id, result }` | Request UUID |
| `OpenStream { session_id, request }` | `StreamOpened { session_id, result }` | Session UUID |
| `StreamCommand { session_id, command }` | `StreamEvent { session_id, event }` | Session UUID; zero or more independent events |
| `Ping { request_id }` | `Pong { request_id }` | Request UUID |
| `Shutdown` or input EOF | Runner exits | No response required |

The plugin receives `{"Handshake":{"kernel_api_version":1}}` inside the first
frame. Incompatible API versions fail the handshake. The adapter caches the
returned definitions. Different calls can complete out of order; use the SDK's
IDs, not message position. In Rust, `sipa_plugin_sdk::ipc::serve_io` accepts
other async readers and writers for in-memory tests.

### IPC size limits

The current codec default is **8 MiB per encoded frame**, not per visible
message. This applies in both directions, including the handshake, editor
updates, responses and stream events. Exceeding it can look like a timeout or
broken connection rather than a friendly size error.

- Size the serialized envelope, not `String::chars().count()`. JSON escaping, byte arrays, Base64, the event argument and the surrounding envelope all cost space.
- A body can appear in the request, draft and properties simultaneously. The next edit can send the old request, old draft and a new full string back again.
- Keep large values in one canonical place. Show a bounded preview or an explicit large-value state. Preserve the original during unrelated edits; provide an intentional replace or clear action. Never silently send the preview instead of the original.
- For bulk inputs, consider a validated file reference or a protocol-level streaming design. Set limits before allocating an unbounded response. Do not split one `IpcEnvelope` across several independent frames.
- Check the worst case with `serde_json::to_vec(&envelope)?.len()` in a test that can propagate Serde errors. Include escaped strings and a near-limit saved request. The Kafka editor is an example of budgeting space for a large record.

## Shipping and upgrades

### Persistence and sensitive data

The workspace stores a `SavedRequest` with its title, plugin ID and typed
request. Collections can accept multiple plugins or be locked to one plugin ID.
New saves target the host's default collection; an existing saved request is
updated by its saved reference. Test a matching single-plugin collection and a
multi-plugin collection. A mismatch is a workspace issue, not an IPC failure.

Workspace files are JSON under `~/.sipa/workspaces` by default. History can
contain the request and response text even if the user never clicked Save.
Treat workspace files, exports, diagnostic logs and captured responses as
potentially sensitive. Password masking is only a display choice. Prefer a
non-secret credential **reference** resolved at execution, when your protocol
allows it. Do not resolve a secret into the editor state, echo it into metadata,
or log it. Do not ship real credentials in examples, fixtures or `plugin.toml`.

### Compatibility rules

- Keep IDs and key meanings stable. Adding an optional field with a documented default is usually easier to support than renaming a required field.
- When changing representation, read the old form deliberately and write the new form on edit. Test a saved request from the previous release, including first Send before an edit.
- Keep old operation IDs dispatchable during a migration or provide an explicit migration before removing them. Renaming just the label is safer.
- Application version, plugin package version and kernel API version are distinct. Do not increment `KERNEL_API_VERSION` in a plugin to match a package release. Rebuild against a compatible SDK if the protocol changes.
- Keep the package and runtime manifest aligned yourself. Discovery reads the disk metadata, while registration uses the runtime manifest. A successful launch is not proof every ID and version string agrees.

### Release checklist

- [ ] Test parsing, missing fields, invalid enum values, malformed input and response mapping without the UI.
- [ ] Exercise initial mount, incomplete edits, every operation switch, Save/reopen, history replay and two independent tabs.
- [ ] Check the packaged Slint source and assets, theme changes, keyboard shortcuts, focus, long values and narrow layouts.
- [ ] Test the executable handshake and representative requests through framed IPC, not only direct trait calls.
- [ ] For network clients, use disposable local fixtures for success, refusal, handshake failure, timeout, peer close, TLS and large payloads. Test authentication only with dedicated test settings.
- [ ] For streams, test `Connected`, inbound/outbound payloads, normal and error closure, reconnect, dropped receivers and slow consumers. Check that no worker or child process is left behind.
- [ ] Build from the plugin checkout with the lockfile for each supported target. Test the actual release artifact on a machine without the source tree.
- [ ] Package required runtime libraries if any. Finish signing or otherwise modifying the executable **before** computing its hash. Verify the installed hash and launch on that target.
- [ ] Publish a trusted release checksum or signature with the package. A local hash detects a mismatch; a binary and manifest from the same untrusted source do not prove publisher identity.
- [ ] Keep a known-good release outside the discovery tree. To roll back, close Sipa, replace the installed package with that release, verify its manifest and restart.

## Troubleshooting

| Symptom | Check first |
|---|---|
| Plugin absent | Check **+ New → Get More Plugins** and the startup status. Verify the home directory, two directory levels, `plugin.toml` syntax, API integer, binary path and execute permission. |
| Unexpected plugin version | Sipa tries installed versions from newest to oldest until one starts. Check the package and runtime manifest versions and read the startup log for failed handshakes. |
| Checksum mismatch | Hash the installed executable after all copying and signing. Update its matching manifest, not one in another checkout. |
| Process starts and waits in a terminal | Expected: it needs a binary-framed handshake. Use the subprocess test, not a line of JSON piped from `echo`. |
| Closed pipe, invalid frame, or no handshake | Check for stdout logging, missing runtime libraries, startup panics, a mismatched SDK or an oversized asset bundle. |
| Editor is blank or reports a Slint error | Check `export component`, exact component name, host Slint edition, asset keys and transitive imports. Compile the packaged source in a clean directory. |
| Host demands `request-json` on an interactive view | `.with_interactive_editor(...)` is missing or the installed executable is stale. |
| Editor reports `unsupported operation: interactive editor` | The package selects interactive mode but the trait's `update_editor` method was not overridden. |
| Save, Send or Disconnect missing | Interactive mode owns its toolbar. Declare the exact reserved callbacks and connect visible controls to them. |
| A field changes visually but Send uses the old value | Trace `edited` -> exported callback -> event args -> draft -> `request` map -> parser. A property binding alone does not update the tab request. |
| Field never updates, or a table loses rows | Check the JSON key, Slint type, array-of-struct shape, row index and `editor_rows` conversion. Preserve unfinished rows in the draft. |
| First Send fails until a field is edited | New tabs start with empty maps. Apply the same defaults in the runtime decoder as in the editor. |
| Editing freezes or times out | Remove I/O from `update_editor`; measure serialized state size and time. The adapter waits up to two seconds for an editor update. |
| Save succeeds but data disappears on reopen | Verify the value was written to `PluginRequest`, not only `draft`, a Slint private property or a display-only model. |
| Save fails in one workspace | Check the destination collection's plugin ID restriction and whether the saved reference still exists. |
| Wrong execution path or unknown operation | Compare the editor ID, `OperationSpec.id`, `kind`, and the guards in `execute` and `open_stream`. Labels are not IDs. |
| Stream stays connected after an error | `Error` is not terminal. Send `Closed`, stop the worker and release the transport. |
| Plain HTTP works but HTTPS fails | Check the resolved TLS backend/features, trust store, hostname and certificate chain in the release build. |
| Works in the checkout but not after packaging | Check runtime DLLs, working-directory assumptions, case-sensitive asset names, target architecture, execute permissions and whether all assets were embedded. |

## Source map

Use the code in the target checkout as the authority when changing SDK or host
versions. The paths below are relative to `core`.

| Question | Read |
|---|---|
| Which methods and stream handles do I implement? | [Trait and stream](crates/sipa-plugin-sdk/src/plugin.rs), [public re-exports](crates/sipa-plugin-sdk/src/lib.rs) |
| Which API version, kinds and fields are supported? | [Manifest](crates/sipa-plugin-sdk/src/manifest.rs), [schema](crates/sipa-plugin-sdk/src/schema.rs), [messages](crates/sipa-plugin-sdk/src/message.rs) |
| How are drafts, callbacks and forms represented? | [UI types and helpers](crates/sipa-plugin-sdk/src/ui.rs), [form generator](crates/sipa-plugin-sdk/src/editor.rs) |
| What is sent over the pipes? | [SDK runner](crates/sipa-plugin-sdk/src/ipc.rs), [process adapter and duplex test](crates/sipa-kernel/src/process_adapter.rs) |
| Why did discovery or registration fail? | [Manager](crates/sipa-kernel/src/manager.rs), [registry](crates/sipa-kernel/src/registry.rs), [app startup](crates/sipa-app/src/main.rs) |
| Who owns sessions and saved requests? | [Sessions](crates/sipa-kernel/src/session.rs), [workspaces](crates/sipa-kernel/src/workspace.rs), [tab and dispatch bridge](crates/sipa-app/src/ui_bridge.rs) |
| How are Slint properties and actions wired? | [Interactive bridge](crates/sipa-app/src/interactive_editor.rs), [simple bridge](crates/sipa-app/src/external_editor.rs), [themes](crates/sipa-app/src/theme.rs) |
| What does the user actually see? | [Shell layout](crates/sipa-app/ui/app.slint), [response UI](crates/sipa-app/ui/response.slint), [response formatting](crates/sipa-app/src/response_view.rs) |

If the sibling plugin repositories are present, use these as worked examples.
They are separate checkouts, not dependencies of `core`.

| Under `../plugins/` | Useful patterns |
|---|---|
| `sipa-plugin-http/ui/http_view.slint`, `ui/controls.slint`, `ui/mod.rs` | Primary toolbar, themed controls, URL/query synchronization, header rows and body-dependent fields |
| `sipa-plugin-websocket/src/plugin.rs`, `ui/websocket_view.slint` | Stream-only contract, handshake metadata, send/receive and connection actions |
| `sipa-plugin-grpc/src/plugin.rs`, `src/codec.rs`, `ui/grpc_view.slint` | Unary and stream routing, metadata and binary payloads |
| `sipa-plugin-kafka/src/kafka.rs`, `src/config.rs`, `ui/mod.rs` | Multiple operation kinds, typed settings, draft-only rows and large-record handling |
| `sipa-plugin-mcp/src/client.rs`, `src/plugin.rs`, `ui/mod.rs` | Multiple transports, conditional fields and operation-specific JSON input |
