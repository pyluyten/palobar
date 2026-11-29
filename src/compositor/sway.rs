use super::{
    Action, Compositor, Configuration, Error, Event, EventFuture, EventHandler, KeyboardLayouts,
    Kind, LogicalOutput, Output, OutputMode, OutputSetting, Result, Window, WindowId, Workspace,
    WorkspaceId,
};
use gtk::prelude::*;
use gtk::{gio, glib};
use serde::{de::DeserializeOwned, Deserialize};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

const MAGIC: &[u8; 6] = b"i3-ipc";
const HEADER_LEN: usize = 14;
const MAX_PAYLOAD: usize = 8 * 1024 * 1024;
const RUN_COMMAND: u32 = 0;
const GET_WORKSPACES: u32 = 1;
const SUBSCRIBE: u32 = 2;
const GET_OUTPUTS: u32 = 3;
const GET_TREE: u32 = 4;
const GET_VERSION: u32 = 7;
const GET_CONFIG: u32 = 9;
const GET_INPUTS: u32 = 100;
const WORKSPACE_EVENT: u32 = 1 << 31;
const WINDOW_EVENT: u32 = WORKSPACE_EVENT | 3;

#[derive(Clone)]
pub(super) struct Sway {
    socket: PathBuf,
}

#[derive(Deserialize)]
struct SwayWorkspace {
    id: u64,
    num: i64,
    name: String,
    output: String,
    visible: bool,
    focused: bool,
    urgent: bool,
}

#[derive(Deserialize)]
struct SwayOutput {
    name: String,
    model: Option<String>,
    active: bool,
    scale: Option<f64>,
    rect: Option<OutputRect>,
    modes: Vec<SwayMode>,
    current_mode: Option<SwayMode>,
}

#[derive(Deserialize)]
struct OutputRect {
    width: u32,
    height: u32,
}

#[derive(Deserialize, PartialEq, Eq)]
struct SwayMode {
    width: u32,
    height: u32,
    refresh: u32,
}

impl From<SwayOutput> for Output {
    fn from(mut output: SwayOutput) -> Self {
        let mut is_custom_mode = false;
        let current_mode = output.current_mode.filter(|_| output.active).map(|mode| {
            output
                .modes
                .iter()
                .position(|item| *item == mode)
                .unwrap_or_else(|| {
                    is_custom_mode = true;
                    output.modes.push(mode);
                    output.modes.len() - 1
                })
        });
        let logical = output
            .rect
            .zip(output.scale)
            .filter(|(_, scale)| output.active && *scale > 0.0)
            .map(|(rect, scale)| LogicalOutput {
                width: rect.width,
                height: rect.height,
                scale,
            });
        Self {
            name: output.name,
            model: output.model,
            modes: output
                .modes
                .into_iter()
                .map(|mode| OutputMode {
                    width: mode.width,
                    height: mode.height,
                    refresh_rate: mode.refresh,
                })
                .collect(),
            current_mode,
            is_custom_mode,
            logical,
        }
    }
}

#[derive(Deserialize)]
struct SwayInput {
    identifier: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    xkb_layout_names: Vec<String>,
    xkb_active_layout_index: Option<usize>,
}

#[derive(Deserialize)]
struct SwayVersion {
    human_readable: String,
    loaded_config_file_name: Option<PathBuf>,
}

#[derive(Deserialize)]
struct SwayConfig {
    config: String,
}

fn default_config_path() -> Option<PathBuf> {
    let home = glib::home_dir();
    let config_home = glib::user_config_dir();
    [
        home.join(".sway/config"),
        config_home.join("sway/config"),
        home.join(".i3/config"),
        config_home.join("i3/config"),
        PathBuf::from("/etc/sway/config"),
        PathBuf::from("/etc/i3/config"),
    ]
    .into_iter()
    .find(|path| path.is_file())
}

#[derive(Deserialize)]
struct TreeNode {
    id: u64,
    #[serde(rename = "type")]
    kind: String,
    name: Option<String>,
    app_id: Option<String>,
    pid: Option<u32>,
    window: Option<u32>,
    window_properties: Option<X11Properties>,
    #[serde(default)]
    focused: bool,
    #[serde(default)]
    nodes: Vec<TreeNode>,
    #[serde(default)]
    floating_nodes: Vec<TreeNode>,
}

