use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_void, CString};
use std::rc::Rc;
use std::sync::OnceLock;

const AUTHORITY_BUS_NAME: &str = "org.freedesktop.PolicyKit1";
const AUTHORITY_INTERFACE: &str = "org.freedesktop.PolicyKit1.Authority";
const AUTHORITY_PATH: &str = "/org/freedesktop/PolicyKit1/Authority";
const AGENT_PATH: &str = "/io/Astal/Palobar/AuthenticationAgent";
const AGENT: &str = "org.freedesktop.PolicyKit1.AuthenticationAgent";
const XML: &str = r#"<node><interface name="org.freedesktop.PolicyKit1.AuthenticationAgent">
<method name="BeginAuthentication">
<arg type="s" direction="in"/><arg type="s" direction="in"/>
<arg type="s" direction="in"/><arg type="a{ss}" direction="in"/>
<arg type="s" direction="in"/><arg type="a(sa{sv})" direction="in"/>
</method>
<method name="CancelAuthentication"><arg type="s" direction="in"/></method>
</interface></node>"#;

type ObjectPtr = *mut glib::gobject_ffi::GObject;

struct Library {
    identity: unsafe extern "C" fn(u32) -> ObjectPtr,
    session: unsafe extern "C" fn(ObjectPtr, *const c_char) -> ObjectPtr,
    initiate: unsafe extern "C" fn(ObjectPtr),
    respond: unsafe extern "C" fn(ObjectPtr, *const c_char),
    cancel: unsafe extern "C" fn(ObjectPtr),
}

