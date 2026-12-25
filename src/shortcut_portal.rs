use gtk::prelude::*;
use gtk::{gio, glib};
use std::{cell::RefCell, collections::HashMap, rc::Rc};

pub(crate) const APP_ID: &str = "io.Palobar.ShortcutPortal";
pub(crate) const CONFIG_SECTION: &str = "globalShortcuts";

pub(crate) fn launch() {
    glib::spawn_future_local(async {
        let result = gio::spawn_blocking(|| {
            let file = gio::File::for_path(glib::user_config_dir().join("palobar/config.json"));
            let (config, _) =
                crate::config::read_config(&file).map_err(|error| error.to_string())?;
            if config[CONFIG_SECTION]["enabled"].as_bool() == Some(false) {
                return Ok(());
            }
            let executable = std::env::current_exe().map_err(|error| error.to_string())?;
            let launcher = gio::SubprocessLauncher::new(gio::SubprocessFlags::NONE);
            // Keep terminal interrupts sent to the panel out of the service.
            launcher.set_child_setup(|| unsafe {
                if libc::setsid() == -1 {
                    libc::_exit(127);
                }
            });
            launcher
                .spawn(&[
                    executable.as_os_str(),
                    std::ffi::OsStr::new("service"),
                    std::ffi::OsStr::new("global-shortcuts"),
                ])
                .map(drop)
                .map_err(|error| error.to_string())
        })
        .await;
        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => eprintln!("[shortcut portal] Could not start backend: {error}"),
            Err(_) => eprintln!("[shortcut portal] Backend launcher failed."),
        }
    });
}

pub(crate) fn run() -> glib::ExitCode {
    if !matches!(
        crate::compositor::detected_kind(),
        Some(crate::compositor::Kind::Niri)
    ) {
        eprintln!("[shortcut portal] This backend requires Niri.");
        return glib::ExitCode::FAILURE;
    }
    crate::style::prepare();
    let app = gtk::Application::builder().application_id(APP_ID).build();
    let hold = Rc::new(RefCell::new(None));
    app.connect_startup({
        let hold = hold.clone();
        move |app| {
            let Some(display) = gtk::gdk::Display::default() else {
                eprintln!("[shortcut portal] No Wayland display available.");
                return;
            };
            if let Err(error) = start(app) {
                eprintln!("[shortcut portal] {error}");
                return;
            }
            hold.replace(Some(app.hold()));
            let weak = app.downgrade();
            display.connect_closed(move |_, _| {
                if let Some(app) = weak.upgrade() {
                    app.quit();
                }
            });
        }
    });
    app.connect_activate(|_| {});
    let signals = [libc::SIGTERM, libc::SIGINT].map(|signal| {
        let weak = app.downgrade();
        glib::unix_signal_add_local(signal, move || {
            if let Some(app) = weak.upgrade() {
                app.quit();
            }
            glib::ControlFlow::Continue
        })
    });
    let result = app.run_with_args::<&str>(&[]);
    for signal in signals {
        signal.remove();
    }
    hold.take();
    result
}

const PATH: &str = "/org/freedesktop/portal/desktop";
const INTERFACE: &str = "org.freedesktop.impl.portal.GlobalShortcuts";
const SHELL: &str = "org.gnome.Shell";
const SESSION: &str = "org.freedesktop.impl.portal.Session";
type ObjectPath = glib::variant::ObjectPath;
type Properties = HashMap<String, glib::Variant>;
type Shortcuts = Vec<(String, Properties)>;

const XML: &str = r#"<node>
<interface name="org.freedesktop.impl.portal.GlobalShortcuts">
<property name="version" type="u" access="read"/>
<method name="CreateSession"><arg type="o"/><arg type="o"/><arg type="s"/><arg type="a{sv}"/><arg type="u" direction="out"/><arg type="a{sv}" direction="out"/></method>
<method name="BindShortcuts"><arg type="o"/><arg type="o"/><arg type="a(sa{sv})"/><arg type="s"/><arg type="a{sv}"/><arg type="u" direction="out"/><arg type="a{sv}" direction="out"/></method>
<method name="ListShortcuts"><arg type="o"/><arg type="o"/><arg type="u" direction="out"/><arg type="a{sv}" direction="out"/></method>
<signal name="Activated"><arg type="o"/><arg type="s"/><arg type="t"/><arg type="a{sv}"/></signal>
<signal name="Deactivated"><arg type="o"/><arg type="s"/><arg type="t"/><arg type="a{sv}"/></signal>
</interface>
<interface name="org.freedesktop.impl.portal.Session">
<method name="Close"/>
<signal name="Closed"/>
</interface>
<interface name="org.freedesktop.impl.portal.Request"><method name="Close"/></interface>
</node>"#;

