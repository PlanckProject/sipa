# Sipa — Architecture & Agent Guide (`AGENTS.md`)

This document describes the architecture, crate responsibilities, plugin contracts, UI ownership model, and development workflows for **Sipa** (a microkernel desktop client that loads independently distributed protocol plugins).

---

## 1. High-Level Architecture

Sipa uses a **Microkernel Architecture** organized as a Cargo workspace (`edition = "2024"`, `resolver = "3"`):

```
sipa/
├── Cargo.toml                         # Workspace root & shared [workspace.dependencies]
├── AGENTS.md                          # This architecture & contributor guide
└── crates/
    ├── sipa-plugin-sdk/               # Shared contract between kernel & all plugins
    ├── sipa-kernel/                   # Microkernel runtime (registry, IPC, workspaces, sessions, profiler)
    └── sipa-app/                      # Desktop host binary (Slint shell, tabs, sidebar, embedded console)
```

### Core Design Principles
1. **Everything is a Plugin:** Protocol plugins implement the exact same `sipa_plugin_sdk::ClientPlugin` trait.
2. **Bring-Your-Own-UI (`src/` + `ui/` separation):** Every plugin is organized into separate `src/` (protocol client & `ClientPlugin` runtime) and `ui/` (self-contained Slint view, SVG icons, and Rust editor/UI state exposed via `pub mod ui`) modules. Every `ClientPlugin` must export a Slint `PluginUiDefinition` (also transmitted over IPC handshake); there is no host-generated schema form fallback.
3. **Crash-Isolated External Plugins via `tokio::process` IPC:** Downloaded third-party plugins run out-of-process, communicating with `sipa-kernel` over `stdin`/`stdout` OS pipes framed with `tokio_util::codec::LengthDelimitedCodec` (`IpcEnvelope`).
4. **Domain Types as Enums:** Configuration, auth schemes, body types, collection modes, stream events, and errors are modeled as explicit Rust enums, while standard HTTP primitives (`Method`, `Version`, `StatusCode`, `HeaderMap`) come directly from the Hyperium `http` crate.

---

## 2. Crate Responsibilities

### `crates/sipa-plugin-sdk`
The **only** dependency an external plugin crate needs to integrate with Sipa.
- **`manifest.rs`**: `KERNEL_API_VERSION`, `PluginManifest`, `PluginCategory`, `PluginCapability`, `PluginRuntime`, `OperationSpec`, `OperationKind`.
- **`schema.rs`**: Declarative UI schema (`FormSchema`, `FieldSpec`, `FieldType`, `FieldValue`, `CodeFormat`, `SelectOption`, `ValueMap`).
- **`ui.rs`**: `PluginUiDefinition` and `PluginUiComponent::Slint { component_name, slint_source }` (bring-your-own-UI contract).
- **`message.rs`**: `PluginRequest`, `PluginResponse`, `Payload`, `StreamCommand`, `StreamEvent`, `PluginError`.
- **`plugin.rs`**: `ClientPlugin` async trait (`manifest`, `connection_schema`, `ui_definition`, `process_id`, `execute`, `open_stream`) and `PluginStream`.
- **`ipc.rs`**: `IpcEnvelope` wire protocol and `serve_stdio()` / `serve_io()` runner for external plugin binaries.

### `crates/sipa-kernel`
Pure runtime logic with **no UI dependencies**.
- **`registry.rs` (`PluginRegistry`)**: Registers external plugins, enforces `KERNEL_API_VERSION`, exposes `PluginDescriptor`s (including `ui_definition` and child PID), and dispatches `execute()` / `open_stream()`.
- **`session.rs` (`SessionManager`)**: Tracks active streaming sessions (`Uuid` -> `StreamCommand` channel) for WebSocket, gRPC streams, Kafka consumers, etc.
- **`process_adapter.rs` (`ProcessPluginAdapter`)**: Spawns external plugin binaries via `tokio::process::Command` with piped stdio, completes handshake, multiplexes unary + streaming calls over length-delimited frames, and implements `ClientPlugin`.
- **`manager.rs` (`PluginManager`)**: Discovers `<plugins_dir>/<plugin_id>/<version>/plugin.toml`, verifies binary SHA-256 checksums, and spawns external plugins into `PluginRegistry`.
- **`workspace.rs` (`WorkspaceManager`)**: Manages the `Workspace -> Collection -> SavedRequest (1:1 plugin_id)` hierarchy with JSON disk persistence (`~/.sipa/workspaces/<id>.json`) and export/import:
  - `CollectionKind::Multi`: allows mixing requests from any plugin in one collection.
  - `CollectionKind::Single(plugin_id)`: locks a collection to a single plugin so adding a new request uses that plugin automatically without prompting; rejects mismatched plugins with `KernelError::PluginMismatch`.
