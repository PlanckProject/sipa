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
use slint_interpreter::{Compiler, ComponentDefinition, ComponentInstance, Value};
use tokio::runtime::Runtime;
use uuid::Uuid;

use crate::AppWindow;

const WIDGET_THEME: &str = r#"
export global SipaEditorTheme {
    in-out property <int> mode: -1;
    in-out property <int> env-revision: 0;
    in-out property <int> focus-url-revision: 0;
    in-out property <color> surface-color: #12151b;
    in-out property <color> border-color: #262c38;
    in-out property <color> accent-color: #3b82f6;
    in-out property <color> muted-color: #8b949e;
    in-out property <color> var-resolved-color: #34d399;
    in-out property <color> var-unresolved-color: #f59e0b;
    pure callback detect-variable(int, string) -> int;
    changed mode => {
        SipaStdPalette.color-scheme = self.mode == 1 ? ColorScheme.dark : ColorScheme.light;
    }
}
"#;

const VAR_LINE_EDIT: &str = r#"
component LineEdit inherits Rectangle {
    in property <bool> sipa-primary-url: false;
    in property <bool> enabled: true;
    in property <string> font-family <=> text-input.font-family;
    in property <bool> font-italic <=> text-input.font-italic;
    in property <length> font-size <=> text-input.font-size;
    in property <TextHorizontalAlignment> horizontal-alignment <=> text-input.horizontal-alignment;
    in property <InputMethodHints> input-method-hints <=> text-input.input-method-hints;
    in property <InputType> input-type <=> text-input.input-type;
    in property <string> placeholder-text;
    in property <bool> read-only <=> text-input.read-only;
    out property <bool> has-focus: text-input.has-focus;
    out property <bool> has-selection: text-input.has-selection;
    in-out property <string> text <=> text-input.text;

    callback accepted(text: string);
    callback edited(text: string);
    callback key-pressed(event: KeyEvent) -> EventResult;
    callback key-released(event: KeyEvent) -> EventResult;

    public function set-selection-offsets(anchor: int, focus: int) { text-input.set-selection-offsets(anchor, focus); }
    public function select-all() { text-input.select-all(); }
    public function clear-selection() { text-input.clear-selection(); }
    public function cut() { text-input.cut(); }
    public function copy() { text-input.copy(); }
    public function paste() { text-input.paste(); }
    public function undo() { text-input.undo(); }
    public function redo() { text-input.redo(); }

    private property <int> var-state: SipaEditorTheme.detect-variable(SipaEditorTheme.env-revision, root.text);
    property <int> focus-url-rev: SipaEditorTheme.focus-url-revision;
    changed focus-url-rev => {
        if root.sipa-primary-url && root.enabled && root.visible && self.focus-url-rev > 0 {
            text-input.focus();
            text-input.select-all();
        }
    }

    accessible-role: AccessibleRole.text-input;
    accessible-enabled: root.enabled;
    accessible-value <=> text;
    accessible-placeholder-text: placeholder-text;
    accessible-read-only: root.read-only;
    accessible-action-set-value(v) => { text = v; edited(v); }
    accessible-action-set-selection-offsets(anchor, focus) => { text-input.set-selection-offsets(anchor, focus); }

    vertical-stretch: 0;
    horizontal-stretch: 1;
    min-width: 160px;
    min-height: 32px;
    border-radius: 5px;
    border-width: 1px;
    border-color: root.has-focus ? SipaEditorTheme.accent-color : SipaEditorTheme.border-color;
    background: root.enabled ? SipaEditorTheme.surface-color : SipaEditorTheme.surface-color.transparentize(40%);
    forward-focus: text-input;

    Rectangle {
        x: 10px;
        y: 1px;
        width: max(1px, parent.width - 20px);
        height: max(1px, parent.height - 2px);
        clip: true;

        Text {
            width: 100%;
            height: 100%;
            vertical-alignment: center;
            text: (root.text == "" && text-input.preedit-text == "") ? root.placeholder-text : "";
            font-size: text-input.font-size;
            font-italic: text-input.font-italic;
            font-family: text-input.font-family;
            color: SipaEditorTheme.muted-color;
            opacity: 0.65;
            horizontal-alignment: root.horizontal-alignment;
            accessible-role: none;
        }

        ContextMenuArea {
            enabled: root.enabled;
            Menu {
                if !root.read-only: MenuItem { title: "Undo"; activated => { text-input.undo(); } }
                if !root.read-only: MenuItem { title: "Redo"; activated => { text-input.redo(); } }
                if !root.read-only: MenuSeparator {}
                if !root.read-only: MenuItem {
                    title: "Cut";
                    enabled: text-input.has-selection && root.input-type != InputType.password;
                    activated => { text-input.cut(); }
                }
                MenuItem {
                    title: "Copy";
                    enabled: text-input.has-selection && root.input-type != InputType.password;
                    activated => { text-input.copy(); }
                }
                if !root.read-only: MenuItem { title: "Paste"; activated => { text-input.paste(); } }
                MenuItem { title: "Select All"; enabled: !root.text.is-empty; activated => { text-input.select-all(); } }
            }

            text-input := TextInput {
                property <length> computed-x;
                x: min(0px, max(parent.width - self.width - self.text-cursor-width, self.computed-x));
                width: max(parent.width - self.text-cursor-width, self.preferred-width);
                height: 100%;
                vertical-alignment: center;
                enabled: root.enabled;
                selection-background-color: SipaStdPalette.selection-background;
                selection-foreground-color: SipaStdPalette.selection-foreground;
                color: !root.enabled
                    ? SipaStdPalette.foreground.transparentize(50%)
                    : root.var-state == 1
                        ? SipaEditorTheme.var-resolved-color
                        : root.var-state == 2
                            ? SipaEditorTheme.var-unresolved-color
                            : SipaStdPalette.foreground;
                accessible-role: none;

                cursor-position-changed(cursor-position) => {
                    if cursor-position.x + self.computed-x < 4px {
                        self.computed-x = -cursor-position.x + 4px;
                    } else if cursor-position.x + self.computed-x > parent.width - 4px - self.text-cursor-width {
                        self.computed-x = parent.width - cursor-position.x - 4px - self.text-cursor-width;
                    }
                }
                accepted => { root.accepted(self.text); }
                edited => { root.edited(self.text); }
                key-pressed(event) => { root.key-pressed(event) }
                key-released(event) => { root.key-released(event) }
            }
        }
    }
}
"#;

