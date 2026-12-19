use std::{path::PathBuf, rc::Rc, sync::Arc};

use sipa_kernel::WorkspaceManager;
use sipa_plugin_sdk::{
    ClientPlugin, FormSchema, KERNEL_API_VERSION, OperationKind, OperationSpec, PluginCategory,
    PluginError, PluginManifest, PluginRequest, PluginResponse, PluginUiDefinition,
};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Model, PhysicalSize, Rgb8Pixel};

use crate::{AppWindow, init_kernel, logging::LogController, ui_bridge::bind_ui};

struct SoftwarePlatform(Rc<MinimalSoftwareWindow>);

impl Platform for SoftwarePlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

struct ExamplePlugin;

#[async_trait::async_trait]
impl ClientPlugin for ExamplePlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            id: "example.editor".into(),
            name: "Example Editor".into(),
            version: "1.0.0".into(),
            description: String::new(),
            category: PluginCategory::Custom("Example".into()),
            accent_color: "#b084f5".into(),
            capabilities: vec![],
            kernel_api_version: KERNEL_API_VERSION,
            operations: ["first", "second"]
                .map(|id| OperationSpec {
                    id: id.into(),
                    label: id.into(),
                    description: String::new(),
                    kind: OperationKind::RequestResponse,
                    input_schema: FormSchema::default(),
                })
                .into(),
        }
    }

    fn connection_schema(&self) -> FormSchema {
        FormSchema::default()
    }

    fn ui_definition(&self) -> PluginUiDefinition {
        PluginUiDefinition::slint(
            "example.editor",
            "ExampleEditor",
            r#"
            export component ExampleEditor inherits Rectangle {
                in-out property <string> request-json;
                callback request-changed(string);
                Rectangle {
                    x: 12px; y: 12px; width: 180px; height: 40px;
                    background: #389867;
                    Text {
                        text: "Select second operation";
                        color: white;
                        horizontal-alignment: center;
                        vertical-alignment: center;
                    }
                    TouchArea {
                        clicked => {
                            root.request-changed("{\"operation_id\":\"second\",\"connection\":{},\"params\":{}}");
                        }
                    }
                }
            }
        "#,
        )
    }

    async fn execute(&self, _: PluginRequest) -> Result<PluginResponse, PluginError> {
        unreachable!("the visual test saves the request")
    }
}

#[test]
fn visual_request_editors_render_and_external_editor_handles_pointer_input() {
    const WIDTH: usize = 1360;
    const HEIGHT: usize = 860;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
    let ui = AppWindow::new().unwrap();
    let (registry, sessions) = init_kernel();
    registry.register_external(Arc::new(ExamplePlugin)).unwrap();
    let workspaces = Arc::new(WorkspaceManager::in_memory());
    bind_ui(
        &ui,
        registry,
        sessions,
        workspaces.clone(),
        Arc::new(tokio::runtime::Runtime::new().unwrap()),
        LogController::init_global(),
        sipa_kernel::PluginManager::new("unused-visual-test-plugins"),
    );
    ui.show().unwrap();
    window.set_size(PhysicalSize::new(WIDTH as u32, HEIGHT as u32));

    let mut pixels = vec![Rgb8Pixel::default(); WIDTH * HEIGHT];
    let active_tab_width = |pixels: &[Rgb8Pixel]| {
        let tab = ui
            .get_tabs()
            .row_data(ui.get_active_tab_index() as usize)
            .unwrap();
        pixels[WIDTH..2 * WIDTH]
            .iter()
            .filter(|p| {
                (p.r, p.g, p.b)
                    == (
                        tab.badge_color.red(),
                        tab.badge_color.green(),
                        tab.badge_color.blue(),
                    )
            })
            .count()
    };
    window.request_redraw();
    assert!(window.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, WIDTH);
    }));
    let first_tab_width = active_tab_width(&pixels);
    assert!(
        first_tab_width > 0,
        "the first tab should show its active accent"
    );

    let name = "external";
    {
        ui.invoke_new_tab_for_plugin(0);
        window.request_redraw();
        assert!(window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, WIDTH);
        }));
        assert_eq!(
            active_tab_width(&pixels),
            first_tab_width,
            "{name} tab width"
        );
        assert!(
            pixels.iter().any(|pixel| *pixel != pixels[0]),
            "{name} rendered a blank window"
        );
        if let Some(path) = std::env::var_os("SIPA_VISUAL_ARTIFACTS").map(PathBuf::from) {
            std::fs::create_dir_all(&path).unwrap();
            let file = std::fs::File::create(path.join(format!("{name}.png"))).unwrap();
            let mut encoder = png::Encoder::new(file, WIDTH as u32, HEIGHT as u32);
            encoder.set_color(png::ColorType::Rgb);
            let bytes: Vec<_> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&bytes)
                .unwrap();
        }
    }

    assert!(
        ui.get_external_editor_error().is_empty(),
        "{}",
        ui.get_external_editor_error()
    );
    let pixel = pixels
        .iter()
        .position(|p| [p.r, p.g, p.b] == [0x38, 0x98, 0x67])
        .expect("external editor button should render inside the app");
    let position = LogicalPosition::new((pixel % WIDTH + 5) as f32, (pixel / WIDTH + 5) as f32);
    for event in [
        WindowEvent::PointerPressed {
            position,
            button: PointerEventButton::Left,
        },
        WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Left,
        },
    ] {
        ui.window().dispatch_event(event);
    }
    ui.invoke_save_current_request();
    let workspace = workspaces
        .get_workspace(workspaces.list_workspaces()[0].id)
        .unwrap();
    assert!(
        workspace
            .collections
            .iter()
            .flat_map(|collection| &collection.requests)
            .any(|saved| saved.plugin_id == "example.editor"
                && saved.request.operation_id == "second")
    );
}