impl Library {
    fn get() -> Result<&'static Self, String> {
        static LIBRARY: OnceLock<Result<Library, String>> = OnceLock::new();
        LIBRARY
            .get_or_init(|| unsafe {
                let handle = libc::dlopen(
                    c"libpolkit-agent-1.so.0".as_ptr(),
                    libc::RTLD_NOW | libc::RTLD_LOCAL,
                );
                if handle.is_null() {
                    return Err("Could not load libpolkit-agent-1.so.0.".into());
                }
                // Keep the library loaded while its GObject types are registered.
                macro_rules! symbol {
                    ($name:literal) => {{
                        let pointer = libc::dlsym(handle, $name.as_ptr());
                        if pointer.is_null() {
                            return Err(format!("Missing Polkit symbol: {:?}", $name));
                        }
                        std::mem::transmute_copy::<*mut c_void, _>(&pointer)
                    }};
                }
                Ok(Self {
                    identity: symbol!(c"polkit_unix_user_new"),
                    session: symbol!(c"polkit_agent_session_new"),
                    initiate: symbol!(c"polkit_agent_session_initiate"),
                    respond: symbol!(c"polkit_agent_session_response"),
                    cancel: symbol!(c"polkit_agent_session_cancel"),
                })
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    fn session(&self, uid: u32, cookie: &CString) -> Option<glib::Object> {
        use glib::translate::from_glib_full;
        unsafe {
            let identity = (self.identity)(uid);
            if identity.is_null() {
                return None;
            }
            let session = (self.session)(identity, cookie.as_ptr());
            glib::gobject_ffi::g_object_unref(identity);
            (!session.is_null()).then(|| from_glib_full(session))
        }
    }
}

struct Request {
    dialog: gtk::Dialog,
    session: Option<glib::Object>,
    cookie: String,
    invocation: gio::DBusMethodInvocation,
}

type Active = Rc<RefCell<Option<Request>>>;

fn finish(active: &Active, success: bool, cancel: bool) {
    let Some(request) = active.take() else { return };
    if cancel {
        if let (Ok(library), Some(session)) = (Library::get(), request.session.as_ref()) {
            unsafe { (library.cancel)(session.as_ptr()) };
        }
    }
    request.dialog.destroy();
    if success {
        request.invocation.return_value(None);
    } else {
        request.invocation.return_dbus_error(
            "org.freedesktop.PolicyKit1.Error.Cancelled",
            "Authentication was cancelled or failed.",
        );
    }
}

fn prompt(
    app: &gtk::Application,
    active: &Active,
    parameters: glib::Variant,
    call: gio::DBusMethodInvocation,
) {
    let identities: Vec<(String, std::collections::HashMap<String, glib::Variant>)> =
        parameters.child_get(5);
    let users: Vec<u32> = identities
        .iter()
        .filter_map(|(kind, fields)| {
            (kind == "unix-user")
                .then(|| fields.get("uid")?.get::<u32>())
                .flatten()
        })
        .collect();
    let cookie: String = parameters.child_get(4);
    let Ok(cookie_arg) = CString::new(cookie.as_str()) else {
        call.return_dbus_error(
            "org.freedesktop.PolicyKit1.Error.Failed",
            "Invalid request.",
        );
        return;
    };
    if users.is_empty() || active.borrow().is_some() {
        call.return_dbus_error(
            "org.freedesktop.PolicyKit1.Error.Failed",
            "No supported identity or another request is active.",
        );
        return;
    }
    let Ok(library) = Library::get() else {
        call.return_dbus_error(
            "org.freedesktop.PolicyKit1.Error.Failed",
            "Polkit library unavailable.",
        );
        return;
    };
    let dialog = gtk::Dialog::builder()
        .application(app)
        .title("Authentication Required")
        .modal(true)
        .default_width(420)
        .build();
    dialog.add_button("Cancel", gtk::ResponseType::Cancel);
    let submit = dialog.add_button("Authenticate", gtk::ResponseType::Accept);
    dialog.set_default_response(gtk::ResponseType::Accept);
    let content = dialog.content_area();
    content.set_spacing(12);
    content.set_margin_top(16);
    content.set_margin_bottom(16);
    content.set_margin_start(16);
    content.set_margin_end(16);
    let message: String = parameters.child_get(1);
    content.append(
        &gtk::Label::builder()
            .label(message)
            .wrap(true)
            .xalign(0.0)
            .build(),
    );
    let identity = gtk::ComboBoxText::new();
    let passwd = std::fs::read_to_string("/etc/passwd").ok();
    for uid in &users {
        let name = passwd
            .as_deref()
            .and_then(|passwd| {
                passwd.lines().find_map(|line| {
                    let mut fields = line.split(':');
                    let user = fields.next()?;
                    (fields.nth(1)?.parse::<u32>().ok()? == *uid).then(|| user.to_owned())
                })
            })
            .unwrap_or_else(|| format!("User {uid}"));
        identity.append_text(&name);
    }
    identity.set_active(Some(
        users
            .iter()
            .position(|uid| *uid == unsafe { libc::getuid() })
            .unwrap_or(0) as u32,
    ));
    content.append(&identity);
    let status = gtk::Label::builder().wrap(true).xalign(0.0).build();
    content.append(&status);
    let entry = gtk::Entry::builder()
        .visibility(false)
        .activates_default(true)
        .build();
    entry.set_visible(false);
    content.append(&entry);

    let weak = Rc::downgrade(active);
    dialog.connect_response(move |_, response| {
        let Some(active) = weak.upgrade() else { return };
        if response != gtk::ResponseType::Accept {
            finish(&active, false, true);
            return;
        }
        let session = active
            .borrow()
            .as_ref()
            .and_then(|request| request.session.clone());
        if let Some(session) = session {
            if !entry.is_sensitive() {
                return;
            }
            let response = entry.text();
            entry.set_text("");
            entry.set_sensitive(false);
            submit.set_sensitive(false);
            if let Ok(mut response) =
                CString::new(response.as_str()).map(CString::into_bytes_with_nul)
            {
                unsafe { (library.respond)(session.as_ptr(), response.as_ptr().cast()) };
                response.fill(0);
            }
            return;
        }
        let Some(uid) = identity
            .active()
            .and_then(|index| users.get(index as usize))
        else {
            return;
        };
        let Some(session) = library.session(*uid, &cookie_arg) else {
            finish(&active, false, false);
            return;
        };
        identity.set_sensitive(false);
        submit.set_sensitive(false);
        session.connect_local("request", false, {
            let (entry, status, submit) = (entry.clone(), status.clone(), submit.clone());
            move |args| {
                status.set_text(&args[1].get::<String>().unwrap_or_default());
                entry.set_visibility(args[2].get::<bool>().unwrap_or(false));
                entry.set_visible(true);
                entry.set_sensitive(true);
                submit.set_sensitive(true);
                entry.grab_focus();
                None
            }
        });
        for signal in ["show-info", "show-error"] {
            let status = status.clone();
            session.connect_local(signal, false, move |args| {
                status.set_text(&args[1].get::<String>().unwrap_or_default());
                None
            });
        }
        let weak = Rc::downgrade(&active);
        session.connect_local("completed", false, move |args| {
            if let Some(active) = weak.upgrade() {
                finish(&active, args[1].get::<bool>().unwrap_or(false), false);
            }
            None
        });
        if let Some(request) = active.borrow_mut().as_mut() {
            request.session = Some(session.clone());
        }
        unsafe { (library.initiate)(session.as_ptr()) };
    });
    let weak = Rc::downgrade(active);
    dialog.connect_close_request(move |_| {
        if let Some(active) = weak.upgrade() {
            finish(&active, false, true);
        }
        glib::Propagation::Stop
    });
    active.replace(Some(Request {
        dialog: dialog.clone(),
        session: None,
        cookie,
        invocation: call,
    }));
    dialog.present();
}

async fn login_session(bus: &gio::DBusConnection) -> Result<String, String> {
    if let Ok(id) = std::env::var("XDG_SESSION_ID") {
        if !id.is_empty() {
            return Ok(id);
        }
    }

    // Logind's automatic lookup can find the user's display session when
    // Palobar runs as a user service outside a login session scope.
    let mut failures = Vec::new();
    for lookup in ["self", "auto"] {
        let reply = bus
            .call_future(
                Some("org.freedesktop.login1"),
                &format!("/org/freedesktop/login1/session/{lookup}"),
                "org.freedesktop.DBus.Properties",
                "Get",
                Some(&("org.freedesktop.login1.Session", "Id").to_variant()),
                Some(glib::VariantTy::new("(v)").unwrap()),
                gio::DBusCallFlags::NO_AUTO_START,
                2000,
            )
            .await;
        match reply {
            Ok(reply) => {
                if let Some(id) = reply.child_get::<glib::Variant>(0).get::<String>() {
                    if !id.is_empty() {
                        return Ok(id);
                    }
                }
                failures.push(format!("{lookup}: empty or invalid session ID"));
            }
            Err(error) => failures.push(format!("{lookup}: {error}")),
        }
    }
    Err(format!(
        "Could not determine the login session. {}",
        failures.join(" | ")
    ))
}

type Subject = (
    &'static str,
    std::collections::HashMap<&'static str, glib::Variant>,
);

struct Registration {
    bus: gio::DBusConnection,
    owner: String,
    subject: Subject,
    object: gio::RegistrationId,
    active: Active,
}

impl Registration {
    async fn unregister(&self) -> Result<(), String> {
        self.bus
            .call_future(
                Some(&self.owner),
                AUTHORITY_PATH,
                AUTHORITY_INTERFACE,
                "UnregisterAuthenticationAgent",
                Some(&(&self.subject, AGENT_PATH).to_variant()),
                None,
                gio::DBusCallFlags::NO_AUTO_START,
                3000,
            )
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn close(self) {
        finish(&self.active, false, true);
        let _ = self.bus.unregister_object(self.object);
    }
}

async fn register(app: &gtk::Application) -> Result<Registration, String> {
    Library::get()?;
    let bus = gio::bus_get_future(gio::BusType::System)
        .await
        .map_err(|e| e.to_string())?;
    let owner = bus
        .call_future(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "GetNameOwner",
            Some(&(AUTHORITY_BUS_NAME,).to_variant()),
            None,
            gio::DBusCallFlags::NO_AUTO_START,
            2000,
        )
        .await
        .map_err(|e| e.to_string())?
        .child_get::<String>(0);
    let session = login_session(&bus).await?;
    let subject = (
        "unix-session",
        std::collections::HashMap::from([("session-id", session.to_variant())]),
    );
    let interface = gio::DBusNodeInfo::for_xml(XML)
        .map_err(|e| e.to_string())?
        .lookup_interface(AGENT)
        .ok_or("Missing Polkit agent interface.")?;
    let active = Active::default();
    let registration = bus
        .register_object(AGENT_PATH, &interface)
        .method_call({
            let (active, app, owner) = (active.clone(), app.downgrade(), owner.clone());
            move |_, sender, _, _, method, parameters, call| {
                if sender != Some(owner.as_str()) {
                    call.return_dbus_error(
                        "org.freedesktop.DBus.Error.AccessDenied",
                        "Only the Polkit authority may call this agent.",
                    );
                    return;
                }
                match method {
                    "BeginAuthentication" => {
                        if let Some(app) = app.upgrade() {
                            prompt(&app, &active, parameters, call);
                        } else {
                            call.return_dbus_error(
                                "org.freedesktop.PolicyKit1.Error.Cancelled",
                                "Palobar is shutting down.",
                            );
                        }
                    }
                    "CancelAuthentication" => {
                        let cookie: String = parameters.child_get(0);
                        if active
                            .borrow()
                            .as_ref()
                            .is_some_and(|request| request.cookie == cookie)
                        {
                            finish(&active, false, true);
                        }
                        call.return_value(None);
                    }
                    _ => call.return_dbus_error(
                        "org.freedesktop.DBus.Error.UnknownMethod",
                        "Unknown method.",
                    ),
                }
            }
        })
        .build()
        .map_err(|e| e.to_string())?;
    let locale = std::env::var("LC_MESSAGES")
        .or_else(|_| std::env::var("LANG"))
        .unwrap_or_else(|_| "C".into());
    let result = bus
        .call_future(
            Some(&owner),
            AUTHORITY_PATH,
            AUTHORITY_INTERFACE,
            "RegisterAuthenticationAgent",
            Some(&(subject.clone(), locale, AGENT_PATH).to_variant()),
            None,
            gio::DBusCallFlags::NO_AUTO_START,
            3000,
        )
        .await;
    if let Err(error) = result {
        let _ = bus.unregister_object(registration);
        return Err(error.to_string());
    }
    Ok(Registration {
        bus,
        owner,
        subject,
        object: registration,
        active,
    })
}

pub(crate) const CONTROL: &str = "io.Astal.Palobar.Polkit";
pub(crate) const CONTROL_PATH: &str = "/io/Astal/Palobar/Polkit";

#[derive(Default)]
struct State {
    agent: RefCell<Option<Registration>>,
    busy: Cell<bool>,
    error: RefCell<String>,
}

impl State {
    async fn apply(&self, app: &gtk::Application, enabled: bool) -> Result<(), String> {
        let registered = self.agent.borrow().is_some();
        if enabled && !registered {
            let agent = register(app).await?;
            self.agent.replace(Some(agent));
            eprintln!("[polkit] Authentication agent registered.");
        } else if !enabled && registered {
            let agent = self.agent.take().expect("registered agent");
            if let Err(error) = agent.unregister().await {
                self.agent.replace(Some(agent));
                return Err(error);
            }
            agent.close();
        }
        Ok(())
    }

    fn reply(&self) -> glib::Variant {
        (
            self.agent.borrow().is_some(),
            self.busy.get(),
            self.error.borrow().as_str(),
        )
            .to_variant()
    }
}

fn save_enabled(file: &gio::File, enabled: bool) -> Result<(), String> {
    let path = file.path().ok_or("Missing Palobar configuration path.")?;
    std::fs::create_dir_all(path.parent().ok_or("Missing configuration directory.")?)
        .map_err(|error| error.to_string())?;
    crate::config::update_config(file, |config| {
        config["polkitAgentEnabled"] = enabled.into();
        Ok(true)
    })
    .map_err(|error| error.to_string())
}

pub(crate) fn start(app: &gtk::Application) {
    if let Err(error) = start_control(app) {
        eprintln!("[polkit] Could not start authentication agent control: {error}");
    }
}

fn start_control(app: &gtk::Application) -> Result<(), String> {
    let connection = app.dbus_connection().ok_or("Session bus unavailable.")?;
    let node = gio::DBusNodeInfo::for_xml(
        r#"<node><interface name="io.Astal.Palobar.Polkit">
            <method name="GetState">
                <arg type="b" direction="out"/><arg type="b" direction="out"/><arg type="s" direction="out"/>
            </method>
            <method name="SetEnabled"><arg type="b" direction="in"/></method>
        </interface></node>"#,
    )
    .map_err(|error| error.to_string())?;
    let interface = node
        .lookup_interface(CONTROL)
        .ok_or("Missing control interface.")?;
    let file = gio::File::for_path(glib::user_config_dir().join("palobar/config.json"));
    let state = Rc::new(State::default());
    let control = connection
        .register_object(CONTROL_PATH, &interface)
        .method_call({
            let app = app.downgrade();
            let state = state.clone();
            let file = file.clone();
            move |_, _, _, _, method, parameters, call| {
                if method == "GetState" {
                    call.return_value(Some(&state.reply()));
                    return;
                }
                let Some(app) = app.upgrade().filter(|_| !state.busy.replace(true)) else {
                    call.return_dbus_error("io.Astal.Palobar.Polkit.Busy", "The agent is busy.");
                    return;
                };
                let enabled: bool = parameters.child_get(0);
                let state = state.clone();
                let file = file.clone();
                glib::spawn_future_local(async move {
                    let previous = state.agent.borrow().is_some();
                    let result = match state.apply(&app, enabled).await {
                        Ok(()) => match save_enabled(&file, enabled) {
                            Ok(()) => Ok(()),
                            Err(error) => {
                                if let Err(rollback) = state.apply(&app, previous).await {
                                    Err(format!("{error}. Could not restore the previous agent state. {rollback}"))
                                } else {
                                    Err(error)
                                }
                            }
                        },
                        Err(error) => Err(error),
                    };
                    state.busy.set(false);
                    match result {
                        Ok(()) => {
                            state.error.borrow_mut().clear();
                            call.return_value(None);
                        }
                        Err(error) => {
                            state.error.replace(error.clone());
                            call.return_dbus_error("io.Astal.Palobar.Polkit.Failed", &error);
                        }
                    }
                });
            }
        })
        .build()
        .map_err(|error| error.to_string())?;

    app.connect_shutdown({
        let state = state.clone();
        let control = Cell::new(Some(control));
        move |_| {
            if let Some(agent) = state.agent.take() {
                agent.close();
            }
            if let Some(control) = control.take() {
                let _ = connection.unregister_object(control);
            }
        }
    });
    let enabled = crate::config::read_config(&file)
        .map(|(config, _)| config["polkitAgentEnabled"].as_bool().unwrap_or(true))
        .map_err(|error| error.to_string())?;
    if enabled {
        state.busy.set(true);
        let app = app.clone();
        glib::spawn_future_local(async move {
            if let Err(error) = state.apply(&app, true).await {
                eprintln!("[polkit] Could not register authentication agent: {error}");
                state.error.replace(error);
            }
            state.busy.set(false);
        });
    }
    Ok(())
}
