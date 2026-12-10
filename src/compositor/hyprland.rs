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

const MAX_REPLY: u64 = 8 * 1024 * 1024;
const MAX_EVENT: usize = 64 * 1024;

#[derive(Clone)]
pub(super) struct Hyprland {
    socket: PathBuf,
}

#[derive(Deserialize)]
struct HyprWorkspace {
    id: Option<i64>,
    name: String,
    monitor: String,
}

#[derive(Deserialize)]
struct WorkspaceRef {
    #[serde(default)]
    id: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Monitor {
    focused: bool,
    active_workspace: WorkspaceRef,
    special_workspace: WorkspaceRef,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OutputMonitor {
    name: String,
    description: Option<String>,
    width: u32,
    height: u32,
    refresh_rate: f64,
    scale: f64,
    x: i32,
    y: i32,
    #[serde(default)]
    available_modes: Vec<String>,
    #[serde(default)]
    disabled: bool,
}

#[derive(Deserialize)]
struct Client {
    address: String,
    workspace: WorkspaceRef,
    mapped: bool,
    class: String,
    title: String,
    pid: i64,
}

#[derive(Deserialize)]
struct Version {
    version: String,
}

fn unsupported(feature: &'static str) -> Error {
    Error::Unsupported(Kind::Hyprland, feature)
}

fn ipc_error(error: impl std::fmt::Display) -> Error {
    Error::Request(format!("Hyprland IPC: {error}"))
}

fn window_id(address: &str) -> Option<WindowId> {
    u64::from_str_radix(address.strip_prefix("0x")?, 16)
        .ok()
        .filter(|&id| id != 0)
        .map(WindowId)
}

fn parse_mode(value: &str) -> Option<OutputMode> {
    let (dimensions, refresh) = value.split_once('@')?;
    let (width, height) = dimensions.split_once('x')?;
    let width = width.parse::<u32>().ok().filter(|width| *width > 0)?;
    let height = height.parse::<u32>().ok().filter(|height| *height > 0)?;
    let refresh = refresh.strip_suffix("Hz").unwrap_or(refresh);
    let refresh_rate = refresh
        .parse::<f64>()
        .ok()
        .filter(|rate| rate.is_finite() && *rate > 0.0 && *rate <= f64::from(u32::MAX) / 1000.0)?;
    Some(OutputMode {
        width,
        height,
        refresh_rate: (refresh_rate * 1000.0).round() as u32,
    })
}

fn mode_argument(mode: &OutputMode) -> String {
    format!(
        "{}x{}@{:.3}",
        mode.width,
        mode.height,
        f64::from(mode.refresh_rate) / 1000.0
    )
}

fn matching_mode(modes: &[OutputMode], current: &OutputMode) -> Option<usize> {
    modes.iter().position(|mode| {
        mode.width == current.width
            && mode.height == current.height
            && mode.refresh_rate.abs_diff(current.refresh_rate) <= 10
    })
}

fn config_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("HYPRLAND_CONFIG").filter(|path| !path.is_empty()) {
        return Some(PathBuf::from(path));
    }
    let user_config = glib::user_config_dir().join("hypr/hyprland.lua");
    if user_config.is_file() {
        return Some(user_config);
    }
    std::env::var_os("XDG_CONFIG_DIRS")
        .map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
        .unwrap_or_else(|| vec![PathBuf::from("/etc/xdg")])
        .into_iter()
        .map(|directory| directory.join("hypr/hyprland.lua"))
        .find(|path| path.is_file())
}

fn read_configuration(path: PathBuf) -> Result<Configuration> {
    let bytes = std::fs::read(&path)
        .map_err(|error| ipc_error(format!("Could not read {}: {error}", path.display())))?;
    Ok(Configuration {
        contents: String::from_utf8_lossy(&bytes).into_owned(),
        path: Some(path),
        syntax: Some("lua"),
        valid: None,
    })
}

impl From<OutputMonitor> for Output {
    fn from(monitor: OutputMonitor) -> Self {
        let current = (monitor.width > 0
            && monitor.height > 0
            && monitor.refresh_rate.is_finite()
            && monitor.refresh_rate > 0.0)
            .then(|| OutputMode {
                width: monitor.width,
                height: monitor.height,
                refresh_rate: (monitor.refresh_rate * 1000.0).round() as u32,
            });
        let mut modes: Vec<OutputMode> = monitor
            .available_modes
            .iter()
            .filter_map(|mode| parse_mode(mode))
            .collect();
        let (current_mode, is_custom_mode) = match current {
            Some(current) => match matching_mode(&modes, &current) {
                Some(index) => (Some(index), false),
                None => {
                    modes.push(current);
                    (Some(modes.len() - 1), true)
                }
            },
            None => (None, false),
        };
        let logical = (monitor.scale.is_finite() && monitor.scale > 0.0).then(|| LogicalOutput {
            width: (f64::from(monitor.width) / monitor.scale).round() as u32,
            height: (f64::from(monitor.height) / monitor.scale).round() as u32,
            scale: monitor.scale,
        });
        Self {
            name: monitor.name,
            model: monitor
                .description
                .filter(|description| !description.is_empty()),
            modes,
            current_mode,
            is_custom_mode,
            logical,
        }
    }
}

fn lua_string(value: &str) -> String {
    let mut literal = String::from("\"");
    for character in value.chars() {
        match character {
            '"' | '\\' => {
                literal.push('\\');
                literal.push(character);
            }
            c if c.is_ascii_control() => literal.push_str(&format!("\\{:03}", c as u8)),
            c => literal.push(c),
        }
    }
    literal.push('"');
    literal
}

impl Hyprland {
    pub(super) fn new(socket: PathBuf) -> Self {
        Self { socket }
    }

