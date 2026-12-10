use crate::compositor::{self, Action, Window, WindowId};
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

const BUS_NAME: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const PRIVATE: &str = "io.Palobar.Notifications";
const PRIVATE_PATH: &str = "/io/Palobar/Notifications";
const HISTORY_LIMIT: usize = 500;
const DISMISSED: u32 = 2;
const CLOSED: u32 = 3;
const EXPIRED: u32 = 1;
type Hints = HashMap<String, glib::Variant>;
type Notify = (String, u32, String, String, String, Vec<String>, Hints, i32);

pub(crate) async fn notify_user(summary: &str, body: &str) -> Result<(), String> {
    let bus = gio::bus_get_future(gio::BusType::Session)
        .await
        .map_err(|error| error.to_string())?;
    let hints = HashMap::from([(String::from("transient"), true.to_variant())]);
    let parameters = (
        String::from("Palobar"),
        0u32,
        String::from("dialog-warning-symbolic"),
        summary.to_owned(),
        body.to_owned(),
        Vec::<String>::new(),
        hints,
        5000i32,
    );
    bus.call_future(
        Some(BUS_NAME),
        PATH,
        BUS_NAME,
        "Notify",
        Some(&parameters.to_variant()),
        None,
        gio::DBusCallFlags::NO_AUTO_START,
        1000,
    )
    .await
    .map(|_| ())
    .map_err(|error| error.to_string())
}

const INTERFACES: &str = r#"<node>
<interface name="org.freedesktop.Notifications">
 <method name="GetCapabilities"><arg type="as" direction="out"/></method>
 <method name="Notify">
  <arg type="s" direction="in"/><arg type="u" direction="in"/><arg type="s" direction="in"/>
  <arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="as" direction="in"/>
  <arg type="a{sv}" direction="in"/><arg type="i" direction="in"/><arg type="u" direction="out"/>
 </method>
 <method name="CloseNotification"><arg type="u" direction="in"/></method>
 <method name="GetServerInformation">
  <arg type="s" direction="out"/><arg type="s" direction="out"/>
  <arg type="s" direction="out"/><arg type="s" direction="out"/>
 </method>
 <signal name="NotificationClosed"><arg type="u"/><arg type="u"/></signal>
</interface>
<interface name="io.Palobar.Notifications">
 <method name="Snapshot"><arg type="s" direction="out"/></method>
 <method name="GetUnread"><arg type="u" direction="out"/></method>
 <method name="GetDnd"><arg type="b" direction="out"/></method>
 <method name="ToggleDnd"><arg type="b" direction="out"/></method>
 <method name="Dismiss"><arg type="u" direction="in"/></method>
 <method name="Clear"/>