#[derive(Deserialize)]
struct X11Properties {
    class: Option<String>,
    instance: Option<String>,
}

impl TreeNode {
    fn collect_windows(self, workspace: Option<WorkspaceId>, windows: &mut Vec<Window>) {
        let workspace = if self.kind == "workspace" {
            (self.name.as_deref() != Some("__i3_scratch")).then_some(WorkspaceId(self.id))
        } else {
            workspace
        };
        if matches!(self.kind.as_str(), "con" | "floating_con")
            && (self.pid.is_some() || self.app_id.is_some() || self.window.is_some())
        {
            let app_id = self.app_id.filter(|id| !id.is_empty()).or_else(|| {
                self.window_properties
                    .and_then(|properties| properties.class.or(properties.instance))
            });
            windows.push(Window {
                id: WindowId(self.id),
                workspace_id: workspace,
                app_id,
                title: self.name,
                pid: self.pid.filter(|&pid| pid > 0),
                is_focused: self.focused,
                layout_position: None,
            });
        }
        for child in self.nodes.into_iter().chain(self.floating_nodes) {
            child.collect_windows(workspace, windows);
        }
    }
}

#[derive(Deserialize)]
struct WindowUpdate {
    change: String,
    container: ContainerId,
}

#[derive(Deserialize)]
struct ContainerId {
    id: u64,
}

#[derive(Deserialize)]
struct Reply {
    success: bool,
    error: Option<String>,
}

impl Reply {
    fn check(self) -> Result<()> {
        if self.success {
            Ok(())
        } else {
            Err(Error::Request(
                self.error
                    .unwrap_or_else(|| "Sway rejected the request.".into()),
            ))
        }
    }
}

fn unsupported(feature: &'static str) -> Error {
    Error::Unsupported(Kind::Sway, feature)
}

fn ipc_error(error: impl std::fmt::Display) -> Error {
    Error::Request(format!("Sway IPC: {error}"))
}

fn frame(kind: u32, payload: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(HEADER_LEN + payload.len());
    bytes.extend(MAGIC);
    bytes.extend((payload.len() as u32).to_ne_bytes());
    bytes.extend(kind.to_ne_bytes());
    bytes.extend(payload);
    bytes
}

fn header(bytes: &[u8]) -> Result<(u32, usize)> {
    if bytes.len() != HEADER_LEN || &bytes[..6] != MAGIC {
        return Err(ipc_error("Invalid message header"));
    }
    let length = u32::from_ne_bytes(bytes[6..10].try_into().unwrap()) as usize;
    if length > MAX_PAYLOAD {
        return Err(ipc_error("Message exceeds the size limit"));
    }
    Ok((
        u32::from_ne_bytes(bytes[10..14].try_into().unwrap()),
        length,
    ))
}

fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(ipc_error)
}

fn name_argument(name: &str) -> Result<String> {
    // Keep user-provided names within one literal Sway command argument.
    if name.is_empty()
        || name.chars().any(char::is_control)
        || name.contains(['"', '\'', '\\', '$', ';', ','])
    {
        return Err(Error::Request(
            "This workspace name contains characters Palobar cannot send safely to Sway.".into(),
        ));
    }
    Ok(format!("\"{name}\""))
}

pub(super) fn cursor_command(theme: &str, size: u32) -> Result<String> {
    let theme = name_argument(theme).map_err(|_| {
        Error::Request("This cursor theme name cannot be sent safely to Sway.".into())
    })?;
    Ok(format!("seat seat0 xcursor_theme {theme} {size}"))
}

async fn read_bytes(input: &gio::InputStream, length: usize) -> Result<Vec<u8>> {
    let (bytes, read, error) = input
        .read_all_future(vec![0; length], glib::Priority::DEFAULT)
        .await
        .map_err(|(_, error)| ipc_error(error))?;
    if let Some(error) = error {
        return Err(ipc_error(error));
    }
    if read != length {
        return Err(ipc_error("Socket closed during a reply"));
    }
    Ok(bytes)
}

async fn read_frame(input: &gio::InputStream) -> Result<(u32, Vec<u8>)> {
    let (kind, length) = header(&read_bytes(input, HEADER_LEN).await?)?;
    Ok((kind, read_bytes(input, length).await?))
}

