use super::{
    Action, Compositor, Error, Event, EventFuture, EventHandler, Result, Window, WindowId,
    Workspace, WorkspaceId,
};
use super::{Configuration, KeyboardLayouts, LogicalOutput, Output, OutputMode, OutputSetting};
use gtk::gio;
use gtk::prelude::*;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

pub(crate) struct Niri {
    socket: PathBuf,
}

impl Niri {
    pub(super) fn new(socket: PathBuf) -> Self {
        Self { socket }
    }

    fn request(&self, message: Value) -> Result<Value> {
        self.request_with_timeout(message, Some(Duration::from_secs(3)))
    }

    fn request_with_timeout(&self, message: Value, timeout: Option<Duration>) -> Result<Value> {
        let request = || -> std::result::Result<String, Box<dyn std::error::Error>> {
            let mut stream = UnixStream::connect(&self.socket)?;
            stream.set_read_timeout(timeout)?;
            stream.set_write_timeout(Some(Duration::from_secs(3)))?;
            serde_json::to_writer(&mut stream, &message)?;
            stream.write_all(b"\n")?;
            let mut reply = String::new();
            BufReader::new(stream).read_line(&mut reply)?;
            Ok(reply)
        };
        let reply = request().map_err(|error| Error::Request(error.to_string()))?;
        parse_reply(reply.as_bytes())
    }
}

fn parse_reply(bytes: &[u8]) -> Result<Value> {
    let mut reply: Value =
        serde_json::from_slice(bytes).map_err(|error| Error::Request(error.to_string()))?;
    if let Some(value) = reply.get_mut("Ok") {
        Ok(value.take())
    } else {
        Err(Error::Request(
            reply["Err"]
                .as_str()
                .unwrap_or("Niri rejected the request")
                .to_owned(),
        ))
    }
}

#[derive(Deserialize)]
struct NiriWorkspace {
    id: u64,
    idx: u64,
    name: Option<String>,
    output: Option<String>,
    #[serde(default)]
    is_active: bool,
    #[serde(default)]
    is_focused: bool,
    #[serde(default)]
    is_urgent: bool,
}

impl From<NiriWorkspace> for Workspace {
    fn from(workspace: NiriWorkspace) -> Self {
        Self {
            id: WorkspaceId(workspace.id),
            idx: workspace.idx,
            name: workspace.name,
            output: workspace.output,
            is_active: workspace.is_active,
            is_focused: workspace.is_focused,
            is_urgent: workspace.is_urgent,
            can_clear_name: true,
        }
    }
}

#[derive(Deserialize)]
struct NiriWindow {
    id: u64,
    workspace_id: Option<u64>,
    app_id: Option<String>,
    title: Option<String>,
    pid: Option<u32>,
    #[serde(default)]
    is_focused: bool,
    layout: Option<Layout>,
}

#[derive(Deserialize)]
struct Layout {
    pos_in_scrolling_layout: Option<(u64, u64)>,
}

impl From<NiriWindow> for Window {
    fn from(window: NiriWindow) -> Self {
        Self {
            id: WindowId(window.id),
            workspace_id: window.workspace_id.map(WorkspaceId),
            app_id: window.app_id,
            title: window.title,
            pid: window.pid,
            is_focused: window.is_focused,
            layout_position: window
                .layout
                .and_then(|layout| layout.pos_in_scrolling_layout),
        }
    }
}

#[derive(Deserialize)]
enum NiriEvent {
    WorkspacesChanged { workspaces: Vec<NiriWorkspace> },
    WorkspaceActivated { id: u64, focused: bool },
    WindowsChanged { windows: Vec<NiriWindow> },
    WindowOpenedOrChanged { window: NiriWindow },
    WindowClosed { id: u64 },
    WindowFocusChanged { id: Option<u64> },
    OverviewOpenedOrClosed { is_open: bool },
}