    fn request(&self, command: &str) -> Result<Vec<u8>> {
        let mut stream = UnixStream::connect(&self.socket).map_err(ipc_error)?;
        let timeout = Some(Duration::from_secs(3));
        stream.set_read_timeout(timeout).map_err(ipc_error)?;
        stream.set_write_timeout(timeout).map_err(ipc_error)?;
        stream.write_all(command.as_bytes()).map_err(ipc_error)?;
        let mut reply = Vec::new();
        stream
            .take(MAX_REPLY + 1)
            .read_to_end(&mut reply)
            .map_err(ipc_error)?;
        if reply.len() as u64 > MAX_REPLY {
            return Err(ipc_error("Reply exceeds the size limit"));
        }
        Ok(reply)
    }

    fn query<T: DeserializeOwned>(&self, command: &str) -> Result<T> {
        serde_json::from_slice(&self.request(command)?).map_err(ipc_error)
    }

    fn dispatch(&self, lua: &str, legacy: &str) -> Result<()> {
        let reply = self.request(&format!("/eval return hl.dispatch({lua})"))?;
        let reply = String::from_utf8_lossy(&reply);
        let result = match reply.trim() {
            "unknown request" | "eval is only supported with the lua config manager" => {
                self.request(&format!("/dispatch {legacy}"))?
            }
            "ok" => return Ok(()),
            error => return Err(ipc_error(error)),
        };
        let result = String::from_utf8_lossy(&result);
        if result.trim() == "ok" {
            Ok(())
        } else {
            Err(ipc_error(result.trim()))
        }
    }

    fn workspace_selector(&self, id: WorkspaceId) -> Result<String> {
        let workspaces: Vec<HyprWorkspace> = self.query("j/workspaces")?;
        let workspace = workspaces
            .into_iter()
            .find(|workspace| workspace.id == Some(id.0 as i64))
            .ok_or_else(|| ipc_error("This workspace no longer exists"))?;
        let workspace_id = workspace.id.expect("workspace matched by id");
        if (-99..=-2).contains(&workspace_id) {
            return Err(unsupported("changing special workspaces"));
        }
        if workspace_id > 0 {
            return Ok(workspace_id.to_string());
        }
        if workspace.name.contains(',') || workspace.name.chars().any(char::is_control) {
            return Err(ipc_error("The workspace name cannot be used as a selector"));
        }
        Ok(format!("name:{}", workspace.name))
    }

