# Sipa

Sipa is a desktop client for building, saving, and sending protocol requests. Standalone plugins provide the request editors and transports for HTTP, WebSocket, gRPC, Kafka, RabbitMQ, and MCP.

## Get started

Download Sipa for your platform from the [Sipa releases](https://github.com/PlanckProject/sipa/releases). In the app, open the **+ New** dropdown and choose **Get More Plugins** to browse the [PlanckProject plugin repositories](https://github.com/search?q=org%3APlanckProject+sipa-plugin-&type=repositories). Select **Install** next to a release for your platform, then use **+ New** to create a request.

When a newer Sipa release is available, the status bar offers an optional **Update** next to the version. Click it to install the update, then restart Sipa when ready.

The **Installed** section shows each local version and offers **Update** when a newer release supports your platform. An update downloads in one click. Restart Sipa to activate it. Sipa keeps the previous version available until the new executable completes its startup handshake.

### Install offline

Sipa shows manual installation steps when it cannot reach GitHub.

1. Open the plugin repository's **Releases** page and download its `.tar.gz` for your platform. **Get More Plugins** shows the exact target used by your Sipa build.
2. Extract the archive into `~/.sipa/plugins` on macOS or Linux, or `%USERPROFILE%\.sipa\plugins` on Windows. **Copy Plugin Folder** gives you the actual path. Keep the directory structure from the archive so the manifest is at `plugins/<plugin-id>/<version>/plugin.toml`.
3. Start or restart Sipa. For a manual update, close Sipa, extract the new archive, and move the old version folder outside the plugins directory.

## Run from source

Install stable Rust and a native linker, then run this from the directory containing this README.

```sh
cargo run --locked -p sipa-app
```

Use the same plugin installation steps with a local build.

## Build a plugin

The [plugin authoring guide](PLUGIN.md) walks through a complete Echo plugin, including a working Slint editor, request handling, streaming, and tests. The [HTTP plugin](https://github.com/PlanckProject/sipa-plugin-http) is a reference for an independently released plugin.

1. Create a standalone Rust binary crate and depend on a compatible version of [`sipa-plugin-sdk`](https://crates.io/crates/sipa-plugin-sdk), or point to `crates/sipa-plugin-sdk` in a local Sipa checkout.
2. Implement `ClientPlugin` with a stable plugin ID, a version, the supported operations, and a `PluginUiDefinition` containing a Slint editor. Start the plugin with `sipa_plugin_sdk::serve_stdio(plugin).await`. Send diagnostics to stderr so stdout stays available for IPC.
3. From the plugin crate directory, run `cargo build --release`. With Cargo's default output directory, the executable lands in `target/release/` and has an `.exe` suffix on Windows.
4. Copy the executable and a `plugin.toml` into the app's `plugins/<plugin-id>/<version>/` directory. Use the same ID and version as the runtime manifest. Set `binary` to the executable filename, `kernel_api_version` to the SDK's `KERNEL_API_VERSION`, and `sha256` to the executable's SHA-256 digest. Make the executable runnable on Unix and restart Sipa.

To publish through the official catalog, use a repository named `PlanckProject/sipa-plugin-<name>` and runtime ID `sipa.<name>`. Publish a version tag such as `v0.1.0` with an asset named `sipa-plugin-<name>-v0.1.0-<rust-target>.tar.gz`. Include the executable, `plugin.toml`, and `LICENSE` under `sipa.<name>/0.1.0/`. The [plugin release workflow](https://github.com/PlanckProject/sipa-plugin-http/blob/main/.github/workflows/release.yml) shows the platform matrix and packaging steps.
