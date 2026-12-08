use super::{desktop_services, label};
use crate::compositor::{self, Action, KeyboardLayouts as Layouts};
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

type Services = &'static [(&'static str, &'static [&'static str])];
const IBUS: Services = &[("org.freedesktop.IBus", &["ibus-setup"])];
const FCITX: Services = &[
    (
        "org.fcitx.Fcitx5",
        &["fcitx5-configtool", "fcitx5-config-qt"],
    ),
    (
        "org.fcitx.Fcitx",
        &["fcitx-configtool", "fcitx-config-gtk3", "fcitx-config"],
    ),
];

fn alert(window: &glib::WeakRef<gtk::ApplicationWindow>, title: &str, detail: &str) {
    let Some(window) = window.upgrade() else {
        return;
    };
    let dialog = gtk::MessageDialog::builder()
        .transient_for(&window)
        .modal(true)
        .destroy_with_parent(true)
        .buttons(gtk::ButtonsType::Close)
        .text(title)
        .secondary_text(detail)
        .build();
    dialog.connect_response(|dialog, _| dialog.destroy());
    dialog.present();
}

mod registry {
    use std::ffi::{c_char, c_uint, CStr};

    #[repr(C)]
    struct Context {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct Layout {
        _private: [u8; 0],
    }

    #[link(name = "xkbregistry")]
    extern "C" {
        fn rxkb_context_new(flags: c_uint) -> *mut Context;
        fn rxkb_context_parse_default_ruleset(context: *mut Context) -> bool;
        fn rxkb_context_unref(context: *mut Context) -> *mut Context;
        fn rxkb_layout_first(context: *mut Context) -> *mut Layout;
        fn rxkb_layout_next(layout: *mut Layout) -> *mut Layout;
        fn rxkb_layout_get_name(layout: *mut Layout) -> *const c_char;
        fn rxkb_layout_get_variant(layout: *mut Layout) -> *const c_char;
        fn rxkb_layout_get_description(layout: *mut Layout) -> *const c_char;
    }

    pub(super) fn layouts() -> Vec<String> {
        // The registry owns the layouts and their strings until the context is released.
        unsafe {
            let context = rxkb_context_new(0);
            if context.is_null() {
                return Vec::new();
            }
            let mut rows = Vec::new();
            if rxkb_context_parse_default_ruleset(context) {
                let read = |text: *const c_char| {
                    (!text.is_null()).then(|| CStr::from_ptr(text).to_string_lossy().into_owned())
                };
                let mut layout = rxkb_layout_first(context);
                while !layout.is_null() {
                    if let Some(mut code) = read(rxkb_layout_get_name(layout)) {
                        if let Some(variant) = read(rxkb_layout_get_variant(layout)) {
                            code.push_str(" / ");
                            code.push_str(&variant);
                        }
                        if let Some(description) = read(rxkb_layout_get_description(layout)) {
                            code.push_str(" — ");
                            code.push_str(&description);
                        }
                        rows.push(code);
                    }
                    layout = rxkb_layout_next(layout);
                }
            }
            rxkb_context_unref(context);
            rows.sort_unstable();
            rows
        }
    }
}

fn show_registry(parent: &gtk::ApplicationWindow, rows: Vec<String>) {
    let dialog = gtk::Dialog::builder()
        .title("XKB Keyboard Layouts")
        .transient_for(parent)
        .modal(true)
        .destroy_with_parent(true)
        .default_width(640)
        .default_height(480)
        .build();
    dialog.add_button("Close", gtk::ResponseType::Close);
    dialog.connect_response(|dialog, _| dialog.destroy());

    let content = dialog.content_area();
    content.set_spacing(8);
    content.add_css_class("prefs-page-body");
    let search = gtk::SearchEntry::builder()
        .placeholder_text("Search by code, variant, or name")
        .build();
    content.append(&search);
    content.append(&label(
        "Layout code / variant code — Description",
        "prefs-muted",
    ));
    let view = gtk::TextView::builder()
        .editable(false)
        .cursor_visible(false)
        .wrap_mode(gtk::WrapMode::WordChar)
        .build();
    let buffer = view.buffer();
    content.append(
        &gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&view)
            .build(),
    );
    buffer.set_text(&rows.join("\n"));
    search.connect_search_changed(move |search| {
        let query = search.text().trim().to_lowercase();
        let matches = rows
            .iter()
            .filter(|row| row.to_lowercase().contains(&query))
            .map(String::as_str)
            .collect::<Vec<_>>();
        if matches.is_empty() {
            buffer.set_text("No matching layouts.");
        } else {
            buffer.set_text(&matches.join("\n"));
        }
    });
    dialog.present();
    search.grab_focus();
}