impl From<NiriEvent> for Event {
    fn from(event: NiriEvent) -> Self {
        match event {
            NiriEvent::WorkspacesChanged { workspaces } => {
                Self::Workspaces(workspaces.into_iter().map(Into::into).collect())
            }
            NiriEvent::WorkspaceActivated { id, focused } => Self::WorkspaceActivated {
                id: WorkspaceId(id),
                focused,
            },
            NiriEvent::WindowsChanged { windows } => {
                Self::Windows(windows.into_iter().map(Into::into).collect())
            }
            NiriEvent::WindowOpenedOrChanged { window } => Self::WindowChanged(window.into()),
            NiriEvent::WindowClosed { id } => Self::WindowClosed(WindowId(id)),
            NiriEvent::WindowFocusChanged { id } => Self::WindowFocused(id.map(WindowId)),
            NiriEvent::OverviewOpenedOrClosed { is_open } => Self::Overview(is_open),
        }
    }
}

#[derive(Deserialize)]
struct NiriOutput {
    name: String,
    model: Option<String>,
    modes: Vec<NiriMode>,
    current_mode: Option<usize>,
    #[serde(default)]
    is_custom_mode: bool,
    logical: Option<NiriLogical>,
}

#[derive(Deserialize)]
struct NiriMode {
    width: u32,
    height: u32,
    refresh_rate: u32,
}

#[derive(Deserialize)]
struct NiriLogical {
    width: u32,
    height: u32,
    scale: f64,
}

impl From<NiriOutput> for Output {
    fn from(output: NiriOutput) -> Self {
        Self {
            name: output.name,
            model: output.model,
            modes: output
                .modes
                .into_iter()
                .map(|mode| OutputMode {
                    width: mode.width,
                    height: mode.height,
                    refresh_rate: mode.refresh_rate,
                })
                .collect(),
            current_mode: output.current_mode,
            is_custom_mode: output.is_custom_mode,
            logical: output.logical.map(|logical| LogicalOutput {
                width: logical.width,
                height: logical.height,
                scale: logical.scale,
            }),
        }
    }
}

#[derive(Deserialize)]
struct NiriLayouts {
    names: Vec<String>,
    current_idx: usize,
}

pub(super) fn installed_version() -> Option<String> {
    let output = Command::new("niri").arg("--version").output().ok()?;
    let text = std::str::from_utf8(&output.stdout).ok()?.trim();
    if output.status.success() && !text.is_empty() {
        Some(text.strip_prefix("niri ").unwrap_or(text).to_owned())
    } else {
        None
    }
}

fn action_request(action: Action) -> Value {
    let action = match action {
        Action::FocusWorkspace(id) => json!({"FocusWorkspace": {"reference": {"Id": id.0}}}),
        Action::PreviousWorkspace => json!({"FocusWorkspaceUp": {}}),
        Action::NextWorkspace => json!({"FocusWorkspaceDown": {}}),
        Action::FocusColumnLeft => json!({"FocusColumnLeft": {}}),
        Action::FocusColumnRight => json!({"FocusColumnRight": {}}),
        Action::SwitchKeyboardLayout(index) => {
            json!({"SwitchLayout": {"layout": {"Index": index}}})
        }
        Action::ShowShortcutOverlay => json!({"ShowHotkeyOverlay": {}}),
        Action::OpenScreenshot => json!({"Screenshot": {"show_pointer": true}}),
        Action::ScreenshotWindow(id) => {
            json!({"ScreenshotWindow": {"id": id.0, "write_to_disk": true}})
        }
        Action::ScreenshotScreen => json!({"ScreenshotScreen": {"write_to_disk": true}}),
        Action::LogOut => json!({"Quit": {"skip_confirmation": true}}),
        Action::SetOutputPower(false) => json!({"PowerOffMonitors": {}}),
        Action::SetOutputPower(true) => json!({"PowerOnMonitors": {}}),
        Action::CloseOverview => json!({"CloseOverview": {}}),
        Action::FocusWindow(id) => json!({"FocusWindow": {"id": id.0}}),
        Action::CloseWindow(id) => json!({"CloseWindow": {"id": id.0}}),
        Action::MoveWindowToWorkspace(id, workspace) => json!({
            "MoveWindowToWorkspace": {"window_id": id.0, "reference": {"Id": workspace.0}, "focus": false}
        }),
        Action::SetWorkspaceName(id, Some(name)) => {
            json!({"SetWorkspaceName": {"name": name, "workspace": {"Id": id.0}}})
        }
        Action::SetWorkspaceName(id, None) => {
            json!({"UnsetWorkspaceName": {"reference": {"Id": id.0}}})
        }
    };
    json!({"Action": action})
}