const VAR_TEXT_EDIT: &str = r#"
component TextEdit inherits Rectangle {
    in property <bool> enabled: true;
    in property <string> font-family <=> text-input.font-family;
    in property <bool> font-italic <=> text-input.font-italic;
    in property <length> font-size <=> text-input.font-size;
    in property <TextHorizontalAlignment> horizontal-alignment <=> text-input.horizontal-alignment;
    in property <InputMethodHints> input-method-hints <=> text-input.input-method-hints;
    in property <string> placeholder-text;
    in property <bool> read-only <=> text-input.read-only;
    in property <TextWrap> wrap <=> text-input.wrap;
    out property <bool> has-focus: text-input.has-focus;
    out property <bool> has-selection: text-input.has-selection;
    out property <length> visible-width <=> scroll-view.visible-width;
    out property <length> visible-height <=> scroll-view.visible-height;
    in-out property <length> content-x <=> scroll-view.content-x;
    in-out property <length> content-y <=> scroll-view.content-y;
    in-out property <length> content-width <=> scroll-view.content-width;
    in-out property <length> content-height <=> scroll-view.content-height;
    in-out property <string> text <=> text-input.text;

    callback edited(text: string);
    callback key-pressed(event: KeyEvent) -> EventResult;
    callback key-released(event: KeyEvent) -> EventResult;

    public function set-selection-offsets(anchor: int, focus: int) { text-input.set-selection-offsets(anchor, focus); }
    public function select-all() { text-input.select-all(); }
    public function clear-selection() { text-input.clear-selection(); }
    public function cut() { text-input.cut(); }
    public function copy() { text-input.copy(); }
    public function paste() { text-input.paste(); }
    public function undo() { text-input.undo(); }
    public function redo() { text-input.redo(); }

    private property <int> var-state: SipaEditorTheme.detect-variable(SipaEditorTheme.env-revision, root.text);

    accessible-role: AccessibleRole.text-input;
    accessible-enabled: root.enabled;
    accessible-value <=> text;
    accessible-placeholder-text: placeholder-text;
    accessible-read-only: root.read-only;
    accessible-action-set-value(v) => { text = v; edited(v); }
    accessible-action-set-selection-offsets(anchor, focus) => { text-input.set-selection-offsets(anchor, focus); }

    horizontal-stretch: 1;
    vertical-stretch: 1;
    border-radius: 5px;
    border-width: 1px;
    border-color: root.has-focus ? SipaEditorTheme.accent-color : SipaEditorTheme.border-color;
    background: root.enabled ? SipaEditorTheme.surface-color : SipaEditorTheme.surface-color.transparentize(40%);
    forward-focus: text-input;

    Text {
        x: 10px;
        y: 10px;
        width: max(1px, parent.width - 20px);
        text: (root.text == "" && text-input.preedit-text == "") ? root.placeholder-text : "";
        font-size: text-input.font-size;
        font-italic: text-input.font-italic;
        font-family: text-input.font-family;
        color: SipaEditorTheme.muted-color;
        opacity: 0.65;
        overflow: elide;
        horizontal-alignment: root.horizontal-alignment;
        accessible-role: none;
    }

    ContextMenuArea {
        enabled: root.enabled;
        Menu {
            if !root.read-only: MenuItem { title: "Undo"; activated => { text-input.undo(); } }
            if !root.read-only: MenuItem { title: "Redo"; activated => { text-input.redo(); } }
            if !root.read-only: MenuSeparator {}
            if !root.read-only: MenuItem { title: "Cut"; enabled: text-input.has-selection; activated => { text-input.cut(); } }
            MenuItem { title: "Copy"; enabled: text-input.has-selection; activated => { text-input.copy(); } }
            if !root.read-only: MenuItem { title: "Paste"; activated => { text-input.paste(); } }
            MenuItem { title: "Select All"; enabled: !root.text.is-empty; activated => { text-input.select-all(); } }
        }

        scroll-view := SipaStdScrollView {
            x: 10px;
            y: 10px;
            width: max(1px, parent.width - 20px);
            height: max(1px, parent.height - 20px);
            content-width: root.wrap == TextWrap.no-wrap ? max(self.visible-width, text-input.preferred-width) : self.visible-width;
            content-height: max(self.visible-height, text-input.preferred-height);

            text-input := TextInput {
                single-line: false;
                wrap: word-wrap;
                enabled: root.enabled;
                selection-background-color: SipaStdPalette.selection-background;
                selection-foreground-color: SipaStdPalette.selection-foreground;
                color: !root.enabled
                    ? SipaStdPalette.foreground.transparentize(50%)
                    : root.var-state == 1
                        ? SipaEditorTheme.var-resolved-color
                        : root.var-state == 2
                            ? SipaEditorTheme.var-unresolved-color
                            : SipaStdPalette.foreground;
                page-height: scroll-view.visible-height;
                accessible-role: none;

                edited => { root.edited(self.text); }
                key-pressed(event) => { root.key-pressed(event) }
                key-released(event) => { root.key-released(event) }
                cursor-position-changed(cpos) => {
                    if cpos.x + root.content-x < 0px {
                        root.content-x = min(0px, max(parent.visible-width - self.width, -cpos.x));
                    } else if cpos.x + root.content-x > parent.visible-width {
                        root.content-x = min(0px, max(parent.visible-width - self.width, parent.visible-width - cpos.x));
                    }
                    if cpos.y + root.content-y < 0px {
                        root.content-y = min(parent.visible-height - cpos.y - 20px, max(parent.visible-height - self.height, -cpos.y));
                    } else if cpos.y + root.content-y > parent.visible-height - 20px {
                        root.content-y = min(0px, max(parent.visible-height - self.height, parent.visible-height - cpos.y - 20px));
                    }
                }
            }
        }
    }
}
"#;