fn group(page: &gtk::Box, title: &str, description: Option<&str>) -> gtk::Box {
    page.append(&label(title, "prefs-group-title"));
    if let Some(description) = description {
        page.append(&label(description, "prefs-muted"));
    }
    let group = gtk::Box::new(gtk::Orientation::Vertical, 0);
    group.add_css_class("prefs-group");
    page.append(&group);
    group
}

fn row(group: &gtk::Box, last: bool) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.add_css_class("prefs-row");
    if last {
        row.add_css_class("last");
    }
    group.append(&row);
    row
}

fn render_layouts(
    group: &gtk::Box,
    window: &glib::WeakRef<gtk::ApplicationWindow>,
    result: Result<Layouts, String>,
) {
    while let Some(child) = group.first_child() {
        group.remove(&child);
    }
    let layouts = match result {
        Ok(layouts) if !layouts.names.is_empty() => layouts,
        Ok(_) => {
            row(group, true).append(&label("No keyboard layouts found", "prefs-muted"));
            return;
        }
        Err(error) => {
            row(group, true).append(&label(
                &format!("Could not load keyboard layouts. {error}"),
                "prefs-muted",
            ));
            return;
        }
    };
    for (index, name) in layouts.names.iter().enumerate() {
        let title = if layouts.names.iter().filter(|&other| other == name).count() > 1 {
            format!("{name} ({})", index + 1)
        } else {
            name.clone()
        };
        let row = row(group, index + 1 == layouts.names.len());
        let name = label(&title, "prefs-row-title");
        name.set_hexpand(true);
        row.append(&name);
        let active = index == layouts.current_idx;
        let button = gtk::Button::with_label(if active { "Active" } else { "Select" });
        button.add_css_class("prefs-btn");
        button.set_sensitive(!active);
        let tooltip = if active {
            "Current keyboard layout".to_owned()
        } else {
            format!("Switch to {title}")
        };
        button.set_tooltip_text(Some(&tooltip));
        button.connect_clicked({
            let group = group.downgrade();
            let window = window.clone();
            move |_| {
                if let Some(group) = group.upgrade() {
                    refresh(&group, &window, Some(index));
                }
            }
        });
        row.append(&button);
    }
}

fn refresh(
    group: &gtk::Box,
    window: &glib::WeakRef<gtk::ApplicationWindow>,
    switch_to: Option<usize>,
) {
    if !group.is_sensitive() {
        return;
    }
    group.set_sensitive(false);
    let group = group.downgrade();
    let window = window.clone();
    glib::spawn_future_local(async move {
        if let Some(index) = switch_to {
            if let Err(error) = compositor::query(move |backend| {
                backend.execute(Action::SwitchKeyboardLayout(index))
            })
            .await
            {
                alert(
                    &window,
                    "Could not switch keyboard layout",
                    &error.to_string(),
                );
            }
        }
        let layouts = compositor::query(|backend| backend.keyboard_layouts())
            .await
            .map_err(|error| error.to_string());
        if let Some(group) = group.upgrade() {
            render_layouts(&group, &window, layouts);
            group.set_sensitive(true);
        }
    });
}

#[derive(Default)]
struct InputState {
    running: Cell<u8>,
    command: RefCell<Option<PathBuf>>,
    configuring: Cell<bool>,
}

