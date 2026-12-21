use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use base64::{Engine, engine::general_purpose::STANDARD};
use i_slint_core::component_factory::ComponentFactory;
use sipa_plugin_sdk::{ClientPlugin, FieldValue, PluginRequest, PluginUiDefinition, ui::EditorUpdate};
use slint::{ComponentHandle, SharedString};
use slint_interpreter::{Compiler, Value};

use crate::AppWindow;

pub fn mount(
    ui: &AppWindow,
    tab_id: SharedString,
    definition: &PluginUiDefinition,
    update: EditorUpdate,
    plugin: Arc<dyn ClientPlugin>,
    runtime: Arc<tokio::runtime::Runtime>,
) {
    ui.set_external_editor_error(SharedString::default());
    let result = if let Some(editor) = &definition.interactive_editor {
        crate::interactive_editor::factory(ui, tab_id, definition, editor, update, plugin, runtime)
    } else {
        factory(ui, tab_id, definition, &update.request)
    };
    match result {
        Ok(factory) => ui.set_external_editor(factory),
        Err(err) => {
            ui.set_external_editor(ComponentFactory::default());
            ui.set_external_editor_error(err.into());
        }
    }
}

fn factory(
    ui: &AppWindow,
    tab_id: SharedString,
    definition: &PluginUiDefinition,
    request: &PluginRequest,
) -> Result<ComponentFactory, String> {
    let component = crate::interactive_editor::compile_editor(
        Compiler::default(),
        definition,
        PathBuf::from("plugin-editor.slint"),
    )?;
    let initial: SharedString = serde_json::to_string(request)
        .map_err(|err| err.to_string())?
        .into();
    let ui_weak = ui.as_weak();
    Ok(ComponentFactory::new(move |context| {
        let ui = ui_weak.upgrade()?;
        let editor = match component.create_embedded(context) {
            Ok(editor) => editor,
            Err(err) => {
                ui.set_external_editor_error(
                    format!("Could not start plugin editor: {err}").into(),
                );
                return None;
            }
        };
        let change_ui = ui.as_weak();
        let change_tab = tab_id.clone();
        let last_focus_rev = Rc::new(Cell::new(0));
        crate::interactive_editor::bind_editor_theme(&ui, &editor, &last_focus_rev);
        // These optional callbacks let plugin-owned Slint views edit typed request values.
        let _ = editor.set_callback("request-value", request_value);
        let _ = editor.set_callback("with-request-value", with_request_value);
        let property = editor.set_property("request-json", Value::String(initial.clone()));
        let callback = editor.set_callback("request-changed", move |args| {
            if let (Some(ui), [Value::String(request)]) = (change_ui.upgrade(), args) {
                ui.invoke_update_external_request(change_tab.clone(), request.clone(), SharedString::default());
            }
            Value::Void
        });
        if property.is_err() || callback.is_err() {
            ui.set_external_editor_error(
                "Plugin editor must expose request-json and request-changed(string).".into(),
            );
            return None;
        }
        let weak_editor = editor.as_weak();
        let sync_ui = ui.as_weak();
        let mounted_tab = tab_id.clone();
        ui.on_sync_external_editor(move || {
            if let (Some(ui), Some(editor)) = (sync_ui.upgrade(), weak_editor.upgrade())
                && ui.get_external_editor_tab_id() == mounted_tab
            {
                crate::interactive_editor::sync_editor_theme(&ui, &editor, &last_focus_rev);
            }
        });
        Some(editor)
    }))
}