pub(crate) fn inject_var_inputs(source: &str) -> String {
    let mut replaced_line_edit = false;
    let mut replaced_text_edit = false;
    let mut imports = String::from(
        "import { Palette as SipaStdPalette, ScrollView as SipaStdScrollView } from \"std-widgets.slint\";\n",
    );
    let mut body = String::with_capacity(source.len() + 64);
    let mut in_exported_component = false;
    let mut primary_tagged = false;
    let mut conditional_indent = None;
    for line in source.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("import ") && trimmed.ends_with(';') {
            if trimmed.ends_with("from \"std-widgets.slint\";")
                && let (Some(open), Some(close)) = (trimmed.find('{'), trimmed.find('}'))
                && open < close
            {
                let mut kept = Vec::new();
                for item in trimmed[open + 1..close].split(',') {
                    let sym = item.trim();
                    if sym == "LineEdit" {
                        replaced_line_edit = true;
                    } else if sym == "TextEdit" {
                        replaced_text_edit = true;
                    } else if !sym.is_empty() {
                        kept.push(sym);
                    }
                }
                if !kept.is_empty() {
                    imports.push_str("import { ");
                    imports.push_str(&kept.join(", "));
                    imports.push_str(" } from \"std-widgets.slint\";\n");
                }
            } else {
                imports.push_str(line);
                imports.push('\n');
            }
            continue;
        }
        if trimmed.starts_with("export component ") {
            in_exported_component = true;
        } else if trimmed.starts_with("component ") {
            in_exported_component = false;
        }
        let indent = line.len() - line.trim_start().len();
        let input = trimmed.split_once("LineEdit {").filter(|(prefix, _)| {
            let prefix = prefix.trim_end();
            prefix.is_empty()
                || (prefix.starts_with("if ") && prefix.ends_with(':'))
                || prefix.strip_suffix(":=").is_some_and(|name| {
                    let name = name.trim();
                    !name.is_empty()
                        && name != "title"
                        && name.bytes().all(|ch| ch.is_ascii_alphanumeric() || ch == b'-' || ch == b'_')
                })
        });
        let is_conditional = trimmed.starts_with("if ");
        if conditional_indent.is_some_and(|first| indent <= first)
            && trimmed != "}"
            && !trimmed.is_empty()
            && !(input.is_some() && is_conditional)
        {
            conditional_indent = None;
        }
        if in_exported_component
            && replaced_line_edit
            && let Some((prefix, _)) = input
            && (!primary_tagged || (is_conditional && conditional_indent == Some(indent)))
        {
            if !primary_tagged && is_conditional {
                conditional_indent = Some(indent);
            }
            primary_tagged = true;
            let split_at = indent + prefix.len() + "LineEdit {".len();
            body.push_str(&line[..split_at]);
            body.push_str(" sipa-primary-url: true;");
            body.push_str(&line[split_at..]);
            body.push('\n');
            continue;
        }
        body.push_str(line);
        body.push('\n');
    }
    let mut rewritten = String::with_capacity(imports.len() + body.len() + 4096);
    rewritten.push_str(&imports);
    rewritten.push_str(WIDGET_THEME);
    if replaced_line_edit {
        rewritten.push_str(VAR_LINE_EDIT);
    }
    if replaced_text_edit {
        rewritten.push_str(VAR_TEXT_EDIT);
    }
    rewritten.push_str(&body);
    rewritten
}

