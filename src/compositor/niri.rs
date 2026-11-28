use super::{
    Action, Compositor, Error, Event, EventFuture, EventHandler, Result, Window, WindowId,
    Workspace, WorkspaceId,
};
use gtk::gio;
use gtk::prelude::*;
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

pub(crate) struct Niri {
    socket: PathBuf,
}

impl Niri {
    pub fn detect() -> Option<Self> {
        let socket = std::env::var_os("NIRI_SOCKET").filter(|path| !path.is_empty())?;
        Some(Self {
            socket: socket.into(),
        })
    }

    fn request(&self, message: Value) -> Result<Value> {
        let request = || -> std::result::Result<String, Box<dyn std::error::Error>> {
            let mut stream = UnixStream::connect(&self.socket)?;
            stream.set_read_timeout(Some(Duration::from_secs(3)))?;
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

fn action_request(action: Action) -> Value {
    let action = match action {
        Action::FocusWorkspace(id) => json!({"FocusWorkspace": {"reference": {"Id": id.0}}}),
        Action::PreviousWorkspace => json!({"FocusWorkspaceUp": {}}),
        Action::NextWorkspace => json!({"FocusWorkspaceDown": {}}),
        Action::FocusColumnLeft => json!({"FocusColumnLeft": {}}),
        Action::FocusColumnRight => json!({"FocusColumnRight": {}}),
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
    fn workspaces(&self) -> Result<Vec<Workspace>> {
        let workspaces: Vec<NiriWorkspace> =
            decode(self.request(json!("Workspaces"))?, "Workspaces")?;
        Ok(workspaces.into_iter().map(Into::into).collect())
    }

    fn windows(&self) -> Result<Vec<Window>> {
        let windows: Vec<NiriWindow> = decode(self.request(json!("Windows"))?, "Windows")?;
        Ok(windows.into_iter().map(Into::into).collect())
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