fn request_value(args: &[Value]) -> Value {
    let [
        Value::String(json),
        Value::String(scope),
        Value::String(key),
        Value::String(fallback),
    ] = args
    else {
        return Value::String(SharedString::default());
    };
    let Ok(request) = serde_json::from_str::<PluginRequest>(json.as_str()) else {
        return Value::String(fallback.clone());
    };
    let field = match scope.as_str() {
        "operation" => return Value::String(request.operation_id.into()),
        "connection" => request.connection.get(key.as_str()),
        "params" => request.params.get(key.as_str()),
        _ => None,
    };
    let text = match field {
        Some(FieldValue::Text(text)) => text.clone(),
        Some(FieldValue::Boolean(value)) => value.to_string(),
        Some(FieldValue::Number(value)) => value.to_string(),
        Some(FieldValue::KeyValues(rows)) => rows
            .iter()
            .map(|(key, value)| format!("{key}: {value}"))
            .collect::<Vec<_>>()
            .join("\n"),
        Some(FieldValue::Json(value)) => value.to_string(),
        Some(FieldValue::Bytes(bytes)) => STANDARD.encode(bytes),
        _ => return Value::String(fallback.clone()),
    };
    Value::String(text.into())
}

fn with_request_value(args: &[Value]) -> Value {
    let [
        Value::String(json),
        Value::String(scope),
        Value::String(key),
        Value::String(kind),
        Value::String(text),
    ] = args
    else {
        return Value::String(SharedString::default());
    };
    let Ok(mut request) = serde_json::from_str::<PluginRequest>(json.as_str()) else {
        return Value::String(json.clone());
    };
    if scope == "operation" {
        request.operation_id = text.to_string();
    } else {
        let fields = match scope.as_str() {
            "connection" => &mut request.connection,
            "params" => &mut request.params,
            _ => return Value::String(json.clone()),
        };
        let field = match kind.as_str() {
            "boolean" => FieldValue::Boolean(text == "true"),
            "pairs" => FieldValue::KeyValues(
                text.lines()
                    .filter(|line| !line.trim().is_empty())
                    .map(|line| {
                        let (name, value) = line.split_once(':').unwrap_or((line, ""));
                        (
                            name.trim().to_owned(),
                            value.strip_prefix(' ').unwrap_or(value).into(),
                        )
                    })
                    .collect(),
            ),
            // Numeric input remains editable while incomplete. Plugins already accept
            // numeric strings through FieldValue::as_u64.
            "number" => text
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .map_or_else(|| FieldValue::Text(text.to_string()), FieldValue::Number),
            _ => FieldValue::Text(text.to_string()),
        };
        fields.insert(key.to_string(), field);
    }
    Value::String(
        serde_json::to_string(&request)
            .map(Into::into)
            .unwrap_or_else(|_| json.clone()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use sipa_plugin_sdk::{
        CodeFormat, FieldSpec, FieldType, FormSchema, KERNEL_API_VERSION, OperationKind,
        OperationSpec, PluginCategory, PluginManifest, SelectOption, editor::form_editor,
    };

    #[test]
    fn compiles_plugin_owned_form_with_all_widget_types() {
        let schema = FormSchema::new(
            [
                FieldType::Text,
                FieldType::Secret,
                FieldType::Number,
                FieldType::Boolean,
                FieldType::KeyValueList,
                FieldType::Select {
                    options: vec![SelectOption::new("a", "Option A")],
                },
                FieldType::CodeEditor {
                    format: CodeFormat::Json,
                },
            ]
            .into_iter()
            .enumerate()
            .map(|(i, kind)| FieldSpec::new(i.to_string(), format!("Field {i}"), kind))
            .collect(),
        );
        let manifest = PluginManifest {
            id: "example.form".into(),
            name: "Example".into(),
            version: "1.0.0".into(),
            description: String::new(),
            category: PluginCategory::Custom("Test".into()),
            accent_color: "#88aaee".into(),
            capabilities: Vec::new(),
            kernel_api_version: KERNEL_API_VERSION,
            operations: ["first", "second"]
                .map(|id| OperationSpec {
                    id: id.into(),
                    label: id.into(),
                    description: String::new(),
                    kind: OperationKind::RequestResponse,
                    input_schema: schema.clone(),
                })
                .into(),
        };
        let definition = form_editor(manifest, FormSchema::default(), "TestEditor");
        let compiled = futures_lite::future::block_on(Compiler::default().build_from_source(
            definition.slint_source().into(),
            PathBuf::from("test-editor.slint"),
        ));
        assert!(
            compiled.component(definition.component_name()).is_some(),
            "{:?}",
            compiled.diagnostics().collect::<Vec<_>>()
        );
    }
}