    async fn publish(&self, handler: &EventHandler, workspaces: bool, windows: bool) -> Result<()> {
        let backend = self.clone();
        let (workspaces, windows) = gio::spawn_blocking(move || {
            Ok::<_, Error>((
                workspaces.then(|| backend.workspaces()).transpose()?,
                windows.then(|| backend.windows()).transpose()?,
            ))
        })
        .await
        .map_err(|_| ipc_error("State worker failed"))??;
        if let Some(workspaces) = workspaces {
            handler(Event::Workspaces(workspaces));
        }
        if let Some(windows) = windows {
            handler(Event::Windows(windows));
        }
        Ok(())
    }
}

impl Compositor for Hyprland {
    fn workspaces(&self) -> Result<Vec<Workspace>> {
        let workspaces: Vec<HyprWorkspace> = self.query("j/workspaces")?;
        let monitors: Vec<Monitor> = self.query("j/monitors")?;
        Ok(workspaces
            .into_iter()
            .filter_map(|workspace| {
                let id = workspace.id?;
                if (-99..=-2).contains(&id) {
                    return None;
                }
                Some(Workspace {
                    id: WorkspaceId(id as u64),
                    idx: u64::try_from(id).unwrap_or(u64::MAX),
                    name: Some(workspace.name),
                    output: Some(workspace.monitor),
                    is_active: monitors
                        .iter()
                        .any(|monitor| monitor.active_workspace.id == Some(id)),
                    is_focused: monitors.iter().any(|monitor| {
                        monitor.focused
                            && monitor
                                .special_workspace
                                .id
                                .is_none_or(|special_id| special_id == 0)
                            && monitor.active_workspace.id == Some(id)
                    }),
                    is_urgent: false,
                    can_clear_name: false,
                })
            })
            .collect())
    }

    fn windows(&self) -> Result<Vec<Window>> {
        let clients: Vec<Client> = self.query("j/clients")?;
        let active: serde_json::Value = self.query("j/activewindow")?;
        let focused = active
            .get("address")
            .and_then(|address| window_id(address.as_str()?));
        Ok(clients
            .into_iter()
            .filter(|client| client.mapped)
            .filter_map(|client| {
                let id = window_id(&client.address)?;
                Some(Window {
                    id,
                    workspace_id: client
                        .workspace
                        .id
                        .filter(|workspace| !(-99..=-2).contains(workspace))
                        .map(|workspace| WorkspaceId(workspace as u64)),
                    app_id: (!client.class.is_empty()).then_some(client.class),
                    title: Some(client.title),
                    pid: u32::try_from(client.pid).ok().filter(|&pid| pid > 0),
                    is_focused: Some(id) == focused,
                    layout_position: None,
                })
            })
            .collect())
    }

    fn outputs(&self) -> Result<BTreeMap<String, Output>> {
        let monitors: Vec<OutputMonitor> = self.query("j/monitors")?;
        Ok(monitors
            .into_iter()
            .filter(|monitor| !monitor.disabled)
            .map(|monitor| {
                let output: Output = monitor.into();
                (output.name.clone(), output)
            })
            .collect())
    }