</interface></node>"#;

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct Notification {
    pub id: u32,
    pub time: i64,
    pub app_name: String,
    pub desktop_entry: String,
    pub app_icon: String,
    pub summary: String,
    pub body: String,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
pub struct Snapshot {
    pub dnd: bool,
    pub notifications: Vec<Notification>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Entry {
    notification: Notification,
    expires: Option<i64>,
    #[serde(skip)]
    transient: bool,
}

#[derive(Default, Deserialize, Serialize)]
struct History {
    entries: Vec<Entry>,
    next_id: u32,
    dnd: bool,
}

impl History {
    fn next_id(&mut self, replacement: u32) -> u32 {
        if replacement != 0
            && self
                .entries
                .iter()
                .any(|entry| entry.notification.id == replacement)
        {
            return replacement;
        }
        loop {
            self.next_id = self.next_id.wrapping_add(1).max(1);
            if !self
                .entries
                .iter()
                .any(|entry| entry.notification.id == self.next_id)
            {
                return self.next_id;
            }
        }
    }
}

#[derive(Default)]
struct PendingSave {
    history: Option<History>,
    closed: bool,
}

struct HistoryWriter {
    pending: Arc<(Mutex<PendingSave>, Condvar)>,
    worker: Cell<Option<thread::JoinHandle<()>>>,
}

impl HistoryWriter {
    fn new(path: PathBuf) -> std::io::Result<Self> {
        let pending = Arc::new((Mutex::new(PendingSave::default()), Condvar::new()));
        let worker = thread::Builder::new()
            .name("notification-history".into())
            .spawn({
                let pending = pending.clone();
                move || {
                    let (queue, ready) = &*pending;
                    loop {
                        let history = {
                            let queue = queue.lock().unwrap();
                            let mut queue = ready
                                .wait_while(queue, |queue| !queue.closed && queue.history.is_none())
                                .unwrap();
                            queue.history.take()
                        };
                        let Some(history) = history else { break };
                        if let Err(error) = save_history(&path, &history) {
                            eprintln!(
                                "[notifications] Could not save notification history: {error}"
                            );
                        }
                    }
                }
            })?;
        Ok(Self {
            pending,
            worker: Cell::new(Some(worker)),
        })
    }

    fn submit(&self, history: History) {
        let (queue, ready) = &*self.pending;
        queue.lock().unwrap().history = Some(history);
        ready.notify_one();
    }

    fn close(&self) {
        let (queue, ready) = &*self.pending;
        queue.lock().unwrap().closed = true;
        ready.notify_one();
    }

    fn join(&self) {
        if let Some(worker) = self.worker.take() {
            if worker.join().is_err() {
                eprintln!("[notifications] History writer stopped unexpectedly.");
            }
        }
    }
}

fn save_history(path: &Path, history: &History) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory)?;
    }
    gio::File::for_path(path).replace_contents(
        &serde_json::to_vec(history)?,
        None,
        false,
        gio::FileCreateFlags::PRIVATE,
        gio::Cancellable::NONE,
    )?;
    Ok(())
}

#[derive(Default)]
struct State {
    history: History,
    unread: HashSet<u32>,
    toasts: Vec<(u32, i64)>,
    dirty: bool,
}

struct Toasts {
    window: gtk::ApplicationWindow,
    list: gtk::Box,
}

pub struct Service {
    app: glib::WeakRef<gtk::Application>,
    connection: gio::DBusConnection,
    state: RefCell<State>,
    writer: HistoryWriter,
    badges: RefCell<Vec<glib::WeakRef<gtk::Label>>>,
    toasts: RefCell<Option<Toasts>>,
    registration: RefCell<Option<(gio::RegistrationId, gio::RegistrationId)>>,
    timer: RefCell<Option<glib::SourceId>>,
    owns_name: Cell<bool>,
    changing: Cell<bool>,
}

fn now() -> i64 {
    glib::real_time() / 1000
}