struct Session {
    owner: String,
    app_id: String,
    registration: gio::RegistrationId,
    bindings: Vec<(u32, String, String)>,
    dialog: Option<gtk::Dialog>,
    binding: bool,
}

#[derive(Default)]
struct State {
    sessions: HashMap<ObjectPath, Session>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct SavedShortcut {
    pub description: String,
    pub accelerator: String,
}

pub(crate) type AppBindings = std::collections::BTreeMap<String, SavedShortcut>;
pub(crate) type SavedBindings = std::collections::BTreeMap<String, AppBindings>;

fn settings_path() -> std::path::PathBuf {
    glib::user_config_dir().join("palobar/global-shortcuts.json")
}

pub(crate) async fn saved_bindings() -> Result<SavedBindings, String> {
    gio::spawn_blocking(|| match std::fs::read(settings_path()) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| error.to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(SavedBindings::new()),
        Err(error) => Err(error.to_string()),
    })
    .await
    .map_err(|_| "Could not read saved shortcuts.".to_owned())?
}

pub(crate) async fn save_bindings(app_id: String, bindings: AppBindings) -> Result<(), String> {
    gio::spawn_blocking(move || {
        let path = settings_path();
        std::fs::create_dir_all(path.parent().expect("settings directory"))
            .map_err(|error| error.to_string())?;
        crate::config::update_config(&gio::File::for_path(path), |config| {
            if config[&app_id].is_null() {
                config[&app_id] = serde_json::json!({});
            }
            let app = config[&app_id]
                .as_object_mut()
                .ok_or("Invalid saved application shortcuts")?;
            for (id, binding) in &bindings {
                app.insert(id.clone(), serde_json::to_value(binding)?);
            }
            Ok(!bindings.is_empty())
        })
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|_| "Could not save global shortcuts.".to_owned())?
}

fn reply(call: gio::DBusMethodInvocation, code: u32, results: Properties) {
    call.return_value(Some(&(code, results).to_variant()));
}

fn listed(session: &Session) -> Properties {
    let shortcuts: Shortcuts = session
        .bindings
        .iter()
        .map(|(_, id, trigger)| {
            (
                id.clone(),
                HashMap::from([("trigger_description".into(), trigger.to_variant())]),
            )
        })
        .collect();
    HashMap::from([("shortcuts".into(), shortcuts.to_variant())])
}

async fn shell_call(
    bus: &gio::DBusConnection,
    method: &str,
    args: glib::Variant,
) -> Result<glib::Variant, glib::Error> {
    bus.call_future(
        Some(SHELL),
        "/org/gnome/Shell",
        SHELL,
        method,
        Some(&args),
        None,
        gio::DBusCallFlags::NO_AUTO_START,
        2000,
    )
    .await
}

fn release(bus: &gio::DBusConnection, ids: Vec<u32>) {
    if ids.is_empty() {
        return;
    }
    let bus = bus.clone();
    glib::spawn_future_local(async move {
        if let Err(error) = shell_call(&bus, "UngrabAccelerators", (ids,).to_variant()).await {
            eprintln!("[shortcut portal] Could not release shortcuts: {error}");
        }
    });
}

fn close(bus: &gio::DBusConnection, state: &RefCell<State>, path: &ObjectPath) {
    let session = state.borrow_mut().sessions.remove(path);
    if let Some(session) = session {
        if let Some(dialog) = session.dialog {
            dialog.response(gtk::ResponseType::Cancel);
        }
        let _ = bus.unregister_object(session.registration);
        release(
            bus,
            session.bindings.into_iter().map(|(id, _, _)| id).collect(),
        );
    }
}

fn owner_is(
    bus: &gio::DBusConnection,
    name: &'static str,
    sender: &str,
    callback: impl FnOnce(bool) + 'static,
) {
    bus.call(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "GetNameOwner",
        Some(&(name,).to_variant()),
        None,
        gio::DBusCallFlags::NO_AUTO_START,
        1000,
        gio::Cancellable::NONE,
        {
            let sender = sender.to_owned();
            move |result| {
                callback(
                    result
                        .ok()
                        .and_then(|v| v.get::<(String,)>())
                        .is_some_and(|(owner,)| owner == sender),
                )
            }
        },
    );
}

async fn choose(
    bus: &gio::DBusConnection,
    state: &Rc<RefCell<State>>,
    request: ObjectPath,
    path: &ObjectPath,
    app: &gtk::Application,
    app_id: &str,
    shortcuts: &Shortcuts,
    known: &AppBindings,
) -> Result<Vec<(String, String)>, u32> {
    let dialog = gtk::Dialog::builder()
        .application(app)
        .title("Global Shortcuts")
        .modal(true)
        .default_width(760)
        .build();
    dialog.add_button("Cancel", gtk::ResponseType::Cancel);
    dialog.add_button("Allow", gtk::ResponseType::Accept);
    dialog.set_default_response(gtk::ResponseType::Cancel);
    let area = dialog.content_area();
    area.set_spacing(8);
    area.append(&gtk::Label::new(Some(&format!(
        "Choose global shortcuts for {app_id}"
    ))));
    let scroll = gtk::ScrolledWindow::builder()
        .max_content_height(440)
        .propagate_natural_height(true)
        .build();
    crate::style::install(
        &gtk::prelude::WidgetExt::display(&dialog),
        "preferences.css",
        include_str!("css/preferences.css"),
    );
    area.add_css_class("prefs-page-body");
    let (rows, entries) = crate::preferences::keyboard::shortcut_editor(
        app_id,
        shortcuts.iter().map(|(id, props)| {
            (
                id.clone(),
                SavedShortcut {
                    description: props
                        .get("description")
                        .and_then(glib::Variant::str)
                        .unwrap_or(id)
                        .to_owned(),
                    accelerator: known
                        .get(id)
                        .map(|binding| binding.accelerator.clone())
                        .unwrap_or_default(),
                },
            )
        }),
    );
    scroll.set_child(Some(&rows));
    area.append(&scroll);
    let node = gio::DBusNodeInfo::for_xml(XML).expect("portal XML");
    let interface = node
        .lookup_interface("org.freedesktop.impl.portal.Request")
        .expect("request interface");
    let owner = state.borrow().sessions.get(path).ok_or(2u32)?.owner.clone();
    let registration = bus
        .register_object(request.as_str(), &interface)
        .method_call({
            let dialog = dialog.downgrade();
            move |_, sender, _, _, _, _, call| {
                if sender != Some(owner.as_str()) {
                    call.return_dbus_error(
                        "org.freedesktop.DBus.Error.AccessDenied",
                        "Invalid request owner",
                    );
                    return;
                }
                if let Some(dialog) = dialog.upgrade() {
                    dialog.response(gtk::ResponseType::Cancel);
                }
                call.return_value(None);
            }
        })
        .build()
        .map_err(|_| 2u32)?;
    state
        .borrow_mut()
        .sessions
        .get_mut(path)
        .expect("present session")
        .dialog = Some(dialog.clone());
    let status = gtk::Label::new(None);
    status.add_css_class("error");
    status.set_wrap(true);
    area.append(&status);
    let result = loop {
        if dialog.run_future().await != gtk::ResponseType::Accept {
            break Err(1);
        }
        let bindings: Option<Vec<_>> = entries
            .iter()
            .filter_map(|(id, _, entry)| {
                let text = entry.text();
                let text = text.trim();
                if text.is_empty() {
                    return None;
                }
                Some(
                    gtk::accelerator_parse(text)
                        .filter(|(key, modifiers)| gtk::accelerator_valid(*key, *modifiers))
                        .map(|(key, modifiers)| {
                            (id.clone(), gtk::accelerator_name(key, modifiers).into())
                        }),
                )
            })
            .collect();
        if let Some(bindings) = bindings {
            break Ok(bindings);
        }
        status.set_text("Enter a valid shortcut for each action, or leave it blank to disable it.");
    };
    dialog.destroy();
    let _ = bus.unregister_object(registration);
    if let Some(session) = state.borrow_mut().sessions.get_mut(path) {
        session.dialog = None;
    }
    result
}

fn start(app: &gtk::Application) -> Result<(), glib::Error> {
    let Some(bus) = app.dbus_connection() else {
        return Ok(());
    };
    let node = gio::DBusNodeInfo::for_xml(XML)?;
    let interface = node
        .lookup_interface(INTERFACE)
        .expect("shortcut portal interface");
    let session_interface = node.lookup_interface(SESSION).expect("session interface");
    let state = Rc::new(RefCell::new(State::default()));
    let registration = bus
        .register_object(PATH, &interface)
        .property(|_, _, _, _, _| 1u32.to_variant())
        .method_call({
            let state = state.clone();
            let app = app.downgrade();
            move |bus, sender, _, _, method, args, call| {
                let Some(sender) = sender.map(str::to_owned) else {
                    reply(call, 2, Properties::new());
                    return;
                };
                let (state, app, method, session_interface) = (
                    state.clone(),
                    app.clone(),
                    method.to_owned(),
                    session_interface.clone(),
                );
                let bus_for_call = bus.clone();
                owner_is(
                    &bus,
                    "org.freedesktop.portal.Desktop",
                    &sender.clone(),
                    move |allowed| {
                        let bus = bus_for_call;
                        if !allowed {
                            call.return_dbus_error(
                                "org.freedesktop.DBus.Error.AccessDenied",
                                "Only the desktop portal may call this backend",
                            );
                            return;
                        }
                        let path: ObjectPath = args.child_get(1);
                        match method.as_str() {
                            "CreateSession" => {
                                let app_id: String = args.child_get(2);
                                if app_id.is_empty() || state.borrow().sessions.contains_key(&path)
                                {
                                    reply(call, 2, Properties::new());
                                    return;
                                }
                                let registration = bus
                                    .register_object(path.as_str(), &session_interface)
                                    .method_call({
                                        let (state, path, owner) =
                                            (Rc::downgrade(&state), path.clone(), sender.clone());
                                        move |bus, sender, _, _, _, _, call| {
                                            if sender != Some(owner.as_str()) {
                                                call.return_dbus_error(
                                                    "org.freedesktop.DBus.Error.AccessDenied",
                                                    "Invalid session owner",
                                                );
                                                return;
                                            }
                                            if let Some(state) = state.upgrade() {
                                                close(&bus, &state, &path);
                                            }
                                            call.return_value(None);
                                        }
                                    })
                                    .build();
                                match registration {
                                    Ok(registration) => {
                                        state.borrow_mut().sessions.insert(
                                            path,
                                            Session {
                                                owner: sender,
                                                app_id,
                                                registration,
                                                bindings: Vec::new(),
                                                dialog: None,
                                            binding: false,
                                            },
                                        );
                                        reply(call, 0, Properties::new());
                                    }
                                    Err(_) => reply(call, 2, Properties::new()),
                                }
                            }
                            "ListShortcuts" => {
                                let state = state.borrow();
                                match state
                                    .sessions
                                    .get(&path)
                                    .filter(|session| session.owner == sender)
                                {
                                    Some(session) => reply(call, 0, listed(session)),
                                    None => reply(call, 2, Properties::new()),
                                }
                            }
                            "BindShortcuts" => {
                                let app_id = state
                                    .borrow_mut()
                                    .sessions
                                    .get_mut(&path)
                                    .filter(|session| {
                                        session.owner == sender
                                            && !session.binding
                                            && session.bindings.is_empty()
                                    })
                                    .map(|session| {
                                        session.binding = true;
                                        session.app_id.clone()
                                    });
                                let (Some(app_id), Some(app)) = (app_id, app.upgrade()) else {
                                    reply(call, 2, Properties::new());
                                    return;
                                };
                                let request = args.child_get(0);
                                let shortcuts: Shortcuts = args.child_get(2);
                                glib::spawn_future_local(async move {
                                    let known = saved_bindings().await.unwrap_or_default().remove(&app_id).unwrap_or_default();
                                    let restored: Option<Vec<_>> = shortcuts.iter().map(|(id, _)| {
                                        let binding = known.get(id)?;
                                        if binding.accelerator.is_empty() { return Some((id.clone(), String::new())); }
                                        gtk::accelerator_parse(&binding.accelerator)
                                            .filter(|(key, modifiers)| gtk::accelerator_valid(*key, *modifiers))?;
                                        Some((id.clone(), binding.accelerator.clone()))
                                    }).collect();
                                    if !state.borrow().sessions.contains_key(&path) {
                                        reply(call, 2, Properties::new());
                                        return;
                                    }
                                    let accepted = match if let Some(restored) = restored {
                                        Ok(restored.into_iter().filter(|(_, key)| !key.is_empty()).collect())
                                    } else {
                                        choose(&bus, &state, request, &path, &app, &app_id, &shortcuts, &known).await
                                    } {
                                        Ok(accepted) => accepted,
                                        Err(code) => {
                                            if let Some(session) = state.borrow_mut().sessions.get_mut(&path) {
                                                session.binding = false;
                                            }
                                            reply(call, code, Properties::new());
                                            return;
                                        }
                                    };
                                    let accelerators: Vec<_> = accepted
                                        .iter()
                                        .map(|(_, trigger)| (trigger.as_str(), 1u32, 0u32))
                                        .collect();
                                    let ids = if accelerators.is_empty() {
                                        Some(Vec::new())
                                    } else {
                                        shell_call(
                                            &bus,
                                            "GrabAccelerators",
                                            (accelerators,).to_variant(),
                                        )
                                        .await
                                        .ok()
                                        .and_then(|reply| reply.get::<(Vec<u32>,)>())
                                        .map(|(ids,)| ids)
                                    };
                                    let mut state = state.borrow_mut();
                                    if let Some(session) = state.sessions.get_mut(&path) {
                                        session.binding = false;
                                    }
                                    let Some(ids) = ids else {
                                        eprintln!("[shortcut portal] Niri did not return shortcut reservations.");
                                        reply(call, 2, Properties::new());
                                        return;
                                    };
                                    if ids.len() != accepted.len()
                                        || ids.contains(&0)
                                        || !state.sessions.contains_key(&path)
                                    {
                                        release(
                                            &bus,
                                            ids.into_iter().filter(|id| *id != 0).collect(),
                                        );
                                        reply(call, 2, Properties::new());
                                        return;
                                    }
                                    let session =
                                        state.sessions.get_mut(&path).expect("present session");
                                    let saved: AppBindings = shortcuts.iter().map(|(id, props)| {
                                        let description = props.get("description")
                                            .and_then(glib::Variant::str).unwrap_or(id);
                                        let accelerator = accepted.iter()
                                            .find(|(candidate, _)| candidate == id)
                                            .map(|(_, key)| key.clone()).unwrap_or_default();
                                        (id.clone(), SavedShortcut {
                                            description: description.to_owned(),
                                            accelerator,
                                        })
                                    }).collect();
                                    if !saved.is_empty() {
                                        glib::spawn_future_local(async move {
                                            if let Err(error) = save_bindings(app_id, saved).await {
                                                eprintln!("[shortcut portal] {error}");
                                            }
                                        });
                                    }
                                    session.bindings = ids
                                        .into_iter()
                                        .zip(accepted)
                                        .map(|(grab, (id, trigger))| (grab, id, trigger))
                                        .collect();
                                    reply(call, 0, listed(session));
                                });
                            }
                            _ => reply(call, 2, Properties::new()),
                        }
                    },
                );
            }
        })
        .build()?;
    let accelerators = bus.subscribe_to_signal(
        Some(SHELL),
        Some(SHELL),
        None,
        Some("/org/gnome/Shell"),
        None,
        gio::DBusSignalFlags::NONE,
        {
            let state = state.clone();
            move |signal| {
                let name = match signal.signal_name {
                    "AcceleratorActivated" => "Activated",
                    "AcceleratorDeactivated" => "Deactivated",
                    _ => return,
                };
                let Some((id, details)) = signal.parameters.get::<(u32, Properties)>() else {
                    return;
                };
                let timestamp = details
                    .get("timestamp")
                    .and_then(glib::Variant::get::<u32>)
                    .unwrap_or_default();
                let mut options = Properties::new();
                if let Some(token) = details.get("activation-token") {
                    options.insert("activation_token".into(), token.clone());
                }
                for (path, session) in &state.borrow().sessions {
                    if let Some((_, id, _)) =
                        session.bindings.iter().find(|(grab, _, _)| *grab == id)
                    {
                        let _ = signal.connection.emit_signal(
                            Some(&session.owner),
                            PATH,
                            INTERFACE,
                            name,
                            Some(&(path, id, u64::from(timestamp), &options).to_variant()),
                        );
                    }
                }
            }
        },
    );
    let owner_changes = bus.subscribe_to_signal(
        Some("org.freedesktop.DBus"),
        Some("org.freedesktop.DBus"),
        Some("NameOwnerChanged"),
        Some("/org/freedesktop/DBus"),
        Some("org.freedesktop.portal.Desktop"),
        gio::DBusSignalFlags::NONE,
        {
            let state = state.clone();
            move |signal| {
                let Some((_, old, _)) = signal.parameters.get::<(String, String, String)>() else {
                    return;
                };
                let paths: Vec<_> = state
                    .borrow()
                    .sessions
                    .iter()
                    .filter(|(_, session)| session.owner == old)
                    .map(|(path, _)| path.clone())
                    .collect();
                for path in paths {
                    close(signal.connection, &state, &path);
                }
            }
        },
    );
    let resources = std::cell::Cell::new(Some((registration, accelerators, owner_changes)));
    app.connect_shutdown(move |_| {
        if let Some((registration, _, _)) = resources.take() {
            let _ = bus.unregister_object(registration);
        }
        let paths: Vec<_> = state.borrow().sessions.keys().cloned().collect();
        for path in paths {
            close(&bus, &state, &path);
        }
    });
    Ok(())
}