fn decode<T: serde::de::DeserializeOwned>(mut reply: Value, key: &str) -> Result<T> {
    serde_json::from_value(reply[key].take()).map_err(|error| Error::Request(error.to_string()))
}

impl Compositor for Niri {
    fn supports_overview(&self) -> bool {
        true
    }

    fn pick_window(&self) -> Result<Option<WindowId>> {
        #[derive(Deserialize)]
        struct PickedWindow {
            id: u64,
        }

        // The user can take longer than a regular IPC request to click or cancel.
        let reply = self.request_with_timeout(json!("PickWindow"), None)?;
        decode::<Option<PickedWindow>>(reply, "PickedWindow")
            .map(|window| window.map(|window| WindowId(window.id)))
    }

    fn workspaces(&self) -> Result<Vec<Workspace>> {
        let workspaces: Vec<NiriWorkspace> =
            decode(self.request(json!("Workspaces"))?, "Workspaces")?;
        Ok(workspaces.into_iter().map(Into::into).collect())
    }

    fn windows(&self) -> Result<Vec<Window>> {
        let windows: Vec<NiriWindow> = decode(self.request(json!("Windows"))?, "Windows")?;
        Ok(windows.into_iter().map(Into::into).collect())
    }

    fn outputs(&self) -> Result<BTreeMap<String, Output>> {
        let outputs: BTreeMap<String, NiriOutput> =
            decode(self.request(json!("Outputs"))?, "Outputs")?;
        Ok(outputs
            .into_iter()
            .map(|(name, output)| (name, output.into()))
            .collect())
    }

    fn set_output(&self, output: &OsStr, setting: OutputSetting, value: &OsStr) -> Result<()> {
        let setting = match setting {
            OutputSetting::Mode => "mode",
            OutputSetting::Scale => "scale",
        };
        let status = Command::new("niri")
            .args([
                OsStr::new("msg"),
                OsStr::new("output"),
                output,
                OsStr::new(setting),
                value,
            ])
            .stdout(Stdio::null())
            .status()
            .map_err(|error| Error::Request(error.to_string()))?;
        if status.success() {
            Ok(())
        } else {
            Err(Error::Request(format!(
                "Niri rejected the output change ({status})."
            )))
        }
    }

    fn keyboard_layouts(&self) -> Result<KeyboardLayouts> {
        let layouts: NiriLayouts =
            decode(self.request(json!("KeyboardLayouts"))?, "KeyboardLayouts")?;
        Ok(KeyboardLayouts {
            names: layouts.names,
            current_idx: layouts.current_idx,
        })
    }