pub(crate) fn bind_editor_theme(
    ui: &AppWindow,
    editor: &ComponentInstance,
    last_focus_rev: &Cell<i32>,
) {
    let weak_ui = ui.as_weak();
    let _ = editor.set_global_callback("SipaEditorTheme", "detect-variable", move |args| {
        if let (Some(ui), [Value::Number(rev), Value::String(text)]) = (weak_ui.upgrade(), args) {
            return Value::Number(ui.invoke_detect_env_variable(*rev as i32, text.clone()) as f64);
        }
        Value::Number(0.0)
    });
    last_focus_rev.set(ui.get_focus_url_revision());
    sync_editor_theme(ui, editor, last_focus_rev);
}

pub(crate) fn sync_editor_theme(
    ui: &AppWindow,
    editor: &ComponentInstance,
    last_focus_rev: &Cell<i32>,
) {
    let dark = matches!(ui.get_pref_theme_mode().as_str(), "Dark" | "Midnight");
    let resolved_color = if dark {
        slint::Color::from_rgb_u8(0x34, 0xd3, 0x99)
    } else {
        slint::Color::from_rgb_u8(0x05, 0x96, 0x69)
    };
    let unresolved_color = if dark {
        slint::Color::from_rgb_u8(0xf5, 0x9e, 0x0b)
    } else {
        slint::Color::from_rgb_u8(0xd9, 0x77, 0x06)
    };
    for (prop, val) in [
        ("mode", Value::Number(if dark { 1.0 } else { 0.0 })),
        ("env-revision", Value::Number(ui.get_env_revision() as f64)),
        ("surface-color", Value::from(ui.get_plugin_theme_surface_alt())),
        ("border-color", Value::from(ui.get_plugin_theme_border())),
        ("accent-color", Value::from(ui.get_plugin_theme_accent())),
        ("muted-color", Value::from(ui.get_plugin_theme_text_muted())),
        ("var-resolved-color", Value::from(resolved_color)),
        ("var-unresolved-color", Value::from(unresolved_color)),
    ] {
        let _ = editor.set_global_property("SipaEditorTheme", prop, val);
    }
    let focus_rev = ui.get_focus_url_revision();
    if focus_rev != last_focus_rev.get() {
        last_focus_rev.set(focus_rev);
        let _ = editor.set_global_property(
            "SipaEditorTheme",
            "focus-url-revision",
            Value::Number(focus_rev as f64),
        );
    }
}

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
    let mut compiler = Compiler::default();
    compiler.set_edition((1, 19));
    let component = compile_editor(compiler, definition, assets.0.join("editor.slint"))?;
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
            last_focus_rev: Cell::new(0),
            plugin: plugin.clone(),
            runtime: runtime.clone(),
        });
        bind_editor_theme(&ui, &instance, &session.last_focus_rev);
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

