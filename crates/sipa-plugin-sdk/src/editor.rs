use std::fmt::Write;

use crate::{FieldSpec, FieldType, FieldValue, FormSchema, PluginManifest, PluginUiDefinition};

/// Builds self-contained Slint source from a plugin's declared request fields.
pub fn form_editor(
    manifest: PluginManifest,
    connection: FormSchema,
    component_name: &str,
) -> PluginUiDefinition {
    let mut source = r#"
import { CheckBox, ComboBox, LineEdit, ScrollView, TextEdit } from "std-widgets.slint";

export component COMPONENT inherits Rectangle {
    in-out property <string> request-json;
    callback request-changed(string);
    pure callback request-value(string, string, string, string) -> string;
    callback with-request-value(string, string, string, string, string) -> string;

    function update(scope: string, key: string, kind: string, value: string) {
        root.request-json = root.with-request-value(root.request-json, scope, key, kind, value);
        root.request-changed(root.request-json);
    }

    ScrollView {
        VerticalLayout {
            padding: 8px;
            spacing: 8px;
"#
    .replace("COMPONENT", component_name);

    let operations = manifest.operations;
    let operation = r#"root.request-value(root.request-json, "operation", "", "")"#;
    if operations.len() > 1 {
        append_select(
            &mut source,
            operation,
            operations
                .iter()
                .map(|op| (op.id.as_str(), op.label.as_str())),
            r#"root.update("operation", "", "text", self.values[self.current-index]);"#,
        );
    }
    for field in &connection.fields {
        append_field(&mut source, "connection", field);
    }
    for op in operations {
        let id = literal(&op.id);
        let _ = writeln!(
            source,
            "            if {operation} == {id}: VerticalLayout {{ spacing: 8px;"
        );
        for field in &op.input_schema.fields {
            append_field(&mut source, "params", field);
        }
        source.push_str("            }\n");
    }
    source.push_str("        }\n    }\n}\n");
    PluginUiDefinition::slint(manifest.id, component_name, source)
}

fn literal(value: &str) -> String {
    serde_json::to_string(value).expect("serializing a string is infallible")
}

fn append_select<'a>(
    source: &mut String,
    current: &str,
    options: impl Iterator<Item = (&'a str, &'a str)>,
    action: &str,
) {
    let (values, labels): (Vec<_>, Vec<_>) = options
        .map(|(value, label)| (literal(value), literal(label)))
        .unzip();
    let index = values
        .iter()
        .enumerate()
        .fold("-1".to_owned(), |fallback, (i, value)| {
            format!("{current} == {value} ? {i} : ({fallback})")
        });
    let _ = writeln!(
        source,
        r#"                ComboBox {{
                    private property <[string]> values: [{}];
                    model: [{}];
                    current-index: {index};
                    selected(_) => {{ {action} }}
                }}"#,
        values.join(", "),
        labels.join(", ")
    );
}

fn append_field(source: &mut String, scope: &str, field: &FieldSpec) {
    let label = literal(&field.label);
    let key = literal(&field.key);
    let default = match field.default_value.as_ref() {
        Some(FieldValue::Text(text)) => text.clone(),
        Some(FieldValue::Number(number)) => number.to_string(),
        Some(FieldValue::Boolean(value)) => value.to_string(),
        _ => String::new(),
    };
    let default = literal(&default);
    let value = format!(r#"root.request-value(root.request-json, "{scope}", {key}, {default})"#);
    let update = |kind, input| format!(r#"root.update("{scope}", {key}, "{kind}", {input});"#);
    let _ = writeln!(source, "            VerticalLayout {{");
    if !matches!(field.field_type, FieldType::Boolean) {
        let _ = writeln!(source, "                Text {{ text: {label}; }}");
    }
    match &field.field_type {
        FieldType::Boolean => {
            let action = update("boolean", r#"self.checked ? "true" : "false""#);
            let _ = writeln!(
                source,
                r#"                CheckBox {{ text: {label}; checked: {value} == "true"; toggled => {{ {action} }} }}"#
            );
        }
        FieldType::Select { options } => append_select(
            source,
            &value,
            options
                .iter()
                .map(|option| (option.value.as_str(), option.label.as_str())),
            &update("text", "self.values[self.current-index]"),
        ),
        FieldType::CodeEditor { .. } | FieldType::KeyValueList => {
            let (kind, placeholder) = if matches!(field.field_type, FieldType::KeyValueList) {
                ("pairs", "Name: value (one per line)")
            } else {
                ("text", field.placeholder.as_deref().unwrap_or_default())
            };
            let placeholder = literal(placeholder);
            let action = update(kind, "text");
            let _ = writeln!(
                source,
                r#"                TextEdit {{
                    height: 85px;
                    private property <bool> has-draft;
                    private property <string> draft;
                    text: self.has-draft ? self.draft : {value};
                    placeholder-text: {placeholder};
                    edited(text) => {{
                        self.draft = text;
                        self.has-draft = true;
                        {action}
                    }}
                }}"#
            );
        }
        _ => {
            let placeholder = literal(field.placeholder.as_deref().unwrap_or_default());
            let secret = if matches!(field.field_type, FieldType::Secret) {
                "input-type: password;"
            } else {
                ""
            };
            let kind = if matches!(field.field_type, FieldType::Number) {
                "number"
            } else {
                "text"
            };
            let action = update(kind, "self.text");
            let _ = writeln!(
                source,
                r#"                LineEdit {{
                    text: {value};
                    placeholder-text: {placeholder};
                    {secret}
                    edited(_) => {{ {action} }}
                }}"#
            );
        }
    }
    source.push_str("            }\n");
}