fn read_reply<T: DeserializeOwned>(
    stream: &mut UnixStream,
    kind: u32,
    allow_disconnect: bool,
) -> Result<Option<T>> {
    let mut bytes = [0; HEADER_LEN];
    let start = if allow_disconnect {
        match stream.read(&mut bytes[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => 1,
            Err(error) => return Err(ipc_error(error)),
        }
    } else {
        0
    };
    stream.read_exact(&mut bytes[start..]).map_err(ipc_error)?;
    let (reply_kind, length) = header(&bytes)?;
    if reply_kind != kind {
        return Err(ipc_error("Unexpected reply type"));
    }
    let mut payload = vec![0; length];
    stream.read_exact(&mut payload).map_err(ipc_error)?;
    decode(&payload).map(Some)
}

fn check_command_replies(replies: Vec<Reply>) -> Result<()> {
    if replies.is_empty() {
        return Err(ipc_error("Missing command result"));
    }
    replies.into_iter().try_for_each(Reply::check)
}

impl Sway {
    pub(super) fn new(socket: PathBuf) -> Self {
        Self { socket }
    }

    fn request<T: DeserializeOwned>(&self, kind: u32, payload: &[u8]) -> Result<T> {
        let mut stream = self.send(kind, payload)?;
        read_reply(&mut stream, kind, false)?.ok_or_else(|| ipc_error("Missing reply"))
    }

    fn send(&self, kind: u32, payload: &[u8]) -> Result<UnixStream> {
        let mut stream = UnixStream::connect(&self.socket).map_err(ipc_error)?;
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .map_err(ipc_error)?;
        stream
            .set_write_timeout(Some(Duration::from_secs(3)))
            .map_err(ipc_error)?;
        stream.write_all(&frame(kind, payload)).map_err(ipc_error)?;
        Ok(stream)
    }

    fn log_out(&self) -> Result<()> {
        let mut stream = self.send(RUN_COMMAND, b"exit")?;
        // Sway can close IPC as it exits, before sending a command reply.
        if let Some(replies) = read_reply::<Vec<Reply>>(&mut stream, RUN_COMMAND, true)? {
            check_command_replies(replies)?;
        }
        Ok(())
    }

    fn keyboards(&self) -> Result<Vec<SwayInput>> {
        let mut inputs: Vec<SwayInput> = self.request(GET_INPUTS, b"")?;
        inputs.retain(|input| input.kind == "keyboard" && !input.xkb_layout_names.is_empty());
        // Use the most complete layout list, with a stable tie-breaker across queries.
        inputs.sort_unstable_by(|a, b| {
            b.xkb_layout_names
                .len()
                .cmp(&a.xkb_layout_names.len())
                .then_with(|| a.identifier.cmp(&b.identifier))
        });
        Ok(inputs)
    }

    fn switch_keyboard_layout(&self, index: usize) -> Result<()> {
        let keyboards = self.keyboards()?;
        let reference = keyboards
            .first()
            .ok_or_else(|| Error::Request("Sway did not report any keyboard layouts.".into()))?;
        let name = reference
            .xkb_layout_names
            .get(index)
            .ok_or_else(|| Error::Request("This keyboard layout is no longer available.".into()))?;
        let mut commands = Vec::new();
        for keyboard in &keyboards {
            let target = if keyboard.xkb_layout_names == reference.xkb_layout_names {
                Some(index)
            } else {
                keyboard
                    .xkb_layout_names
                    .iter()
                    .position(|layout| layout == name)
            };
            if let Some(target) = target {
                let identifier = name_argument(&keyboard.identifier).map_err(|_| {
                    Error::Request("This keyboard identifier cannot be sent safely to Sway.".into())
                })?;
                commands.push(format!("input {identifier} xkb_switch_layout {target}"));
            }
        }
        commands.dedup();
        self.command(&commands.join("; "))
    }

    fn workspace_name(&self, id: WorkspaceId) -> Result<String> {
        let workspaces: Vec<SwayWorkspace> = self.request(GET_WORKSPACES, b"")?;
        workspaces
            .into_iter()
            .find(|workspace| workspace.id == id.0)
            .map(|workspace| workspace.name)
            .ok_or_else(|| Error::Request("This Sway workspace no longer exists.".into()))
    }

    fn workspace_argument(&self, id: WorkspaceId) -> Result<String> {
        let name = self.workspace_name(id)?;
        if special_name(&name) {
            return Err(Error::Request(
                "Sway treats this workspace name as a navigation command.".into(),
            ));
        }
        name_argument(&name)
    }

    fn command(&self, command: &str) -> Result<()> {
        let replies: Vec<Reply> = self.request(RUN_COMMAND, command.as_bytes())?;
        check_command_replies(replies)
    }

    async fn publish_workspaces(&self, handler: &EventHandler) -> Result<()> {
        let backend = self.clone();
        let workspaces = gio::spawn_blocking(move || backend.workspaces())
            .await
            .map_err(|_| ipc_error("Workspace worker failed"))??;
        handler(Event::Workspaces(workspaces));
        Ok(())
    }

    async fn publish_windows(&self, handler: &EventHandler) -> Result<()> {
        let backend = self.clone();
        let windows = gio::spawn_blocking(move || backend.windows())
            .await
            .map_err(|_| ipc_error("Window worker failed"))??;
        handler(Event::Windows(windows));
        Ok(())
    }
}

impl Compositor for Sway {
    fn set_cursor_theme(&self, theme: &str, size: u32) -> Result<()> {
        self.command(&cursor_command(theme, size)?)
    }

    fn workspaces(&self) -> Result<Vec<Workspace>> {
        let workspaces: Vec<SwayWorkspace> = self.request(GET_WORKSPACES, b"")?;
        Ok(workspaces
            .into_iter()
            .map(|workspace| Workspace {
                id: WorkspaceId(workspace.id),
                idx: u64::try_from(workspace.num).unwrap_or(u64::MAX),
                name: Some(workspace.name),
                output: Some(workspace.output),
                is_active: workspace.visible,
                is_focused: workspace.focused,
                is_urgent: workspace.urgent,
                can_clear_name: false,
            })
            .collect())
    }

    fn windows(&self) -> Result<Vec<Window>> {
        let root: TreeNode = self.request(GET_TREE, b"")?;
        let mut windows = Vec::new();
        root.collect_windows(None, &mut windows);
        Ok(windows)
    }

    fn outputs(&self) -> Result<BTreeMap<String, Output>> {
        let outputs: Vec<SwayOutput> = self.request(GET_OUTPUTS, b"")?;
        Ok(outputs
            .into_iter()
            .map(|output| (output.name.clone(), output.into()))
            .collect())
    }

    fn set_output(&self, output: &OsStr, setting: OutputSetting, value: &OsStr) -> Result<()> {
        let output = output
            .to_str()
            .filter(|name| *name != "*")
            .and_then(|name| name_argument(name).ok())
            .ok_or_else(|| Error::Request("Invalid Sway output name.".into()))?;
        let value = value.to_str().unwrap_or_default();
        let argument = match setting {
            OutputSetting::Mode => {
                let (dimensions, refresh) = value.split_once('@').unwrap_or((value, ""));
                let valid_dimensions = dimensions.split_once('x').is_some_and(|(width, height)| {
                    [width, height].into_iter().all(|part| {
                        part.bytes().all(|byte| byte.is_ascii_digit())
                            && part.parse::<u32>().is_ok_and(|value| value > 0)
                    })
                });
                if !valid_dimensions || (!refresh.is_empty() && !valid_decimal(refresh)) {
                    return Err(Error::Request("Invalid Sway output mode.".into()));
                }
                if refresh.is_empty() || refresh.parse::<f64>() == Ok(0.0) {
                    format!("mode {dimensions}")
                } else {
                    format!("mode {dimensions}@{refresh}Hz")
                }
            }
            OutputSetting::Scale => {
                if !valid_decimal(value) || value.parse::<f64>() == Ok(0.0) {
                    return Err(Error::Request("Invalid Sway output scale.".into()));
                }
                format!("scale {value}")
            }
        };
        self.command(&format!("output {output} {argument}"))
    }

    fn keyboard_layouts(&self) -> Result<KeyboardLayouts> {
        Ok(self.keyboards()?.into_iter().next().map_or(
            KeyboardLayouts {
                names: Vec::new(),
                current_idx: 0,
            },
            |keyboard| KeyboardLayouts {
                names: keyboard.xkb_layout_names,
                current_idx: keyboard.xkb_active_layout_index.unwrap_or(usize::MAX),
            },
        ))
    }

    fn configuration(&self) -> Result<Configuration> {
        let config: SwayConfig = self.request(GET_CONFIG, b"")?;
        let path = self
            .request::<SwayVersion>(GET_VERSION, b"")
            .ok()
            .and_then(|version| version.loaded_config_file_name)
            .filter(|path| !path.as_os_str().is_empty())
            .or_else(default_config_path);
        Ok(Configuration {
            contents: config.config,
            path,
            syntax: None,
            valid: None,
        })
    }

    fn version(&self) -> Result<String> {
        let version: SwayVersion = self.request(GET_VERSION, b"")?;
        Ok(version.human_readable)
    }

    fn execute(&self, action: Action) -> Result<()> {
        match action {
            Action::LogOut => self.log_out(),
            Action::SetOutputPower(true) => self.command("output * power on"),
            Action::SetOutputPower(false) => self.command("output * power off"),
            Action::FocusWorkspace(id) => self.command(&format!(
                "workspace --no-auto-back-and-forth {}",
                self.workspace_argument(id)?
            )),
            Action::FocusWindow(id) => self.command(&format!("[con_id={}] focus", id.0)),
            Action::CloseWindow(id) => self.command(&format!("[con_id={}] kill", id.0)),
            Action::MoveWindowToWorkspace(id, workspace) => self.command(&format!(
                "[con_id={}] move container to workspace {}",
                id.0,
                self.workspace_argument(workspace)?
            )),
            Action::SwitchKeyboardLayout(index) => self.switch_keyboard_layout(index),
            Action::PreviousWorkspace => self.command("workspace prev"),
            Action::NextWorkspace => self.command("workspace next"),
            Action::SetWorkspaceName(id, Some(name)) => {
                let old = self.workspace_name(id)?;
                if ["to", "number"]
                    .iter()
                    .any(|word| old.eq_ignore_ascii_case(word))
                {
                    return Err(Error::Request(
                        "Sway treats the existing workspace name as a rename keyword.".into(),
                    ));
                }
                let old = name_argument(&old)?;
                let new = name_argument(&name)?;
                self.command(&format!("rename workspace {old} to {new}"))
            }
            _ => Err(unsupported("this action")),
        }
    }

    fn events(&self, handler: EventHandler) -> EventFuture {
        let backend = self.clone();
        Box::pin(async move {
            let client = gio::SocketClient::new();
            client.set_enable_proxy(false);
            let stream = client
                .connect_future(&gio::UnixSocketAddress::new(&backend.socket))
                .await
                .map_err(ipc_error)?;
            let output = stream.output_stream();
            let (_, _, error) = output
                .write_all_future(
                    frame(SUBSCRIBE, br#"["workspace","window"]"#),
                    glib::Priority::DEFAULT,
                )
                .await
                .map_err(|(_, error)| ipc_error(error))?;
            if let Some(error) = error {
                return Err(ipc_error(error));
            }
            let input = stream.input_stream();
            let (kind, response) = read_frame(&input).await?;
            if kind != SUBSCRIBE {
                return Err(ipc_error("Unexpected subscription reply"));
            }
            decode::<Reply>(&response)?.check()?;
            backend.publish_workspaces(&handler).await?;
            backend.publish_windows(&handler).await?;
            loop {
                let (kind, payload) = read_frame(&input).await?;
                match kind {
                    WORKSPACE_EVENT => {
                        backend.publish_workspaces(&handler).await?;
                        backend.publish_windows(&handler).await?;
                    }
                    WINDOW_EVENT => {
                        if let Ok(update) = decode::<WindowUpdate>(&payload) {
                            if update.change == "close" {
                                handler(Event::WindowClosed(WindowId(update.container.id)));
                            }
                        }
                        backend.publish_windows(&handler).await?;
                    }
                    _ => {}
                }
            }
        })
    }
}

fn valid_decimal(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_digit() || byte == b'.')
        && value.parse::<f64>().is_ok_and(f64::is_finite)
}

fn special_name(name: &str) -> bool {
    [
        "next",
        "prev",
        "next_on_output",
        "prev_on_output",
        "back_and_forth",
        "current",
        "number",
    ]
    .iter()
    .any(|word| name.eq_ignore_ascii_case(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_names_are_single_literal_arguments() {
        assert_eq!(name_argument("2: Writing").unwrap(), "\"2: Writing\"");
        for name in [
            "",
            "one; two",
            "one, two",
            "one\"two",
            "one\\two",
            "$workspace",
            "one\ntwo",
        ] {
            assert!(name_argument(name).is_err(), "{name:?}");
        }
    }
}