pub(crate) fn compile_editor(
    compiler: Compiler,
    definition: &PluginUiDefinition,
    path: std::path::PathBuf,
) -> Result<ComponentDefinition, String> {
    let name = definition.component_name();
    let source = definition.slint_source();
    let enhanced = futures_lite::future::block_on(
        compiler.build_from_source(inject_var_inputs(source), path.clone()),
    );
    if let Some(component) = enhanced.component(name) {
        return Ok(component);
    }
    let original =
        futures_lite::future::block_on(compiler.build_from_source(source.to_owned(), path));
    original.component(name).ok_or_else(|| {
        let diagnostics = original
            .diagnostics()
            .map(|diagnostic| diagnostic.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        if diagnostics.is_empty() {
            format!("Plugin editor {name} was not exported.")
        } else {
            diagnostics
        }
    })
}

struct EditorSession {
    state: RefCell<EditorState>,
    models: RefCell<BTreeMap<String, Rc<VecModel<Value>>>>,
    updating: Cell<bool>,
    last_focus_rev: Cell<i32>,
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
        sync_editor_theme(ui, editor, &self.last_focus_rev);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn injected_var_inputs_compile_with_std_widgets_imports() {
        let plugin_slint = r#"
import { Button, ComboBox, LineEdit, ScrollView, TextEdit } from "std-widgets.slint";
export component DemoEditor inherits Rectangle {
    in-out property <string> url: "{{BASE_URL}}/health";
    in-out property <string> body: "{\"host\": \"{{BASE_URL}}\"}";
    VerticalLayout {
        LineEdit { text <=> root.url; placeholder-text: "URL"; }
        TextEdit { text <=> root.body; placeholder-text: "Body"; }
    }
}
"#;
        let rewritten = inject_var_inputs(plugin_slint);
        let mut compiler = Compiler::default();
        compiler.set_edition((1, 19));
        let compiled = futures_lite::future::block_on(
            compiler.build_from_source(rewritten, PathBuf::from("demo.slint")),
        );
        assert!(
            compiled.component("DemoEditor").is_some(),
            "{:?}",
            compiled.diagnostics().collect::<Vec<_>>()
        );
    }
}