fn input_source(
    page: &gtk::Box,
    group: &gtk::Box,
    window: &glib::WeakRef<gtk::ApplicationWindow>,
    name: &'static str,
    services: Services,
    last: bool,
) {
    let row = row(group, last);
    let status = label("", "prefs-row-title");
    status.set_hexpand(true);
    row.append(&status);
    let configure = gtk::Button::with_mnemonic(&format!("Configure _{name}"));
    configure.set_sensitive(false);
    configure.add_css_class("prefs-btn");
    row.append(&configure);
    let state = Rc::new(InputState::default());
    let sync = {
        let state = state.clone();
        let status = status.downgrade();
        let configure = configure.downgrade();
        move || {
            let active = services
                .iter()
                .enumerate()
                .find(|(index, _)| state.running.get() & (1 << index) != 0);
            let tools = active.map(|(_, (_, tools))| *tools).unwrap_or_default();
            let command = tools.iter().find_map(glib::find_program_in_path);
            let missing = tools
                .first()
                .filter(|_| command.is_none())
                .map(|tool| format!("Install {tool} to configure {name}"));
            if let Some(status) = status.upgrade() {
                status.set_text(&if active.is_some() {
                    format!("{name} is running")
                } else {
                    format!("{name} is not running")
                });
            }
            if let Some(configure) = configure.upgrade() {
                configure.set_sensitive(command.is_some() && !state.configuring.get());
                configure.set_tooltip_text(missing.as_deref());
            }
            state.command.replace(command);
        }
    };
    let watchers = Rc::new(RefCell::new(Vec::new()));
    let connecting = Rc::new(RefCell::new(None::<glib::JoinHandle<()>>));
    page.connect_map({
        let state = state.clone();
        let watchers = watchers.clone();
        let connecting = connecting.clone();
        let sync = sync.clone();
        let status = status.downgrade();
        let configure = configure.downgrade();
        move |_| {
            if let Some(status) = status.upgrade() {
                status.set_text(&format!("Checking {name}…"));
            }
            if let Some(configure) = configure.upgrade() {
                configure.set_sensitive(false);
            }
            let (state, watchers, sync) = (state.clone(), watchers.clone(), sync.clone());
            connecting.replace(Some(glib::spawn_future_local(async move {
                let Ok(connection) = gio::bus_get_future(gio::BusType::Session).await else {
                    sync();
                    return;
                };
                watchers
                    .borrow_mut()
                    .extend(services.iter().enumerate().map(|(index, (bus, _))| {
                        let bit = 1 << index;
                        gio::bus_watch_name_on_connection(
                            &connection,
                            bus,
                            gio::BusNameWatcherFlags::NONE,
                            {
                                let state = state.clone();
                                let sync = sync.clone();
                                move |_, _, _| {
                                    state.running.set(state.running.get() | bit);
                                    sync();
                                }
                            },
                            {
                                let state = state.clone();
                                let sync = sync.clone();
                                move |_, _| {
                                    state.running.set(state.running.get() & !bit);
                                    sync();
                                }
                            },
                        )
                    }));
            })));
        }
    });
    page.connect_unmap({
        let state = state.clone();
        move |_| {
            if let Some(connection) = connecting.take() {
                connection.abort();
            }
            for watcher in watchers.take() {
                gio::bus_unwatch_name(watcher);
            }
            state.running.set(0);
            state.command.replace(None);
        }
    });
    configure.connect_clicked({
        let window = window.clone();
        move |_| {
            let Some(command) = state.command.borrow().clone() else {
                return;
            };
            let title = format!("Could not configure {name}");
            match gio::Subprocess::newv(&[command.as_os_str()], gio::SubprocessFlags::NONE) {
                Ok(process) => {
                    state.configuring.set(true);
                    sync();
                    let state = state.clone();
                    let sync = sync.clone();
                    let window = window.clone();
                    glib::spawn_future_local(async move {
                        if let Err(error) = process.wait_check_future().await {
                            alert(&window, &title, &error.to_string());
                        }
                        state.configuring.set(false);
                        sync();
                    });
                }
                Err(error) => alert(&window, &title, &error.to_string()),
            }
        }
    });
}

