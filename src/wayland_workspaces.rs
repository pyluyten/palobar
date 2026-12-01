use gtk::glib;
use std::io::ErrorKind;
use std::os::fd::{AsFd, AsRawFd};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::wl_registry;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum};
use wayland_protocols::ext::workspace::v1::client::{
    ext_workspace_group_handle_v1 as group, ext_workspace_handle_v1 as workspace,
    ext_workspace_manager_v1 as manager,
};

#[derive(Default)]
struct State {
    workspaces: Vec<Workspace>,
    changed: bool,
    finished: bool,
}

pub(crate) struct Workspace {
    handle: workspace::ExtWorkspaceHandleV1,
    pub name: String,
    pub active: bool,
    pub urgent: bool,
    hidden: bool,
    pub can_activate: bool,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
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
        _: &mut Self,
        handle: &group::ExtWorkspaceGroupHandleV1,
        event: group::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, group::Event::Removed) {
            handle.destroy();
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
    render: impl Fn(Vec<(&Workspace, Activation)>) + 'static,
    disconnected: impl Fn() + 'static,
) -> bool {
    use gtk::prelude::*;
    let Ok(connection) = Connection::connect_to_env() else {
        return false;
    };
    let Ok((globals, mut queue)) = registry_queue_init::<State>(&connection) else {
        return false;
    };
    let Ok(manager) =
        globals.bind::<manager::ExtWorkspaceManagerV1, _, _>(&queue.handle(), 1..=1, ())
    else {
        return false;
    };
    let mut state = State::default();
    if queue.roundtrip(&mut state).is_err() || state.finished {
        return false;
    }
    let publish = move |state: &mut State| {
        if !std::mem::take(&mut state.changed) {
            return;
        }
        let mut visible: Vec<_> = state
            .workspaces
            .iter()
            .filter(|entry| !entry.hidden)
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
    publish(&mut state);
    let fd = queue.as_fd().as_raw_fd();
    let source = std::rc::Rc::new(std::cell::RefCell::new(None::<glib::SourceId>));
    let tracking = source.clone();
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
                disconnected();
                return glib::ControlFlow::Break;
            }
            publish(&mut state);
            let _ = queue.flush();
            glib::ControlFlow::Continue
        },
    )));
    window.connect_unrealize(move |_| {
        if let Some(source) = source.take() {
            source.remove();
        }
    });
    true
}
