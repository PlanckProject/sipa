use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use i_slint_core::component_factory::ComponentFactory;
use serde_json::Value as Json;
use sipa_plugin_sdk::{
    ClientPlugin, PluginUiDefinition,
    ui::{EditorEvent, EditorState, EditorUpdate, InteractiveEditor},
};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use slint_interpreter::{Compiler, ComponentInstance, Value};
use tokio::runtime::Runtime;
use uuid::Uuid;

use crate::AppWindow;

const WIDGET_THEME: &str = r#"
import { Palette } from "std-widgets.slint";
export global SipaEditorTheme {
    in-out property <int> mode: -1;
    changed mode => {
        Palette.color-scheme = self.mode == 1 ? ColorScheme.dark : ColorScheme.light;
    }
}
"#;

pub fn factory(
    ui: &AppWindow,
    tab_id: SharedString,
    definition: &PluginUiDefinition,
    editor: &InteractiveEditor,
    update: EditorUpdate,
    plugin: Arc<dyn ClientPlugin>,
    runtime: Arc<Runtime>,
) -> Result<ComponentFactory, String> {
    let state = runtime
        .block_on(plugin.update_editor(update))
        .map_err(|err| err.to_string())?;
    let assets = EditorAssets::new(&editor.assets)?;
    let source = format!("{}\n{WIDGET_THEME}", definition.slint_source());
    let mut compiler = Compiler::default();
    compiler.set_edition((1, 19));
    let compiled = futures_lite::future::block_on(
        compiler.build_from_source(source, assets.0.join("editor.slint")),
    );
    let component = compiled
        .component(definition.component_name())
        .ok_or_else(|| {
            compiled
                .diagnostics()
                .map(|diagnostic| diagnostic.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        })?;
    let ui = ui.as_weak();
    Ok(ComponentFactory::new(move |context| {
        let _assets = &assets;
        let ui = ui.upgrade()?;
        let instance = component
            .create_embedded(context)
            .map_err(|error| {
                ui.set_external_editor_error(error.to_string().into());
            })
            .ok()?;
        let session = Rc::new(EditorSession {
            state: RefCell::new(state.clone()),
            models: RefCell::new(BTreeMap::new()),
            updating: Cell::new(false),
            plugin: plugin.clone(),
            runtime: runtime.clone(),
        });
        session.apply(&instance, &state);
        session.sync_controls(&ui, &instance);
        for name in component.callbacks() {
            let weak_instance = instance.as_weak();
            let weak_ui = ui.as_weak();
            let tab_id = tab_id.clone();
            let session = session.clone();
            let callback_name = name.clone();
            if let Err(error) = instance.set_callback(&name, move |args| {
                if !session.updating.get()
                    && let (Some(ui), Some(instance)) = (weak_ui.upgrade(), weak_instance.upgrade())
                    && ui.get_external_editor_tab_id() == tab_id
                {
                    session.handle(&ui, &instance, &tab_id, &callback_name, args);
                }
                Value::Void
            }) {
                ui.set_external_editor_error(error.to_string().into());
                return None;
            }
        }
        let weak_instance = instance.as_weak();
        let weak_ui = ui.as_weak();
        let mounted_tab = tab_id.clone();
        ui.on_sync_external_editor(move || {
            if let (Some(ui), Some(instance)) = (weak_ui.upgrade(), weak_instance.upgrade())
                && ui.get_external_editor_tab_id() == mounted_tab
            {
                session.sync_controls(&ui, &instance);
            }
        });
        Some(instance)
    }))
}

struct EditorSession {
    state: RefCell<EditorState>,
    models: RefCell<BTreeMap<String, Rc<VecModel<Value>>>>,
    updating: Cell<bool>,
    plugin: Arc<dyn ClientPlugin>,
    runtime: Arc<Runtime>,
}

impl EditorSession {
    fn handle(
        &self,
        ui: &AppWindow,
        editor: &ComponentInstance,
        tab_id: &SharedString,
        name: &str,
        args: &[Value],
    ) {
        match name {
            "send-clicked" | "connect-clicked" => ui.invoke_execute_current(),
            "disconnect-clicked" => ui.invoke_disconnect_stream(),
            "save-clicked" => ui.invoke_save_current_request(),
            "request-name-changed" => {
                if let [Value::String(name)] = args {
                    ui.invoke_update_request_name(name.clone());
                }
            }
            _ => {
                let update = {
                    let state = self.state.borrow();
                    EditorUpdate {
                        request: state.request.clone(),
                        draft: Some(state.draft.clone()),
                        event: Some(EditorEvent {
                            name: name.into(),
                            args: args.iter().map(callback_value).collect(),
                        }),
                    }
                };
                match self.runtime.block_on(self.plugin.update_editor(update)) {
                    Ok(state) => {
                        self.apply(editor, &state);
                        let request = serde_json::to_string(&state.request);
                        let draft = serde_json::to_string(&state.draft);
                        self.state.replace(state);
                        match (request, draft) {
                            (Ok(request), Ok(draft)) => ui.invoke_update_external_request(
                                tab_id.clone(),
                                request.into(),
                                draft.into(),
                            ),
                            (Err(error), _) | (_, Err(error)) => {
                                ui.set_external_editor_error(error.to_string().into());
                            }
                        }
                    }
                    Err(error) => ui.set_external_editor_error(error.to_string().into()),
                }
            }
        }
    }

    fn apply(&self, editor: &ComponentInstance, state: &EditorState) {
        self.updating.set(true);
        for (name, value) in &state.properties {
            if let Json::Array(rows) = value {
                let mut models = self.models.borrow_mut();
                let rows = rows.iter().map(property_value).collect::<Vec<_>>();
                if let Some(model) = models.get(name) {
                    update_rows(model, rows);
                } else {
                    let model = Rc::new(VecModel::from(rows));
                    set_property(editor, name, Value::Model(ModelRc::from(model.clone())));
                    models.insert(name.clone(), model);
                }
            } else {
                set_property(editor, name, property_value(value));
            }
        }
        self.updating.set(false);
    }

    fn sync_controls(&self, ui: &AppWindow, editor: &ComponentInstance) {
        self.updating.set(true);
        for (name, value) in [
            ("theme-surface", Value::from(ui.get_plugin_theme_surface())),
            (
                "theme-surface-alt",
                Value::from(ui.get_plugin_theme_surface_alt()),
            ),
            ("theme-card", Value::from(ui.get_plugin_theme_card())),
            ("theme-border", Value::from(ui.get_plugin_theme_border())),
            ("theme-text", Value::from(ui.get_plugin_theme_text())),
            (
                "theme-text-muted",
                Value::from(ui.get_plugin_theme_text_muted()),
            ),
            ("theme-accent", Value::from(ui.get_plugin_theme_accent())),
            (
                "theme-accent-bg",
                Value::from(ui.get_plugin_theme_accent_bg()),
            ),
            ("plugin-accent", Value::from(ui.get_active_plugin_accent())),
            ("request-name", Value::String(ui.get_active_request_name())),
            ("is-loading", Value::Bool(ui.get_is_loading())),
            ("is-connected", Value::Bool(ui.get_stream_connected())),
        ] {
            set_property(editor, name, value);
        }
        let dark = matches!(ui.get_pref_theme_mode().as_str(), "Dark" | "Midnight");
        let _ = editor.set_global_property(
            "SipaEditorTheme",
            "mode",
            Value::Number(if dark { 1.0 } else { 0.0 }),
        );
        self.updating.set(false);
    }
}

fn set_property(editor: &ComponentInstance, name: &str, value: Value) {
    if let Ok(current) = editor.get_property(name)
        && current != value
        && let Err(error) = editor.set_property(name, value)
    {
        tracing::warn!(%name, %error, "Could not set plugin editor property");
    }
}

fn callback_value(value: &Value) -> Json {
    match value {
        Value::Bool(value) => Json::from(*value),
        Value::Number(value) => Json::from(*value),
        Value::String(value) => Json::from(value.as_str()),
        _ => Json::Null,
    }
}

fn property_value(value: &Json) -> Value {
    match value {
        Json::Bool(value) => Value::Bool(*value),
        Json::Number(value) => Value::Number(value.as_f64().unwrap_or_default()),
        Json::String(value) => Value::String(value.as_str().into()),
        Json::Object(fields) => Value::Struct(
            fields
                .iter()
                .map(|(name, value)| (name.clone(), property_value(value)))
                .collect(),
        ),
        _ => Value::Void,
    }
}

/// Preserve Slint's repeated row instances and keyboard focus across edits.
fn update_rows(model: &VecModel<Value>, rows: Vec<Value>) {
    let old_count = model.row_count();
    let new_count = rows.len();
    if old_count == new_count {
        for (index, row) in rows.into_iter().enumerate() {
            if model.row_data(index).as_ref() != Some(&row) {
                model.set_row_data(index, row);
            }
        }
        return;
    }
    let prefix = rows
        .iter()
        .take(old_count)
        .enumerate()
        .take_while(|(index, row)| model.row_data(*index).as_ref() == Some(*row))
        .count();
    let suffix = rows[prefix..]
        .iter()
        .rev()
        .take(old_count - prefix)
        .enumerate()
        .take_while(|(index, row)| model.row_data(old_count - 1 - *index).as_ref() == Some(*row))
        .count();
    for _ in prefix..old_count - suffix {
        model.remove(prefix);
    }
    for (index, row) in rows
        .into_iter()
        .enumerate()
        .take(new_count - suffix)
        .skip(prefix)
    {
        model.insert(index, row);
    }
}

struct EditorAssets(PathBuf);

impl EditorAssets {
    fn new(assets: &BTreeMap<String, String>) -> Result<Self, String> {
        let root = std::env::temp_dir().join(format!("sipa-editor-{}", Uuid::new_v4()));
        fs::create_dir(&root).map_err(|err| err.to_string())?;
        let assets_dir = Self(root);
        for (name, contents) in assets {
            let path = Path::new(name);
            if name.is_empty()
                || path
                    .components()
                    .any(|part| !matches!(part, Component::Normal(_)))
            {
                return Err(format!("Invalid editor asset path {name}"));
            }
            let path = assets_dir.0.join(path);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(|err| err.to_string())?;
            }
            fs::write(path, contents).map_err(|err| err.to_string())?;
        }
        Ok(assets_dir)
    }
}

impl Drop for EditorAssets {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
