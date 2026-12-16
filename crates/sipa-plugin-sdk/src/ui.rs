use std::collections::BTreeMap;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::{PluginError, PluginRequest};

/// Extra resources and presentation settings for a native plugin editor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InteractiveEditor {
    pub assets: BTreeMap<String, String>,
    pub display_order: u8,
    pub details_label: String,
    pub count_details: bool,
    pub dump_note: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditorEvent {
    pub name: String,
    pub args: Vec<Value>,
}

impl EditorEvent {
    pub fn text(&self, index: usize) -> String {
        self.args
            .get(index)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    }

    pub fn index(&self) -> usize {
        self.args
            .first()
            .and_then(Value::as_f64)
            .filter(|n| *n >= 0.0)
            .map_or(usize::MAX, |n| n as usize)
    }

    pub fn checked(&self) -> bool {
        self.args
            .first()
            .and_then(Value::as_bool)
            .unwrap_or_default()
    }

    /// Edits an ordered key/value model without dropping incomplete rows from the draft.
    pub fn edit_pairs(&self, rows: &mut Vec<(String, String)>) {
        if self.name.starts_with("add-") {
            rows.push((String::new(), String::new()));
        } else {
            let index = self.index();
            if let Some((key, value)) = rows.get_mut(index) {
                if self.name.ends_with("-key") {
                    *key = self.text(1);
                } else if self.name.ends_with("-value") {
                    *value = self.text(1);
                } else if self.name.starts_with("remove-") {
                    rows.remove(index);
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditorUpdate {
    pub request: PluginRequest,
    pub draft: Option<Value>,
    pub event: Option<EditorEvent>,
}

impl EditorUpdate {
    pub fn resolve<T: DeserializeOwned>(
        &self,
        from_request: impl FnOnce(&PluginRequest) -> T,
    ) -> Result<T, PluginError> {
        match &self.draft {
            Some(value) => {
                serde_json::from_value(value.clone()).map_err(editor_serialization_error)
            }
            None => Ok(from_request(&self.request)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditorState {
    pub request: PluginRequest,
    pub draft: Value,
    pub properties: BTreeMap<String, Value>,
}

impl EditorState {
    pub fn new(
        request: PluginRequest,
        draft: impl Serialize,
        properties: Value,
    ) -> Result<Self, PluginError> {
        Ok(Self {
            request,
            draft: serde_json::to_value(draft).map_err(editor_serialization_error)?,
            properties: serde_json::from_value(properties).map_err(editor_serialization_error)?,
        })
    }
}

fn editor_serialization_error(error: serde_json::Error) -> PluginError {
    PluginError::Serialization(error.to_string())
}

pub fn editor_rows(rows: &[(String, String)]) -> Vec<Value> {
    rows.iter()
        .map(|(key, value)| serde_json::json!({ "key": key, "value": value }))
        .collect()
}

/// Optional theme palette override scoped strictly to a single plugin's UI view.
/// Any `None` field falls back to the active global Sipa theme.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PluginThemeOverride {
    #[serde(default)]
    pub surface: Option<String>,
    #[serde(default)]
    pub surface_alt: Option<String>,
    #[serde(default)]
    pub border: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub text_muted: Option<String>,
    #[serde(default)]
    pub accent: Option<String>,
}

/// Describes the UI component shipped and owned by a plugin.
/// Every Sipa plugin operates in bring-your-own-UI format and ships its own
/// Slint view component rather than relying on host-generated forms.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PluginUiComponent {
    /// Plugin ships its own Slint UI component definition (`.slint` source + component name).
    /// External views export an embeddable component with an `in-out property <string> request-json`
    /// and a `callback request-changed(string)`. The host initializes the property with a serialized
    /// [`crate::PluginRequest`]. The editor emits the full updated request through the callback.
    Slint {
        component_name: String,
        slint_source: String,
    },
}

/// Complete UI package metadata exported by a [`crate::ClientPlugin`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginUiDefinition {
    pub plugin_id: String,
    pub component: PluginUiComponent,
    /// Optional per-plugin theme override (applies only to this plugin's view, never others).
    #[serde(default)]
    pub theme_override: Option<PluginThemeOverride>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interactive_editor: Option<InteractiveEditor>,
}

impl PluginUiDefinition {
    pub fn slint(
        plugin_id: impl Into<String>,
        component_name: impl Into<String>,
        slint_source: impl Into<String>,
    ) -> Self {
        Self {
            plugin_id: plugin_id.into(),
            component: PluginUiComponent::Slint {
                component_name: component_name.into(),
                slint_source: slint_source.into(),
            },
            theme_override: None,
            interactive_editor: None,
        }
    }

    pub fn component_name(&self) -> &str {
        match &self.component {
            PluginUiComponent::Slint { component_name, .. } => component_name,
        }
    }

    pub fn slint_source(&self) -> &str {
        match &self.component {
            PluginUiComponent::Slint { slint_source, .. } => slint_source,
        }
    }

    pub fn with_theme_override(mut self, override_palette: PluginThemeOverride) -> Self {
        self.theme_override = Some(override_palette);
        self
    }

    pub fn with_interactive_editor(mut self, editor: InteractiveEditor) -> Self {
        self.interactive_editor = Some(editor);
        self
    }
}