    fn configuration(&self) -> Result<Configuration> {
        let result = Command::new("niri")
            .arg("validate")
            .output()
            .map_err(|error| Error::Request(format!("Could not run niri validate: {error}")))?;
        let stdout = String::from_utf8_lossy(&result.stdout);
        let stderr = String::from_utf8_lossy(&result.stderr);
        let path = stdout
            .lines()
            .chain(stderr.lines())
            .find_map(|line| {
                let (_, path) = line.split_once("loaded config from \"")?;
                path.strip_suffix('"').map(PathBuf::from)
            })
            .or_else(|| {
                std::env::var_os("NIRI_CONFIG")
                    .filter(|path| !path.is_empty())
                    .map(PathBuf::from)
            })
            .unwrap_or_else(|| gtk::glib::user_config_dir().join("niri/config.kdl"));
        let bytes = std::fs::read(&path).map_err(|error| {
            Error::Request(format!("Could not read {}: {error}", path.display()))
        })?;
        Ok(Configuration {
            contents: String::from_utf8_lossy(&bytes).into_owned(),
            path: Some(path),
            syntax: Some("kdl"),
            valid: Some(result.status.success()),
        })
    }

    fn version(&self) -> Result<String> {
        decode(self.request(json!("Version"))?, "Version")
    }

    fn execute(&self, action: Action) -> Result<()> {
        self.request(action_request(action)).map(drop)
    }