async fn shortcut_backend_status() -> String {
    let unknown = "Could not check the Palobar shortcut service.";
    let Ok(bus) = gio::bus_get_future(gio::BusType::Session).await else {
        return unknown.into();
    };
    let reply = bus
        .call_future(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "NameHasOwner",
            Some(&(crate::shortcut_portal::APP_ID,).to_variant()),
            Some(glib::VariantTy::new("(b)").unwrap()),
            gio::DBusCallFlags::NO_AUTO_START,
            2000,
        )
        .await;
    match reply.map(|reply| reply.child_get::<bool>(0)) {
        Ok(true) => "The Palobar shortcut service is running.".into(),
        Ok(false) => "The Palobar shortcut service is stopped.".into(),
        Err(_) => unknown.into(),
    }
}

async fn global_shortcuts_status() -> String {
    let Ok(bus) = gio::bus_get_future(gio::BusType::Session).await else {
        return "Could not connect to the session bus to check Global Shortcuts.".into();
    };
    let result = bus
        .call_future(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.DBus.Properties",
            "Get",
            Some(&("org.freedesktop.portal.GlobalShortcuts", "version").to_variant()),
            Some(glib::VariantTy::new("(v)").unwrap()),
            gio::DBusCallFlags::NONE,
            2000,
        )
        .await;
    match result {
        Ok(reply)
            if reply
                .child_get::<glib::Variant>(0)
                .get::<u32>()
                .is_some_and(|version| version > 0) =>
        {
            "The Global Shortcuts portal is available.".into()
        }
        Err(error)
            if error.matches(gio::DBusError::TimedOut)
                || error.matches(gio::IOErrorEnum::TimedOut) =>
        {
            "The Global Shortcuts portal did not respond.".into()
        }
        _ => "The Global Shortcuts portal is unavailable.".into(),
    }
}

fn accelerator_list(text: &str) -> Result<Vec<String>, String> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut shortcuts = Vec::new();
    for item in text.split(',').map(str::trim) {
        let (key, modifiers) = gtk::accelerator_parse(item)
            .filter(|(key, modifiers)| gtk::accelerator_valid(*key, *modifiers))
            .ok_or_else(|| format!("Invalid shortcut: {item}"))?;
        let accelerator = gtk::accelerator_name(key, modifiers).to_string();
        if !shortcuts.contains(&accelerator) {
            shortcuts.push(accelerator);
        }
    }
    Ok(shortcuts)
}

fn shortcut_header(app_id: &str) -> gtk::Box {
    let section = gtk::Box::new(gtk::Orientation::Vertical, 0);
    section.add_css_class("prefs-group");
    let header = row(&section, false);
    let desktop = gio::DesktopAppInfo::new(&format!("{app_id}.desktop"));
    if let Some(icon) = desktop.as_ref().and_then(|app| app.icon()) {
        header.append(&gtk::Image::from_gicon(&icon));
    }
    let identity = gtk::Box::new(gtk::Orientation::Vertical, 2);
    if let Some(desktop) = desktop {
        identity.append(&label(&desktop.display_name(), "prefs-row-title"));
    }
    identity.append(&label(app_id, "prefs-muted"));
    header.append(&identity);
    section
}

pub(crate) fn shortcut_editor(
    app_id: &str,
    bindings: impl IntoIterator<Item = (String, crate::shortcut_portal::SavedShortcut)>,
) -> (gtk::Box, Vec<(String, String, gtk::Entry)>) {
    let section = shortcut_header(app_id);
    let (editor, entries) = shortcut_fields(bindings);
    section.append(&editor);
    (section, entries)
}