    fn set_output(&self, output: &OsStr, setting: OutputSetting, value: &OsStr) -> Result<()> {
        let name = output
            .to_str()
            .filter(|name| {
                !name.is_empty() && !name.contains(',') && !name.chars().any(char::is_control)
            })
            .ok_or_else(|| ipc_error("Invalid monitor name"))?;
        let value = value
            .to_str()
            .filter(|value| !value.contains(',') && !value.chars().any(char::is_control))
            .ok_or_else(|| ipc_error("Invalid monitor setting"))?;
        let monitors: Vec<OutputMonitor> = self.query("j/monitors")?;
        let monitor = monitors
            .into_iter()
            .find(|monitor| monitor.name == name && !monitor.disabled)
            .ok_or_else(|| ipc_error("This monitor is no longer active"))?;
        let (mode, scale) = match setting {
            OutputSetting::Mode => {
                let mode = parse_mode(value).ok_or_else(|| ipc_error("Invalid monitor mode"))?;
                (mode_argument(&mode), monitor.scale)
            }
            OutputSetting::Scale => {
                let scale = value
                    .parse::<f64>()
                    .ok()
                    .filter(|scale| scale.is_finite() && *scale > 0.0)
                    .ok_or_else(|| ipc_error("Invalid monitor scale"))?;
                let current = (monitor.width > 0
                    && monitor.height > 0
                    && monitor.refresh_rate.is_finite()
                    && monitor.refresh_rate > 0.0)
                    .then(|| OutputMode {
                        width: monitor.width,
                        height: monitor.height,
                        refresh_rate: (monitor.refresh_rate * 1000.0).round() as u32,
                    })
                    .ok_or_else(|| ipc_error("The monitor has no active mode"))?;
                let available_modes: Vec<OutputMode> = monitor
                    .available_modes
                    .iter()
                    .filter_map(|mode| parse_mode(mode))
                    .collect();
                let mode = matching_mode(&available_modes, &current)
                    .map(|index| &available_modes[index])
                    .unwrap_or(&current);
                (mode_argument(&mode), scale)
            }
        };
        let position = format!("{}x{}", monitor.x, monitor.y);
        let lua = format!(
            "hl.monitor({{ output = {}, mode = {}, position = {}, scale = {} }})",
            lua_string(name),
            lua_string(&mode),
            lua_string(&position),
            lua_string(&scale.to_string())
        );
        let response = self.request(&format!("/eval {lua}"))?;
        let reply = String::from_utf8_lossy(&response);
        match reply.trim() {
            "ok" => Ok(()),
            "unknown request" | "eval is only supported with the lua config manager" => {
                let response = self.request(&format!(
                    "/keyword monitor {name},{mode},{position},{scale}"
                ))?;
                let reply = String::from_utf8_lossy(&response);
                if reply.trim() == "ok" {
                    Ok(())
                } else {
                    Err(ipc_error(reply.trim()))
                }
            }
            error => Err(ipc_error(error)),
        }
    }

    fn keyboard_layouts(&self) -> Result<KeyboardLayouts> {
        Err(unsupported("listing keyboard layouts"))
    }

    fn configuration(&self) -> Result<Configuration> {
        let path = config_path()
            .ok_or_else(|| ipc_error("Could not find the Hyprland Lua configuration file"))?;
        read_configuration(path)
    }

    fn version(&self) -> Result<String> {
        Ok(self.query::<Version>("j/version")?.version)
    }

