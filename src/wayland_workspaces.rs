use gtk::glib;
use std::io::ErrorKind;
use std::os::fd::{AsFd, AsRawFd};
use wayland_client::protocol::{wl_callback, wl_output, wl_registry};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum};
use wayland_protocols::ext::workspace::v1::client::{
    ext_workspace_group_handle_v1 as group, ext_workspace_handle_v1 as workspace,
    ext_workspace_manager_v1 as manager,
};

#[derive(Default)]
struct State {
    workspaces: Vec<Workspace>,
    groups: Vec<Group>,
    outputs: Vec<Output>,
    manager: Option<manager::ExtWorkspaceManagerV1>,
    changed: bool,
    finished: bool,
}

struct Group {
    handle: group::ExtWorkspaceGroupHandleV1,
    outputs: Vec<wl_output::WlOutput>,
    workspaces: Vec<workspace::ExtWorkspaceHandleV1>,
}

struct Output {
    handle: wl_output::WlOutput,
    name: Option<String>,
}

pub(crate) struct Workspace {
    handle: workspace::ExtWorkspaceHandleV1,
    pub name: String,
    pub active: bool,
    pub urgent: bool,
    hidden: bool,
    pub can_activate: bool,
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            if state.manager.is_none()
                && interface == manager::ExtWorkspaceManagerV1::interface().name
            {
                state.manager = Some(registry.bind(name, 1, queue, ()));
            } else if interface == wl_output::WlOutput::interface().name {
                state.outputs.push(Output {
                    handle: registry.bind(name, version.min(4), queue, ()),
                    name: None,
                });
            }
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.finished |= state.manager.is_none();
    }
}

impl Dispatch<manager::ExtWorkspaceManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &manager::ExtWorkspaceManagerV1,
        event: manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            manager::Event::Workspace { workspace } => state.workspaces.push(Workspace {
                handle: workspace,
                name: String::new(),
                active: false,
                urgent: false,
                hidden: false,
                can_activate: false,
            }),
            manager::Event::WorkspaceGroup { workspace_group } => {
                state.groups.push(Group {
                    handle: workspace_group,
                    outputs: Vec::new(),
                    workspaces: Vec::new(),
                });
            }
            manager::Event::Done => state.changed = true,
            manager::Event::Finished => state.finished = true,
            _ => {}
        }
    }

    wayland_client::event_created_child!(State, manager::ExtWorkspaceManagerV1, [
        manager::EVT_WORKSPACE_GROUP_OPCODE => (group::ExtWorkspaceGroupHandleV1, ()),
        manager::EVT_WORKSPACE_OPCODE => (workspace::ExtWorkspaceHandleV1, ()),
    ]);
}

impl Dispatch<group::ExtWorkspaceGroupHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &group::ExtWorkspaceGroupHandleV1,
        event: group::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, group::Event::Removed) {
            state.groups.retain(|entry| entry.handle != *handle);
            handle.destroy();
            state.changed = true;
            return;
        }
        let Some(entry) = state
            .groups
            .iter_mut()
            .find(|entry| entry.handle == *handle)
        else {
            return;
        };
        match event {
            group::Event::OutputEnter { output } => {
                if !entry.outputs.contains(&output) {
                    entry.outputs.push(output);
                }
            }
            group::Event::OutputLeave { output } => {
                entry.outputs.retain(|item| item != &output);
            }
            group::Event::WorkspaceEnter { workspace } => {
                if !entry.workspaces.contains(&workspace) {
                    entry.workspaces.push(workspace);
                }
            }
            group::Event::WorkspaceLeave { workspace } => {
                entry.workspaces.retain(|item| item != &workspace);
            }
            _ => {}
        }
        state.changed = true;
    }
}

impl Dispatch<wl_output::WlOutput, ()> for State {
    fn event(
        state: &mut Self,
        handle: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            if let Some(output) = state
                .outputs
                .iter_mut()
                .find(|entry| entry.handle == *handle)
            {
                output.name = Some(name);
                state.changed = true;
            }
        }
    }
}

impl Dispatch<workspace::ExtWorkspaceHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &workspace::ExtWorkspaceHandleV1,
        event: workspace::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, workspace::Event::Removed) {
            state.workspaces.retain(|entry| entry.handle != *handle);
            handle.destroy();
            return;
        }
        let Some(entry) = state
            .workspaces
            .iter_mut()
            .find(|entry| entry.handle == *handle)
        else {
            return;
        };
        match event {
            workspace::Event::Name { name } => entry.name = name,
            workspace::Event::State {
                state: WEnum::Value(flags),
            } => {
                entry.active = flags.contains(workspace::State::Active);
                entry.urgent = flags.contains(workspace::State::Urgent);
                entry.hidden = flags.contains(workspace::State::Hidden);
            }
            workspace::Event::Capabilities {
                capabilities: WEnum::Value(flags),
            } => {
                entry.can_activate = flags.contains(workspace::WorkspaceCapabilities::Activate);
            }
            _ => {}
        }
    }
}