fn shortcut_fields(
    bindings: impl IntoIterator<Item = (String, crate::shortcut_portal::SavedShortcut)>,
) -> (gtk::Box, Vec<(String, String, gtk::Entry)>) {
    let section = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let mut entries = Vec::new();
    for (id, binding) in bindings {
        let item = row(&section, false);
        let description = label(&binding.description, "prefs-row-title");
        description.set_hexpand(true);
        item.append(&description);
        let entry = gtk::Entry::builder()
            .text(binding.accelerator)
            .placeholder_text("Disabled")
            .build();
        entry.update_property(&[gtk::accessible::Property::Label(&binding.description)]);
        item.append(&entry);
        let record = gtk::ToggleButton::with_label("Record");
        item.append(&record);
        record.connect_toggled(|button| {
            button.set_label(if button.is_active() {
                "Press a Shortcut…"
            } else {
                "Record"
            });
            if button.is_active() {
                button.grab_focus();
            }
        });
        record.connect_has_focus_notify(|button| {
            if !button.has_focus() {
                button.set_active(false);
            }
        });
        let keys = gtk::EventControllerKey::new();
        let weak_entry = entry.downgrade();
        keys.connect_key_pressed(move |controller, key, _, mods| {
            let Some(button) = controller.widget().and_downcast::<gtk::ToggleButton>() else {
                return glib::Propagation::Proceed;
            };
            if !button.is_active() {
                return glib::Propagation::Proceed;
            }
            let mods = mods & gtk::accelerator_get_default_mod_mask();
            if key == gdk::Key::Escape {
                button.set_active(false);
            } else if gtk::accelerator_valid(key, mods) {
                if let Some(entry) = weak_entry.upgrade() {
                    entry.set_text(&gtk::accelerator_name(key.to_lower(), mods));
                }
                button.set_active(false);
            }
            glib::Propagation::Stop
        });
        record.add_controller(keys);
        entries.push((id, binding.description, entry));
    }
    (section, entries)
}

pub(super) fn global_shortcuts(page: &gtk::Box) {
    let service = group(page, "Service Status", None);
    let status_row = row(&service, true);
    let statuses = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let backend = desktop_services::status(page, shortcut_backend_status);
    backend.remove_css_class("prefs-muted");
    backend.add_css_class("prefs-row-title");
    statuses.append(&backend);
    statuses.append(&desktop_services::status(page, global_shortcuts_status));
    status_row.append(&statuses);
    super::configured_switch(
        page,
        "Start Palobar Shortcut Service Automatically",
        crate::shortcut_portal::CONFIG_SECTION,
    );
    page.append(&label(
        "Applies when Palobar starts on Niri. A running service stays active for the session.",
        "prefs-muted",
    ));
    let list = gtk::Box::new(gtk::Orientation::Vertical, 8);
    page.append(&list);
    let saved = list.downgrade();
    page.connect_map(move |_| {
        let saved = saved.clone();
        glib::spawn_future_local(async move {
            let result = crate::shortcut_portal::saved_bindings().await;
            let Some(saved) = saved.upgrade() else {
                return;
            };
            while let Some(child) = saved.first_child() {
                saved.remove(&child);
            }
            let bindings = match result {
                Ok(bindings) => bindings,
                Err(error) => {
                    saved.append(&label(
                        &format!("Could not load Palobar shortcuts. {error}"),
                        "prefs-muted",
                    ));
                    Default::default()
                }
            };
            for (id, bindings) in bindings {
                let group = shortcut_header(&id);
                saved.append(&group);
                let heading = row(&group, false);
                heading.append(&label("Saved Palobar Shortcuts", "prefs-muted"));
                let (section, entries) = shortcut_fields(bindings);
                group.append(&section);
                let apply = gtk::Button::with_label("Save for Next Application Launch");
                section.append(&apply);
                let status = label("", "prefs-muted");
                section.append(&status);
                apply.connect_clicked(move |button| {
                    let mut updated = std::collections::BTreeMap::new();
                    for (key, description, entry) in &entries {
                        let accelerator = match accelerator_list(&entry.text()) {
                            Ok(keys) if keys.len() <= 1 => {
                                keys.into_iter().next().unwrap_or_default()
                            }
                            _ => {
                                status.set_text("Enter one valid shortcut per action.");
                                return;
                            }
                        };
                        updated.insert(
                            key.clone(),
                            crate::shortcut_portal::SavedShortcut {
                                description: description.clone(),
                                accelerator,
                            },
                        );
                    }
                    button.set_sensitive(false);
                    let (button, status, id) = (button.downgrade(), status.downgrade(), id.clone());
                    glib::spawn_future_local(async move {
                        let result = crate::shortcut_portal::save_bindings(id, updated).await;
                        if let Some(button) = button.upgrade() {
                            button.set_sensitive(true);
                        }
                        if let Some(status) = status.upgrade() {
                            status.set_text(&result.err().unwrap_or_else(|| {
                                "Saved. Relaunch the application to apply your changes.".into()
                            }));
                        }
                    });
                });
            }
        });
    });
}