    fn events(&self, handler: EventHandler) -> EventFuture {
        let socket = self.socket.clone();
        Box::pin(async move {
            let client = gio::SocketClient::new();
            client.set_enable_proxy(false);
            let stream = client
                .connect_future(&gio::UnixSocketAddress::new(&socket))
                .await
                .map_err(|error| Error::Request(error.to_string()))?;
            let output = stream.output_stream();
            let (_, _, error) = output
                .write_all_future(b"\"EventStream\"\n".to_vec(), gtk::glib::Priority::DEFAULT)
                .await
                .map_err(|(_, error)| Error::Request(error.to_string()))?;
            if let Some(error) = error {
                return Err(Error::Request(error.to_string()));
            }
            let input = gio::DataInputStream::new(&stream.input_stream());
            let reply = input
                .read_line_future(gtk::glib::Priority::DEFAULT)
                .await
                .map_err(|error| Error::Request(error.to_string()))?
                .ok_or_else(|| {
                    Error::Request("Niri closed the event stream before replying.".into())
                })?;
            parse_reply(&reply)?;
            while let Some(line) = input
                .read_line_future(gtk::glib::Priority::DEFAULT)
                .await
                .map_err(|error| Error::Request(error.to_string()))?
            {
                if let Ok(event) = serde_json::from_slice::<NiriEvent>(&line) {
                    handler(event.into());
                }
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::State;
    use gtk::glib;
    use std::cell::RefCell;
    use std::io;
    use std::os::unix::net::UnixListener;
    use std::rc::Rc;

    #[test]
    fn niri_backend_reads_state_and_sends_typed_actions() {
        let socket =
            std::env::temp_dir().join(format!("palobar-niri-test-{}.sock", std::process::id()));
        let listener = UnixListener::bind(&socket).unwrap();
        let backend = Niri {
            socket: socket.clone(),
        };
        let fixture = std::thread::spawn(move || -> io::Result<()> {
            let replies = [
                (json!("Windows"), concat!(
                    "{\"Ok\":{\"Windows\":[{\"id\":9,\"app_id\":\"org.example.App\",",
                    "\"workspace_id\":7,\"layout\":{\"pos_in_scrolling_layout\":[2,3]}}]}}\n",
                )),
                (json!({"Action": {"FocusWindow": {"id": 9}}}), "{\"Ok\":\"Handled\"}\n"),
                (json!("Outputs"), concat!(
                    r#"{"Ok":{"Outputs":{"DP-1":{"name":"DP-1","model":"Example","modes":[{"width":1920,"height":1080,"refresh_rate":60000}],"current_mode":0,"is_custom_mode":true,"logical":{"width":1280,"height":720,"scale":1.5}}}}}"#,
                    "\n",
                )),
                (json!("KeyboardLayouts"), "{\"Ok\":{\"KeyboardLayouts\":{\"names\":[\"English\",\"French\"],\"current_idx\":1}}}\n"),
                (json!("Version"), "{\"Ok\":{\"Version\":\"26.04\"}}\n"),
                (json!({"Action": {"SwitchLayout": {"layout": {"Index": 0}}}}), "{\"Ok\":\"Handled\"}\n"),
                (json!({"Action": {"ShowHotkeyOverlay": {}}}), "{\"Ok\":\"Handled\"}\n"),
                (json!({"Action": {"Screenshot": {"show_pointer": true}}}), "{\"Ok\":\"Handled\"}\n"),
                (json!("PickWindow"), "{\"Ok\":{\"PickedWindow\":null}}\n"),
                (json!("PickWindow"), "{\"Ok\":{\"PickedWindow\":{\"id\":42}}}\n"),
                (json!({"Action": {"ScreenshotWindow": {"id": 42, "write_to_disk": true}}}), "{\"Ok\":\"Handled\"}\n"),
                (json!({"Action": {"ScreenshotScreen": {"write_to_disk": true}}}), "{\"Ok\":\"Handled\"}\n"),
                (json!({"Action": {"Quit": {"skip_confirmation": true}}}), "{\"Ok\":\"Handled\"}\n"),
                (json!("EventStream"), concat!(
                    "{\"Ok\":\"Handled\"}\n",
                    "{\"WorkspacesChanged\":{\"workspaces\":[{\"id\":7,\"idx\":2,\"output\":\"DP-1\"}]}}\n",
                    "{\"WorkspaceActivated\":{\"id\":7,\"focused\":true}}\n",
                    "{\"OverviewOpenedOrClosed\":{\"is_open\":true}}\n",
                )),
            ];
            for (expected, reply) in replies {
                let (mut stream, _) = listener.accept()?;
                let mut request = String::new();
                BufReader::new(&stream).read_line(&mut request)?;
                assert_eq!(serde_json::from_str::<Value>(&request)?, expected);
                stream.write_all(reply.as_bytes())?;
            }
            Ok(())
        });
        let windows = backend.windows().unwrap();
        assert_eq!(windows[0].workspace_id, Some(WorkspaceId(7)));
        assert_eq!(windows[0].layout_position, Some((2, 3)));
        backend.execute(Action::FocusWindow(windows[0].id)).unwrap();

        let outputs = backend.outputs().unwrap();
        let output = &outputs["DP-1"];
        assert_eq!(output.logical.as_ref().unwrap().scale, 1.5);
        assert_eq!(output.modes[0].refresh_rate, 60000);
        assert!(output.is_custom_mode);
        let layouts = backend.keyboard_layouts().unwrap();
        assert_eq!(layouts.names[layouts.current_idx], "French");
        assert_eq!(backend.version().unwrap(), "26.04");
        backend.execute(Action::SwitchKeyboardLayout(0)).unwrap();
        backend.execute(Action::ShowShortcutOverlay).unwrap();
        backend.execute(Action::OpenScreenshot).unwrap();
        assert_eq!(backend.pick_window().unwrap(), None);
        let picked = backend.pick_window().unwrap().unwrap();
        backend.execute(Action::ScreenshotWindow(picked)).unwrap();
        backend.execute(Action::ScreenshotScreen).unwrap();
        backend.execute(Action::LogOut).unwrap();

        let state = Rc::new(RefCell::new(State::default()));
        let received = state.clone();
        let context = glib::MainContext::new();
        context
            .with_thread_default(|| {
                context.block_on(backend.events(Rc::new(move |event| {
                    received.borrow_mut().apply(event);
                })))
            })
            .unwrap()
            .unwrap();

        fixture.join().unwrap().unwrap();
        std::fs::remove_file(socket).unwrap();
        assert!(state.borrow().overview_open);
        assert_eq!(state.borrow().workspaces[0].id, WorkspaceId(7));
        assert!(state.borrow().workspaces[0].is_active);
        assert!(state.borrow().workspaces[0].is_focused);
    }
}