pub(crate) struct Activation {
    connection: Connection,
    manager: manager::ExtWorkspaceManagerV1,
    handle: workspace::ExtWorkspaceHandleV1,
}

impl Activation {
    pub fn activate(&self) {
        if self.handle.is_alive() && self.manager.is_alive() {
            self.handle.activate();
            self.manager.commit();
            if let Err(error) = self.connection.flush() {
                eprintln!("[workspaces] Could not send Wayland activation request: {error}");
            }
        }
    }
}

pub(crate) fn observe(
    window: &gtk::ApplicationWindow,
    output: Option<String>,
    render: impl Fn(Vec<(&Workspace, Activation)>) + 'static,
    disconnected: impl Fn() + 'static,
) -> bool {
    use gtk::prelude::*;
    let Ok(connection) = Connection::connect_to_env() else {
        return false;
    };
    let mut queue = connection.new_event_queue::<State>();
    let handle = queue.handle();
    connection.display().get_registry(&handle, ());
    connection.display().sync(&handle, ());
    if connection.flush().is_err() {
        return false;
    }
    let mut state = State::default();
    let publish = move |state: &mut State| {
        let Some(manager) = &state.manager else {
            return;
        };
        if !std::mem::take(&mut state.changed) {
            return;
        }
        let mut visible: Vec<_> = state
            .workspaces
            .iter()
            .filter(|entry| {
                !entry.hidden
                    && output.as_deref().is_some_and(|output| {
                        state.groups.iter().any(|group| {
                            group.workspaces.contains(&entry.handle)
                                && group.outputs.iter().any(|group_output| {
                                    state.outputs.iter().any(|candidate| {
                                        candidate.handle == *group_output
                                            && candidate.name.as_deref() == Some(output)
                                    })
                                })
                        })
                    })
            })
            .collect();
        visible.sort_by_key(|entry| entry.name.parse::<u64>().unwrap_or(u64::MAX));
        render(
            visible
                .into_iter()
                .map(|entry| {
                    (
                        entry,
                        Activation {
                            connection: connection.clone(),
                            manager: manager.clone(),
                            handle: entry.handle.clone(),
                        },
                    )
                })
                .collect(),
        );
    };
    let fd = queue.as_fd().as_raw_fd();
    let source = std::rc::Rc::new(std::cell::RefCell::new(None::<glib::SourceId>));
    let tracking = source.clone();
    let disconnected = std::rc::Rc::new(disconnected);
    let timeout = std::rc::Rc::new(std::cell::Cell::new(None::<glib::SourceId>));
    timeout.set(Some(glib::timeout_add_local_once(
        std::time::Duration::from_secs(2),
        {
            let (source, timeout, disconnected) =
                (source.clone(), timeout.clone(), disconnected.clone());
            move || {
                timeout.take();
                if let Some(source) = source.take() {
                    source.remove();
                    disconnected();
                }
            }
        },
    )));
    let startup_timeout = timeout.clone();
    source.replace(Some(glib::unix_fd_add_local(
        fd,
        glib::IOCondition::IN | glib::IOCondition::HUP | glib::IOCondition::ERR,
        move |_, condition| {
            let readable = if let Some(read) = queue.prepare_read() {
                match read.read() {
                    Ok(_) => true,
                    Err(wayland_client::backend::WaylandError::Io(error))
                        if error.kind() == ErrorKind::WouldBlock =>
                    {
                        true
                    }
                    Err(_) => false,
                }
            } else {
                true
            };
            if condition.intersects(glib::IOCondition::HUP | glib::IOCondition::ERR)
                || !readable
                || queue.dispatch_pending(&mut state).is_err()
                || state.finished
            {
                tracking.take();
                if let Some(timer) = startup_timeout.take() {
                    timer.remove();
                }
                disconnected();
                return glib::ControlFlow::Break;
            }
            if state.changed {
                if let Some(timer) = startup_timeout.take() {
                    timer.remove();
                }
            }
            publish(&mut state);
            let _ = queue.flush();
            glib::ControlFlow::Continue
        },
    )));
    window.connect_unrealize(move |_| {
        if let Some(timer) = timeout.take() {
            timer.remove();
        }
        if let Some(source) = source.take() {
            source.remove();
        }
    });
    true
}