pub(super) fn build(window: &gtk::ApplicationWindow) -> gtk::Stack {
    let stack = gtk::Stack::builder().vhomogeneous(false).build();
    let home = gtk::Box::new(gtk::Orientation::Vertical, 12);
    home.add_css_class("prefs-page-body");
    stack.add_named(&home, Some("home"));
    let window = window.downgrade();
    let layout = super::settings_subpage(&stack, &home, "layout", "Layout", "Back to Keyboard");
    let layouts = group(&layout, "Compositor Layouts", None);
    row(&layouts, true).append(&label("Loading keyboard layouts…", "prefs-muted"));
    layout.connect_map({
        let window = window.clone();
        move |_| refresh(&layouts, &window, None)
    });
    let browse = gtk::Button::with_label("Browse XKB Layouts");
    browse.add_css_class("prefs-btn");
    browse.set_valign(gtk::Align::Center);
    browse.connect_clicked({
        let window = window.clone();
        move |button| {
            button.set_sensitive(false);
            let (button, window) = (button.downgrade(), window.clone());
            glib::spawn_future_local(async move {
                let rows = gio::spawn_blocking(registry::layouts)
                    .await
                    .unwrap_or_default();
                if let Some(button) = button.upgrade() {
                    button.set_sensitive(true);
                }
                if rows.is_empty() {
                    alert(
                        &window,
                        "Could not load XKB layouts",
                        "The XKB registry returned no layouts.",
                    );
                } else if let Some(window) = window.upgrade() {
                    show_registry(&window, rows);
                }
            });
        }
    });
    let xkb = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    xkb.set_halign(gtk::Align::Center);
    xkb.append(&browse);
    xkb.append(&label(
        "XKB layouts may be added to your compositor’s configuration file.",
        "prefs-muted",
    ));
    layout.append(&xkb);
    let sources = group(
        &layout,
        "Input Sources",
        Some("IBus and Fcitx add input methods for languages that use features like character composition and candidate suggestions."),
    );
    input_source(&layout, &sources, &window, "IBus", IBUS, false);
    input_source(&layout, &sources, &window, "Fcitx", FCITX, true);

    let shortcut_section =
        super::settings_subpage(&stack, &home, "shortcuts", "Shortcuts", "Back to Keyboard");
    let shortcuts = super::settings_navigation_button("Show Current Shortcuts");
    shortcuts.connect_clicked({
        let window = window.clone();
        move |_| {
            let window = window.clone();
            glib::spawn_future_local(async move {
                if let Err(error) =
                    compositor::query(|backend| backend.execute(Action::ShowShortcutOverlay)).await
                {
                    alert(
                        &window,
                        "Could not show keyboard shortcuts",
                        &error.to_string(),
                    );
                }
            });
        }
    });
    shortcut_section.append(&shortcuts);
    let global = super::settings_navigation_button("Global Shortcuts");
    let status = label("", "error");
    shortcut_section.append(&global);
    shortcut_section.append(&status);
    global.connect_clicked(move |_| {
        let status = status.downgrade();
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(|| super::launch_command("global-shortcuts")).await;
            if let (Ok(Err(error)), Some(status)) = (result, status.upgrade()) {
                status.set_text(&error);
            }
        });
    });
    stack
}