    fn execute(&self, action: Action) -> Result<()> {
        match action {
            Action::LogOut => self.dispatch("hl.dsp.exit()", "exit"),
            Action::FocusWorkspace(id) => {
                let workspace = self.workspace_selector(id)?;
                self.dispatch(
                    &format!("hl.dsp.focus({{ workspace = {} }})", lua_string(&workspace)),
                    &format!("workspace {workspace}"),
                )
            }
            Action::PreviousWorkspace => {
                self.dispatch(r#"hl.dsp.focus({ workspace = "m-1" })"#, "workspace m-1")
            }
            Action::NextWorkspace => {
                self.dispatch(r#"hl.dsp.focus({ workspace = "m+1" })"#, "workspace m+1")
            }
            Action::FocusWindow(id) => self.dispatch(
                &format!(r#"hl.dsp.focus({{ window = "address:0x{:x}" }})"#, id.0),
                &format!("focuswindow address:0x{:x}", id.0),
            ),
            Action::CloseWindow(id) => self.dispatch(
                &format!(
                    r#"hl.dsp.window.close({{ window = "address:0x{:x}" }})"#,
                    id.0
                ),
                &format!("closewindow address:0x{:x}", id.0),
            ),
            Action::MoveWindowToWorkspace(id, workspace) => {
                let workspace = self.workspace_selector(workspace)?;
                self.dispatch(
                    &format!(r#"hl.dsp.window.move({{ workspace = {}, window = "address:0x{:x}", follow = false }})"#, lua_string(&workspace), id.0),
                    &format!("movetoworkspacesilent {workspace},address:0x{:x}", id.0),
                )
            }
            Action::SetWorkspaceName(id, Some(name))
                if !name.trim().is_empty() && !name.chars().any(char::is_control) =>
            {
                let workspace = self.workspace_selector(id)?;
                self.dispatch(
                    &format!(
                        "hl.dsp.workspace.rename({{ workspace = {}, name = {} }})",
                        lua_string(&workspace),
                        lua_string(&name)
                    ),
                    &format!("renameworkspace {} {name}", id.0 as i64),
                )
            }
            _ => Err(unsupported("this action")),
        }
    }

    fn events(&self, handler: EventHandler) -> EventFuture {
        let backend = self.clone();
        Box::pin(async move {
            let client = gio::SocketClient::new();
            client.set_enable_proxy(false);
            let address =
                gio::UnixSocketAddress::new(&backend.socket.with_file_name(".socket2.sock"));
            let stream = client.connect_future(&address).await.map_err(ipc_error)?;
            let input = stream.input_stream();
            backend.publish(&handler, true, true).await?;
            let mut pending = Vec::new();
            loop {
                let bytes = input
                    .read_bytes_future(4096, glib::Priority::DEFAULT)
                    .await
                    .map_err(ipc_error)?;
                if bytes.is_empty() {
                    return Err(ipc_error("Event socket closed"));
                }
                pending.extend_from_slice(&bytes);
                let mut consumed = 0;
                let mut workspaces = false;
                let mut windows = false;
                for line in pending.split_inclusive(|&byte| byte == b'\n') {
                    if !line.ends_with(b"\n") {
                        break;
                    }
                    consumed += line.len();
                    let Ok(line) = std::str::from_utf8(&line[..line.len() - 1]) else {
                        continue;
                    };
                    let Some((event, value)) = line.split_once(">>") else {
                        continue;
                    };
                    match event {
                        "closewindow" => {
                            if let Ok(id) = u64::from_str_radix(value, 16) {
                                handler(Event::WindowClosed(WindowId(id)));
                            }
                            windows = true;
                        }
                        "openwindow" | "movewindowv2" | "windowtitlev2" | "activewindowv2" => {
                            windows = true
                        }
                        "workspacev2" | "focusedmon" | "createworkspacev2"
                        | "destroyworkspacev2" | "moveworkspacev2" | "renameworkspace"
                        | "activespecial" | "monitoraddedv2" | "monitorremoved" => {
                            workspaces = true;
                            windows = true;
                        }
                        _ => {}
                    }
                }
                pending.drain(..consumed);
                if pending.len() > MAX_EVENT {
                    return Err(ipc_error("Event exceeds the size limit"));
                }
                if workspaces || windows {
                    backend.publish(&handler, workspaces, windows).await?;
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn reads_lua_configuration_with_editable_path_and_syntax() {
        let dir =
            std::env::temp_dir().join(format!("palobar-hyprland-{}", glib::uuid_string_random()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("hyprland.lua");
        let contents = "hl.config({ general = { gaps_in = 5 } })\n";
        std::fs::write(&path, contents).unwrap();
        let config = read_configuration(path.clone()).unwrap();
        assert_eq!(config.contents, contents);
        assert_eq!(config.path.as_ref(), Some(&path));
        assert_eq!(config.syntax, Some("lua"));
        assert_eq!(config.valid, None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reads_window_state_and_dispatches_by_address() {
        let dir =
            std::env::temp_dir().join(format!("palobar-hyprland-{}", glib::uuid_string_random()));
        std::fs::create_dir(&dir).unwrap();
        let socket = dir.join(".socket.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let backend = Hyprland::new(socket);
        let server = std::thread::spawn(move || {
            for (request, reply) in [
                (
                    "j/clients",
                    r#"[{"address":"0xabc","workspace":{"id":-1337},"mapped":true,"class":"demo","title":"Demo","pid":42},{"address":"0xdef","workspace":{"address":"special:magic","type":"special","name":"special:magic"},"mapped":true,"class":"scratch","title":"Scratch","pid":43}]"#,
                ),
                ("j/activewindow", r#"{"address":"0xabc"}"#),
                (
                    "j/workspaces",
                    r#"[{"id":-1337,"name":"notes","monitor":"DP-1"},{"name":"special:magic","monitor":"DP-1"}]"#,
                ),
                (
                    "j/monitors",
                    r#"[{"focused":true,"activeWorkspace":{"id":-1337},"specialWorkspace":{"address":"","type":"","name":""}}]"#,
                ),
                (
                    r#"/eval return hl.dispatch(hl.dsp.focus({ window = "address:0xabc" }))"#,
                    "unknown request",
                ),
                ("/dispatch focuswindow address:0xabc", "ok"),
                (
                    "j/workspaces",
                    r#"[{"id":-1337,"name":"notes","monitor":"DP-1"},{"name":"special:magic","monitor":"DP-1"}]"#,
                ),
                (
                    r#"/eval return hl.dispatch(hl.dsp.window.move({ workspace = "name:notes", window = "address:0xabc", follow = false }))"#,
                    "ok",
                ),
                (
                    r#"/eval return hl.dispatch(hl.dsp.window.close({ window = "address:0xabc" }))"#,
                    "ok",
                ),
                ("/eval return hl.dispatch(hl.dsp.exit())", "ok"),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut bytes = vec![0; request.len()];
                stream.read_exact(&mut bytes).unwrap();
                assert_eq!(bytes, request.as_bytes());
                stream.write_all(reply.as_bytes()).unwrap();
            }
        });
        let windows = backend.windows().unwrap();
        let workspaces = backend.workspaces().unwrap();
        assert_eq!(workspaces.len(), 1);
        assert!(workspaces[0].is_focused);
        assert!(windows[0].is_focused);
        assert_eq!(windows[0].workspace_id, Some(workspaces[0].id));
        assert_eq!(windows[1].workspace_id, None);
        backend.execute(Action::FocusWindow(windows[0].id)).unwrap();
        backend
            .execute(Action::MoveWindowToWorkspace(
                windows[0].id,
                workspaces[0].id,
            ))
            .unwrap();
        backend.execute(Action::CloseWindow(windows[0].id)).unwrap();
        backend.execute(Action::LogOut).unwrap();
        server.join().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn lists_outputs_and_changes_resolution_without_moving_monitor() {
        let dir =
            std::env::temp_dir().join(format!("palobar-hyprland-{}", glib::uuid_string_random()));
        std::fs::create_dir(&dir).unwrap();
        let socket = dir.join(".socket.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let backend = Hyprland::new(socket);
        let monitor = r#"[{"name":"DP-1","description":"Example Display","width":1920,"height":1080,"refreshRate":60.056,"scale":1.25,"x":-1920,"y":0,"availableModes":["1920x1080@60.06Hz","1280x720@60.00Hz"]}]"#;
        let server = std::thread::spawn(move || {
            for (request, reply) in [
                ("j/monitors", monitor),
                ("j/monitors", monitor),
                (
                    r#"/eval hl.monitor({ output = "DP-1", mode = "1280x720@60.000", position = "-1920x0", scale = "1.25" })"#,
                    "ok",
                ),
                ("j/monitors", monitor),
                (
                    r#"/eval hl.monitor({ output = "DP-1", mode = "1920x1080@60.060", position = "-1920x0", scale = "1.5" })"#,
                    "ok",
                ),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut bytes = vec![0; request.len()];
                stream.read_exact(&mut bytes).unwrap();
                assert_eq!(bytes, request.as_bytes());
                stream.write_all(reply.as_bytes()).unwrap();
            }
        });
        let outputs = backend.outputs().unwrap();
        let output = &outputs["DP-1"];
        assert_eq!(output.model.as_deref(), Some("Example Display"));
        assert_eq!(output.current_mode, Some(0));
        assert!(!output.is_custom_mode);
        assert_eq!(output.modes[0].refresh_rate, 60_060);
        assert_eq!(output.logical.as_ref().unwrap().scale, 1.25);
        backend
            .set_output(
                OsStr::new("DP-1"),
                OutputSetting::Mode,
                OsStr::new("1280x720@60.000"),
            )
            .unwrap();
        backend
            .set_output(OsStr::new("DP-1"), OutputSetting::Scale, OsStr::new("1.5"))
            .unwrap();
        server.join().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