fn limit(mut text: String, len: usize) -> String {
    if text.len() > len {
        let mut end = len;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

impl Service {
    pub(crate) fn is_enabled(&self) -> bool {
        self.owns_name.get()
    }

    pub(crate) async fn set_enabled(self: &Rc<Self>, enabled: bool) -> Result<(), String> {
        if self.changing.get() {
            return Err("The notification service is already changing state.".into());
        }
        if enabled == self.owns_name.get() {
            return Ok(());
        }
        self.changing.set(true);
        let result = if enabled {
            self.enable().await
        } else {
            self.disable();
            Ok(())
        };
        self.changing.set(false);
        result
    }

    async fn enable(self: &Rc<Self>) -> Result<(), String> {
        let connection = &self.connection;
        let node = gio::DBusNodeInfo::for_xml(INTERFACES).map_err(|error| error.to_string())?;
        let public = node
            .lookup_interface(BUS_NAME)
            .ok_or("Missing notification interface")?;
        let private = node
            .lookup_interface(PRIVATE)
            .ok_or("Missing Palobar notification interface")?;
        let weak = Rc::downgrade(self);
        let public_id = connection
            .register_object(PATH, &public)
            .method_call(move |_, _, _, _, method, parameters, call| {
                if let Some(service) = weak.upgrade() {
                    service.public(method, parameters, call);
                }
            })
            .build()
            .map_err(|error| error.to_string())?;
        let weak = Rc::downgrade(self);
        let private_id = match connection
            .register_object(PRIVATE_PATH, &private)
            .method_call(move |_, _, _, _, method, parameters, call| {
                if let Some(service) = weak.upgrade() {
                    service.private(method, parameters, call);
                }
            })
            .build()
        {
            Ok(id) => id,
            Err(error) => {
                let _ = connection.unregister_object(public_id);
                return Err(error.to_string());
            }
        };
        let result = connection
            .call_future(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "RequestName",
                Some(&(BUS_NAME, 4u32).to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                1000,
            )
            .await;
        if !result
            .as_ref()
            .ok()
            .and_then(glib::Variant::get::<(u32,)>)
            .is_some_and(|(code,)| matches!(code, 1 | 4))
        {
            let _ = connection.unregister_object(public_id);
            let _ = connection.unregister_object(private_id);
            return Err(result
                .err()
                .map(|error| error.to_string())
                .unwrap_or_else(|| {
                    "Another application already owns org.freedesktop.Notifications".into()
                }));
        }
        self.registration.replace(Some((public_id, private_id)));
        self.owns_name.set(true);
        let ticking = self.clone();
        self.timer.replace(Some(glib::timeout_add_local(
            Duration::from_millis(250),
            move || {
                ticking.tick();
                glib::ControlFlow::Continue
            },
        )));
        Ok(())
    }

    fn disable(self: &Rc<Self>) {
        self.persist();
        if let Some(timer) = self.timer.take() {
            timer.remove();
        }
        if let Some((public, private)) = self.registration.take() {
            let _ = self.connection.unregister_object(public);
            let _ = self.connection.unregister_object(private);
        }
        if self.owns_name.replace(false) {
            self.connection.call(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "ReleaseName",
                Some(&(BUS_NAME,).to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                1000,
                gio::Cancellable::NONE,
                |result| {
                    if let Err(error) = result {
                        eprintln!("[notifications] {error}");
                    }
                },
            );
        }
        self.state.borrow_mut().toasts.clear();
        self.render_toasts();
    }

    pub(crate) fn unread_count(&self) -> u32 {
        self.state.borrow().unread.len() as u32
    }
    fn update_badges(&self) {
        let count = self.state.borrow().unread.len();
        let text = count.to_string();
        self.badges.borrow_mut().retain(|badge| {
            let Some(badge) = badge.upgrade() else {
                return false;
            };
            badge.set_visible(count != 0);
            badge.set_text(&text);
            true
        });
    }

    pub fn add_badge(&self, badge: &gtk::Label) {
        self.badges.borrow_mut().push(badge.downgrade());
        self.update_badges();
    }

    fn mark_read(&self) {
        if !self.state.borrow().unread.is_empty() {
            self.state.borrow_mut().unread.clear();
            self.update_badges();
        }
    }

    fn notify(
        self: &Rc<Self>,
        (name, replaces, icon, summary, body, _, hints, timeout): Notify,
    ) -> u32 {
        let time = now();
        let mut state = self.state.borrow_mut();
        let id = state.history.next_id(replaces);
        state
            .history
            .entries
            .retain(|entry| entry.notification.id != id);
        let notification = Notification {
            id,
            time: time / 1000,
            app_name: limit(name, 512),
            desktop_entry: limit(
                hints
                    .get("desktop-entry")
                    .and_then(glib::Variant::get)
                    .unwrap_or_default(),
                512,
            ),
            app_icon: limit(icon, 1024),
            summary: limit(summary, 2048),
            body: limit(body, 8192),
        };
        let transient = hints
            .get("transient")
            .and_then(glib::Variant::get::<bool>)
            .unwrap_or(false);
        state.history.entries.push(Entry {
            notification,
            expires: (timeout > 0).then_some(time + i64::from(timeout)),
            transient,
        });
        state.dirty = true;
        let overflow = (state.history.entries.len() > HISTORY_LIMIT)
            .then(|| state.history.entries[0].notification.id);
        if !self
            .app
            .upgrade()
            .is_some_and(|app| crate::calendar::is_open(&app))
        {
            state.unread.insert(id);
        }
        let toast = !state.history.dnd;
        if toast {
            state.toasts.retain(|(key, _)| *key != id);
            state
                .toasts
                .insert(0, (id, glib::monotonic_time() + 5_000_000));
            state.toasts.truncate(3);
        }
        drop(state);
        if let Some(old) = overflow {
            self.close(&[old], EXPIRED);
        } else {
            self.update_badges();
            if toast {
                self.render_toasts();
            }
        }
        id
    }

    fn close(self: &Rc<Self>, ids: &[u32], reason: u32) -> bool {
        let mut state = self.state.borrow_mut();
        let mut removed = Vec::new();
        state.history.entries.retain(|entry| {
            if ids.contains(&entry.notification.id) {
                removed.push(entry.notification.id);
                false
            } else {
                true
            }
        });
        if removed.is_empty() {
            return false;
        }
        state.dirty = true;
        state.unread.retain(|id| !ids.contains(id));
        state.toasts.retain(|(id, _)| !ids.contains(id));
        drop(state);
        for id in removed {
            let _ = self.connection.emit_signal(
                None,
                PATH,
                BUS_NAME,
                "NotificationClosed",
                Some(&(id, reason).to_variant()),
            );
        }
        self.update_badges();
        self.render_toasts();
        true
    }

    fn hide_toast(self: &Rc<Self>, id: u32) {
        self.state.borrow_mut().toasts.retain(|(key, _)| *key != id);
        self.render_toasts();
    }

    fn render_toasts(self: &Rc<Self>) {
        let visible: Vec<_> = {
            let state = self.state.borrow();
            state
                .toasts
                .iter()
                .filter_map(|(id, _)| {
                    state
                        .history
                        .entries
                        .iter()
                        .find(|entry| entry.notification.id == *id)
                        .map(|entry| entry.notification.clone())
                })
                .collect()
        };
        if visible.is_empty() {
            if let Some(toasts) = self.toasts.borrow_mut().take() {
                toasts.window.close();
            }
            return;
        }
        let mut toasts = self.toasts.borrow_mut();
        if toasts.is_none() {
            let Some(app) = self.app.upgrade() else {
                return;
            };
            let Some(monitor) = gdk::Display::default()
                .and_then(|display| display.monitors().item(0))
                .and_downcast::<gdk::Monitor>()
            else {
                return;
            };
            let window = gtk::ApplicationWindow::builder()
                .application(&app)
                .title("Notifications")
                .build();
            window.add_css_class("notification-toast-window");
            window.init_layer_shell();
            window.set_namespace(Some("notification-toasts"));
            window.set_monitor(Some(&monitor));
            window.set_anchor(Edge::Top, true);
            window.set_margin(Edge::Top, 8);
            window.set_layer(Layer::Top);
            window.set_keyboard_mode(KeyboardMode::None);
            let list = gtk::Box::new(gtk::Orientation::Vertical, 8);
            window.set_child(Some(&list));
            *toasts = Some(Toasts { window, list });
        }
        let Some(toasts) = toasts.as_ref() else {
            return;
        };
        while let Some(child) = toasts.list.first_child() {
            toasts.list.remove(&child);
        }
        for item in visible {
            let card = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            card.add_css_class("notification-toast-card");
            let content = gtk::Box::new(gtk::Orientation::Vertical, 4);
            let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            header.append(&app_icon(&item));
            let title = gtk::Label::builder()
                .label(&item.summary)
                .hexpand(true)
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .max_width_chars(38)
                .build();
            title.add_css_class("notification-toast-title");
            header.append(&title);
            let dismiss = gtk::Button::builder()
                .icon_name("window-close-symbolic")
                .tooltip_text("Hide Notification")
                .build();
            dismiss.add_css_class("notification-toast-dismiss");
            dismiss.set_valign(gtk::Align::Start);
            let weak = Rc::downgrade(self);
            let id = item.id;
            dismiss.connect_clicked(move |_| {
                if let Some(service) = weak.upgrade() {
                    service.hide_toast(id);
                }
            });
            content.append(&header);
            if !item.body.is_empty() {
                content.append(
                    &gtk::Label::builder()
                        .label(&item.body)
                        .xalign(0.0)
                        .wrap(true)
                        .wrap_mode(gtk::pango::WrapMode::WordChar)
                        .max_width_chars(42)
                        .build(),
                );
            }
            card.append(&focus_target(&content, &item, false));
            card.append(&dismiss);
            toasts.list.append(&card);
        }
        toasts.window.present();
    }

    fn persist(&self) {
        let mut state = self.state.borrow_mut();
        if !std::mem::take(&mut state.dirty) {
            return;
        }
        self.writer.submit(History {
            entries: state
                .history
                .entries
                .iter()
                .filter(|entry| !entry.transient)
                .cloned()
                .collect(),
            next_id: state.history.next_id,
            dnd: state.history.dnd,
        });
    }

    pub(crate) fn finish_saving(&self) {
        self.writer.close();
        self.writer.join();
    }

    fn tick(self: &Rc<Self>) {
        let time = now();
        let expired: Vec<_> = self
            .state
            .borrow()
            .history
            .entries
            .iter()
            .filter(|entry| entry.expires.is_some_and(|deadline| time >= deadline))
            .map(|entry| entry.notification.id)
            .collect();
        if !expired.is_empty() {
            self.close(&expired, EXPIRED);
        }
        let changed = {
            let mut state = self.state.borrow_mut();
            let length = state.toasts.len();
            let time = glib::monotonic_time();
            state.toasts.retain(|(_, deadline)| time < *deadline);
            state.toasts.len() != length
        };
        if changed {
            self.render_toasts();
        }
        self.persist();
    }

    fn public(
        self: &Rc<Self>,
        method: &str,
        parameters: glib::Variant,
        call: gio::DBusMethodInvocation,
    ) {
        match method {
            "GetCapabilities" => {
                call.return_value(Some(&(vec!["body", "persistence"],).to_variant()))
            }
            "GetServerInformation" => call.return_value(Some(
                &(
                    "Palobar",
                    "Palobar",
                    include_str!("../VERSION").trim(),
                    "1.3",
                )
                    .to_variant(),
            )),
            "Notify" => {
                let Some(data) = parameters.get::<Notify>() else {
                    call.return_dbus_error(
                        "org.freedesktop.DBus.Error.InvalidArgs",
                        "Invalid notification",
                    );
                    return;
                };
                call.return_value(Some(&(self.notify(data),).to_variant()));
            }
            "CloseNotification" => {
                if parameters
                    .get::<(u32,)>()
                    .is_some_and(|(id,)| self.close(&[id], CLOSED))
                {
                    call.return_value(None);
                } else {
                    call.return_dbus_error(
                        "org.freedesktop.Notifications.Error.InvalidNotification",
                        "Notification does not exist",
                    );
                }
            }
            _ => call.return_dbus_error(
                "org.freedesktop.DBus.Error.UnknownMethod",
                "Unknown notification method",
            ),
        }
    }

    fn private(
        self: &Rc<Self>,
        method: &str,
        parameters: glib::Variant,
        call: gio::DBusMethodInvocation,
    ) {
        match method {
            "Snapshot" => {
                self.mark_read();
                let state = self.state.borrow();
                let snapshot = Snapshot {
                    dnd: state.history.dnd,
                    notifications: state
                        .history
                        .entries
                        .iter()
                        .map(|entry| entry.notification.clone())
                        .collect(),
                };
                match serde_json::to_string(&snapshot) {
                    Ok(data) => call.return_value(Some(&(data,).to_variant())),
                    Err(error) => call
                        .return_dbus_error("org.freedesktop.DBus.Error.Failed", &error.to_string()),
                }
            }
            "GetUnread" => call.return_value(Some(
                &(self.state.borrow().unread.len() as u32,).to_variant(),
            )),
            "GetDnd" => call.return_value(Some(&(self.state.borrow().history.dnd,).to_variant())),
            "ToggleDnd" => {
                let mut state = self.state.borrow_mut();
                state.history.dnd = !state.history.dnd;
                state.dirty = true;
                let enabled = state.history.dnd;
                if enabled {
                    state.toasts.clear();
                }
                drop(state);
                self.render_toasts();
                call.return_value(Some(&(enabled,).to_variant()));
            }
            "Dismiss" => {
                if let Some((id,)) = parameters.get::<(u32,)>() {
                    self.close(&[id], DISMISSED);
                }
                call.return_value(None);
            }
            "Clear" => {
                let ids: Vec<_> = self
                    .state
                    .borrow()
                    .history
                    .entries
                    .iter()
                    .map(|entry| entry.notification.id)
                    .collect();
                self.close(&ids, DISMISSED);
                call.return_value(None);
            }
            _ => call.return_dbus_error(
                "org.freedesktop.DBus.Error.UnknownMethod",
                "Unknown Palobar notification method",
            ),
        }
    }
}

fn desktop_id(id: &str) -> &str {
    let id = id.trim();
    id.strip_suffix(".desktop").unwrap_or(id)
}

impl Notification {
    pub(crate) fn desktop_id(&self) -> &str {
        desktop_id(&self.desktop_entry)
    }
}

fn first_window_for(windows: &[Window], app_id: &str) -> Option<WindowId> {
    let app_id = desktop_id(app_id);
    if app_id.is_empty() {
        return None;
    }
    windows.iter().find_map(|window| {
        window
            .app_id
            .as_deref()
            .filter(|id| desktop_id(id).eq_ignore_ascii_case(app_id))
            .map(|_| window.id)
    })
}

async fn focus_window(app_id: String) -> Result<bool, String> {
    gio::spawn_blocking(move || -> compositor::Result<bool> {
        let backend = compositor::active()?;
        let windows = backend.windows()?;
        let Some(id) = first_window_for(&windows, &app_id) else {
            return Ok(false);
        };
        backend.execute(Action::FocusWindow(id))?;
        Ok(true)
    })
    .await
    .map_err(|_| "Window focus worker failed".to_owned())?
    .map_err(|error| error.to_string())
}

pub(crate) fn focus_target(
    content: &gtk::Box,
    notification: &Notification,
    close_popup: bool,
) -> gtk::Widget {
    content.set_hexpand(true);
    let app_id = notification.desktop_id();
    if app_id.is_empty() {
        return content.clone().upcast();
    }
    let button = gtk::Button::builder()
        .child(content)
        .hexpand(true)
        .tooltip_text("Focus Application Window")
        .build();
    button.add_css_class("notification-focus");
    button.set_cursor_from_name(Some("pointer"));
    let app_id = app_id.to_owned();
    let pending = Rc::new(Cell::new(false));
    button.connect_clicked(move |button| {
        if pending.replace(true) {
            return;
        }
        let popup = if close_popup {
            button
                .root()
                .and_downcast::<gtk::Window>()
                .map(|window| window.downgrade())
        } else {
            None
        };
        let (app_id, pending) = (app_id.clone(), pending.clone());
        glib::spawn_future_local(async move {
            let result = focus_window(app_id).await;
            pending.set(false);
            match result {
                Ok(true) => {
                    if let Some(window) = popup.and_then(|window| window.upgrade()) {
                        window.close();
                    }
                }
                Ok(false) => {}
                Err(error) => {
                    eprintln!("[notifications] Could not focus the application window: {error}")
                }
            }
        });
    });
    button.upcast()
}

pub fn app_icon(notification: &Notification) -> gtk::Image {
    let desktop = notification.desktop_id();
    let desktop_icon = (!desktop.is_empty())
        .then(|| gio::DesktopAppInfo::new(&format!("{desktop}.desktop")))
        .flatten()
        .and_then(|info| info.icon());
    let image = if let Some(icon) = desktop_icon {
        gtk::Image::from_gicon(&icon)
    } else if notification.app_icon.starts_with('/') || notification.app_icon.starts_with("file://")
    {
        let icon = gio::FileIcon::new(&gio::File::for_commandline_arg(&notification.app_icon));
        gtk::Image::from_gicon(&icon)
    } else {
        let found = gdk::Display::default().is_some_and(|display| {
            gtk::IconTheme::for_display(&display).has_icon(&notification.app_icon)
        });
        gtk::Image::from_icon_name(if found {
            &notification.app_icon
        } else {
            "dialog-information-symbolic"
        })
    };
    image.set_pixel_size(24);
    image
}

fn load_history(path: &Path) -> State {
    let mut history: History = std::fs::read(path)
        .ok()
        .and_then(|data| serde_json::from_slice(&data).ok())
        .unwrap_or_default();
    history
        .entries
        .retain(|entry| entry.expires.is_none_or(|expiry| expiry > now()));
    if history.entries.len() > HISTORY_LIMIT {
        history
            .entries
            .drain(..history.entries.len() - HISTORY_LIMIT);
    }
    let unread = history
        .entries
        .iter()
        .map(|entry| entry.notification.id)
        .collect();
    State {
        history,
        unread,
        ..State::default()
    }
}

pub fn start(app: &gtk::Application) -> Result<Rc<Service>, String> {
    let connection = app.dbus_connection().ok_or("No session D-Bus connection")?;
    let path = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| glib::home_dir().join(".local/state"))
        .join("palobar/notifications.json");
    let service = Rc::new(Service {
        app: app.downgrade(),
        connection: connection.clone(),
        state: RefCell::default(),
        writer: HistoryWriter::new(path.clone()).map_err(|error| error.to_string())?,
        badges: RefCell::default(),
        toasts: RefCell::default(),
        registration: RefCell::default(),
        timer: RefCell::default(),
        owns_name: Cell::default(),
        changing: Cell::new(true),
    });
    let startup = service.clone();
    let enable = glib::spawn_future_local(async move {
        match gio::spawn_blocking(move || load_history(&path)).await {
            Ok(state) => {
                startup.state.replace(state);
                startup.update_badges();
                if let Err(error) = startup.enable().await {
                    eprintln!("[notifications] {error}");
                }
            }
            Err(_) => eprintln!("[notifications] Could not load notification history."),
        }
        startup.changing.set(false);
    });
    let shutdown = service.clone();
    app.connect_shutdown(move |_| {
        enable.abort();
        shutdown.disable();
        shutdown.writer.close();
    });
    Ok(service)
}

pub async fn request(
    method: &str,
    parameters: Option<&glib::Variant>,
) -> Result<glib::Variant, glib::Error> {
    let connection = gio::bus_get_future(gio::BusType::Session).await?;
    connection
        .call_future(
            Some(crate::bar::APP_ID),
            PRIVATE_PATH,
            PRIVATE,
            method,
            parameters,
            None,
            gio::DBusCallFlags::NO_AUTO_START,
            1000,
        )
        .await
}

pub async fn dnd(toggle: bool) -> Option<bool> {
    request(if toggle { "ToggleDnd" } else { "GetDnd" }, None)
        .await
        .ok()?
        .get::<(bool,)>()
        .map(|(dnd,)| dnd)
}

#[cfg(test)]
mod tests {
    use super::{first_window_for, limit, load_history, History, HistoryWriter, Window};
    use crate::compositor::WindowId;

    #[test]
    fn history_writer_flushes_latest_snapshot_on_shutdown() {
        let directory = std::env::temp_dir().join(format!(
            "palobar-notifications-{}",
            gtk::glib::uuid_string_random()
        ));
        let path = directory.join("notifications.json");
        let writer = HistoryWriter::new(path.clone()).unwrap();
        for next_id in 1..=20 {
            writer.submit(History {
                next_id,
                dnd: next_id == 20,
                ..History::default()
            });
        }
        writer.close();
        writer.join();

        let saved = load_history(&path).history;
        assert_eq!(saved.next_id, 20);
        assert!(saved.dnd);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn notification_selects_the_first_matching_window() {
        let window = |id, app_id: Option<&str>| Window {
            id: WindowId::for_test(id),
            app_id: app_id.map(str::to_owned),
            title: None,
            pid: None,
            workspace_id: None,
            is_focused: false,
            layout_position: None,
        };
        let windows = [
            window(3, None),
            window(4, Some("org.example.Other")),
            window(9, Some("org.example.App")),
            window(2, Some("org.example.App")),
        ];
        assert_eq!(
            first_window_for(&windows, "org.example.App.desktop"),
            Some(windows[2].id)
        );
        assert_eq!(first_window_for(&windows, "org.example.Missing"), None);
        assert_eq!(first_window_for(&windows, ""), None);
    }

    #[test]
    fn notification_ids_never_use_zero_even_after_wrapping() {
        let mut history = History {
            next_id: u32::MAX,
            ..History::default()
        };
        assert_eq!(history.next_id(0), 1);
        assert_eq!(history.next_id(0), 2);
    }

    #[test]
    fn truncation_preserves_utf8() {
        assert_eq!(limit("123é".into(), 4), "123");
    }
}