- **`profiler.rs` (`ResourceProfiler`, feature-gated behind `profiling`)**: Tracks host + external plugin child process CPU %, RSS/virtual memory, disk I/O (`sysinfo`), and per-plugin execution latency/throughput. Zero overhead when compiled without `--features profiling`.

### `crates/sipa-app`
Thin Slint desktop shell + Tokio runtime host.
- **`build.rs`** compiles the desktop shell and embeds the Windows application icon.
- **`ui/app.slint`**: 5-section desktop layout + thin `24px` bottom status bar:
  1. **Top Tab Bar**: Open request tabs (with plugin badge, dirty `*`, close `×`) + quick `+ <Category>` new-tab buttons.
  2. **Collapsible Left Sidebar**: Top = Workspace & Collections tree; Bottom = Request History.
  3. **Main Request Section**: Mounts the active plugin’s Slint editor from its IPC handshake.
  4. **Output Section**: Status pill, latency/size metadata, formatted response/stream log, and inline stream message sender.
  5. **Embedded Console Drawer**: Shell selector (`ComboBox`) + `Restart` / `Clear` / `Hide` + live output + command input.
  - **Bottom Status Bar (`24px`)**: `Sidebar` toggle button, `>_ Console` toggle button, status message, workspace summary, and `Sipa v<version>`.
- **`console.rs`**: Cross-platform OS shell detection (`pwsh`, PowerShell, CMD, Bash, WSL on Windows; zsh, bash, fish, sh on Unix) and async `tokio::process` shell runner.
- **`ui_bridge.rs`**: Bridges Slint callbacks/models to `PluginRegistry`, `SessionManager`, `WorkspaceManager`, and `EmbeddedConsole` via `slint::invoke_from_event_loop`.
- **`main.rs`**: Boots the Tokio runtime, loads installed plugins from `~/.sipa/plugins`, initializes `WorkspaceManager`, sets window title to `Sipa v<CARGO_PKG_VERSION>`, and launches `AppWindow`.

---

## 3. Adding a New Plugin

1. Create a separate repository in the sibling `plugins/` directory. Depend on `sipa-plugin-sdk` and keep the protocol implementation and UI in that repository.
2. Implement `ClientPlugin` and pass it to `sipa_plugin_sdk::serve_stdio()` from the plugin’s executable.
3. Export a self-contained Slint editor. For an interactive editor, include its asset bundle in `InteractiveEditor` and implement `ClientPlugin::update_editor` to translate widget events into draft state, typed properties, and a request. Simple editors can expose `request-json` and `request-changed(string)` directly.
4. Build the plugin in its checkout so Cargo picks up any plugin-local configuration. Place the binary and `plugin.toml` under `~/.sipa/plugins/<id>/<version>/`. Set `id`, `version`, `binary` (relative to `plugin.toml`), `kernel_api_version`, and the binary’s `sha256`.

---

## 4. Build, Test, and Run Commands

```powershell
# Run all tests across the workspace (default, profiling off)
cargo test --workspace

# Run kernel tests with resource profiling enabled
cargo test -p sipa-kernel --features profiling

# Launch the Sipa desktop app
cargo run -p sipa-app

# Launch with kernel resource profiling enabled
cargo run -p sipa-app --features profiling
```

### Important Notes for Agents / Contributors
- **Git repository format**: This repository uses **SHA-256** Git objects (`--object-format=sha256`).
- **Keep `sipa-kernel` UI-agnostic**: Never import `slint` inside `sipa-kernel` or `sipa-plugin-sdk`. All UI rendering belongs in `sipa-app` and plugin `ui/*.slint` components.
