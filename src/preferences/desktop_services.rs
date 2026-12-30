use super::label;
use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::Cell;
use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::rc::Rc;

pub(super) fn status<F, Check>(owner: &gtk::Box, check: Check) -> gtk::Label
where
    F: Future<Output = String> + 'static,
    Check: Fn() -> F + 'static,
{
    status_with(owner, check, gtk::Label::set_text)
}

fn status_with<F, Check>(
    owner: &gtk::Box,
    check: Check,
    render: fn(&gtk::Label, &str),
) -> gtk::Label
where
    F: Future<Output = String> + 'static,
    Check: Fn() -> F + 'static,
{
    let status = label("Checking…", "prefs-muted");
    status.set_selectable(true);
    let weak = status.downgrade();
    let running = Rc::new(Cell::new(false));
    owner.connect_map(move |_| {
        if running.replace(true) {
            return;
        }
        if let Some(status) = weak.upgrade() {
            status.set_text("Checking…");
        }
        let (weak, running, result) = (weak.clone(), running.clone(), check());
        glib::spawn_future_local(async move {
            let result = result.await;
            running.set(false);
            if let Some(status) = weak.upgrade() {
                render(&status, &result);
            }
        });
    });
    status
}

async fn session_bus_names(method: &str) -> Result<Vec<String>, glib::Error> {
    let bus = gio::bus_get_future(gio::BusType::Session).await?;
    let reply = bus
        .call_future(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            method,
            None,
            Some(glib::VariantTy::new("(as)").unwrap()),
            gio::DBusCallFlags::NO_AUTO_START,
            2000,
        )
        .await?;
    Ok(reply.child_get(0))
}

fn applications_subpage(stack: &gtk::Stack, title: &str) -> gtk::Box {
    let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
    page.add_css_class("prefs-page-body");
    let back = gtk::Button::from_icon_name("go-previous-symbolic");
    back.set_tooltip_text(Some("Back to Applications"));
    back.update_property(&[gtk::accessible::Property::Label("Back to Applications")]);
    back.set_halign(gtk::Align::Start);
    let stack = stack.downgrade();
    back.connect_clicked(move |_| {
        if let Some(stack) = stack.upgrade() {
            stack.set_visible_child_name("home");
        }
    });
    page.append(&back);
    page.append(&label(title, "prefs-group-title"));
    page
}

fn desktop_app_options() -> Vec<(String, String)> {
    let mut apps: Vec<_> = gio::AppInfo::all()
        .into_iter()
        .filter_map(|app| {
            let id = app.id()?.to_string();
            app.should_show()
                .then(|| (id, app.display_name().to_string()))
        })
        .collect();
    apps.sort_by(|left, right| left.1.cmp(&right.1).then(left.0.cmp(&right.0)));
    apps.dedup_by(|left, right| left.0 == right.0);
    apps
}

fn application_row(
    group: &gtk::Box,
    title: &str,
    content_type: &'static str,
    app: Option<gio::AppInfo>,
    apps: &[(String, String)],
) {
    let row = gtk::Box::new(gtk::Orientation::Vertical, 3);
    row.add_css_class("prefs-row");
    row.append(&label(title, "prefs-row-title"));
    let picker = gtk::ComboBoxText::new();
    picker.append(None, "Choose an installed application");
    for (id, name) in apps {
        picker.append(Some(id), name);
    }
    let current_id = app
        .as_ref()
        .and_then(|app| app.id())
        .map(|id| id.to_string());
    let entry = gtk::Entry::builder()
        .hexpand(true)
        .placeholder_text("Desktop file ID")
        .text(current_id.as_deref().unwrap_or_default())
        .build();
    entry.update_property(&[gtk::accessible::Property::Label(title)]);
    if let Some(id) = current_id.as_deref() {
        picker.set_active_id(Some(id));
    }
    let entry_ref = entry.downgrade();
    picker.connect_changed(move |picker| {
        if let (Some(id), Some(entry)) = (picker.active_id(), entry_ref.upgrade()) {
            entry.set_text(&id);
        }
    });
    let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    controls.append(&picker);
    controls.append(&entry);
    let apply = gtk::Button::with_label("Apply");
    apply.add_css_class("prefs-btn");
    controls.append(&apply);
    row.append(&controls);
    let status = label("", "prefs-muted");
    status.set_visible(false);
    row.append(&status);
    let status_ref = status.downgrade();
    let entry_ref = entry.downgrade();
    apply.connect_clicked(move |_| {
        let Some(entry) = entry_ref.upgrade() else {
            return;
        };
        let id = entry.text();
        let result = gio::DesktopAppInfo::new(id.trim())
            .ok_or_else(|| "Enter a valid desktop file ID.".to_owned())
            .and_then(|app| {
                app.set_as_default_for_type(content_type)
                    .map_err(|error| error.to_string())
            });
        if let Some(status) = status_ref.upgrade() {
            match result {
                Ok(()) => status.set_text("Default application updated."),
                Err(error) => status.set_text(&format!("Could not update default: {error}")),
            }
            status.set_visible(true);
        }
    });
    group.append(&row);
}

fn terminal_options() -> Vec<(String, String)> {
    let mut apps: Vec<_> = gio::AppInfo::all()
        .into_iter()
        .filter_map(|app| {
            let desktop = app.downcast::<gio::DesktopAppInfo>().ok()?;
            if !desktop.should_show()
                || !desktop
                    .categories()?
                    .split(';')
                    .any(|category| category == "TerminalEmulator")
            {
                return None;
            }
            Some((
                desktop.id()?.to_string(),
                desktop.display_name().to_string(),
            ))
        })
        .collect();
    apps.sort_by(|left, right| left.1.cmp(&right.1).then(left.0.cmp(&right.0)));
    apps.dedup_by(|left, right| left.0 == right.0);
    apps
}

fn terminal_list_path() -> PathBuf {
    glib::user_config_dir().join("xdg-terminals.list")
}

fn read_terminal_list(path: &std::path::Path) -> Result<String, String> {
    match std::fs::read_to_string(path) {
        Ok(contents) => Ok(contents),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error.to_string()),
    }
}

fn preferred_terminal(contents: &str) -> Option<&str> {
    contents.lines().map(str::trim).find(|line| {
        !line.is_empty()
            && !line.starts_with(['#', '/', '-', '+'])
            && line
                .split(':')
                .next()
                .is_some_and(|id| id.ends_with(".desktop"))
    })
}

fn prioritize_terminal(contents: &str, id: &str) -> String {
    let mut updated = format!("{id}\n");
    for line in contents.split_inclusive('\n') {
        if line.trim() == id {
            continue;
        }
        updated.push_str(line);
    }
    updated
}

fn save_terminal_preference(path: &std::path::Path, id: &str) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or("Could not locate the XDG configuration directory.")?;
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let file = gio::File::for_path(path);
    for _ in 0..3 {
        match file.load_contents(gio::Cancellable::NONE) {
            Ok((contents, etag)) => {
                let contents = std::str::from_utf8(&contents).map_err(|error| error.to_string())?;
                let updated = prioritize_terminal(contents, id);
                match file.replace_contents(
                    updated.as_bytes(),
                    etag.as_deref(),
                    false,
                    gio::FileCreateFlags::NONE,
                    gio::Cancellable::NONE,
                ) {
                    Ok(_) => return Ok(()),
                    Err(error) if error.matches(gio::IOErrorEnum::WrongEtag) => continue,
                    Err(error) => return Err(error.to_string()),
                }
            }
            Err(error) if error.matches(gio::IOErrorEnum::NotFound) => {
                use std::io::Write;
                match std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)
                {
                    Ok(mut file) => {
                        return writeln!(file, "{id}").map_err(|error| error.to_string())
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => return Err(error.to_string()),
                }
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    Err("Terminal preferences changed repeatedly while saving. Please try again.".into())
}

fn terminal_setting(page: &gtk::Box) {
    page.append(&label("Terminal", "prefs-group-title"));
    let group = gtk::Box::new(gtk::Orientation::Vertical, 0);
    group.add_css_class("prefs-group");
    let row = gtk::Box::new(gtk::Orientation::Vertical, 8);
    for class in ["prefs-row", "last"] {
        row.add_css_class(class);
    }
    row.append(&label("Default Terminal", "prefs-row-title"));
    row.append(&label("Choose the preferred terminal for applications using xdg-terminal-exec. You can also edit the XDG list directly. Desktop-specific lists can take priority.", "prefs-muted"));
    let picker = gtk::ComboBoxText::new();
    picker.set_hexpand(true);
    picker.update_property(&[gtk::accessible::Property::Label("Default Terminal")]);
    let apply = gtk::Button::with_label("Apply");
    let edit = gtk::Button::with_label("Edit List");
    let reload = gtk::Button::from_icon_name("view-refresh-symbolic");
    reload.set_tooltip_text(Some("Reload terminal preferences"));
    for button in [&apply, &edit, &reload] {
        button.add_css_class("prefs-btn");
    }
    let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    controls.append(&picker);
    controls.append(&apply);
    controls.append(&edit);
    controls.append(&reload);
    row.append(&controls);
    let path = terminal_list_path();
    let location = label(&path.to_string_lossy(), "prefs-muted");
    location.set_selectable(true);
    location.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    row.append(&location);
    let status = label("Loading…", "prefs-muted");
    row.append(&status);
    group.append(&row);
    controls.set_sensitive(false);

    let busy = Rc::new(Cell::new(false));
    let refresh = Rc::new({
        let busy = busy.clone();
        let (picker, apply, controls, status) = (
            picker.downgrade(),
            apply.downgrade(),
            controls.downgrade(),
            status.downgrade(),
        );
        move || {
            let (Some(picker), Some(apply), Some(controls), Some(status)) = (
                picker.upgrade(),
                apply.upgrade(),
                controls.upgrade(),
                status.upgrade(),
            ) else {
                return;
            };
            if busy.replace(true) {
                return;
            }
            controls.set_sensitive(false);
            status.set_text("Loading…");
            let busy = busy.clone();
            glib::spawn_future_local(async move {
                let result = gio::spawn_blocking(|| {
                    let contents = read_terminal_list(&terminal_list_path())?;
                    let installed = glib::find_program_in_path("xdg-terminal-exec").is_some();
                    Ok::<_, String>((
                        terminal_options(),
                        preferred_terminal(&contents).map(str::to_owned),
                        installed,
                    ))
                })
                .await;
                picker.remove_all();
                picker.append(None, "Choose an installed terminal");
                match result {
                    Ok(Ok((apps, preferred, installed))) => {
                        for (id, name) in apps {
                            picker.append(Some(&id), &name);
                        }
                        if let Some(id) = preferred {
                            if !picker.set_active_id(Some(&id)) {
                                picker.append(Some(&id), &id);
                                picker.set_active_id(Some(&id));
                            }
                        } else {
                            picker.set_active(Some(0));
                        }
                        status.set_text(if installed {
                            "xdg-terminal-exec is available."
                        } else {
                            "xdg-terminal-exec is not installed or is not in PATH."
                        });
                    }
                    Ok(Err(error)) => {
                        status.set_text(&format!("Could not read terminal preferences: {error}"))
                    }
                    Err(_) => status.set_text("Could not load terminal preferences."),
                }
                apply.set_sensitive(picker.active_id().is_some());
                busy.set(false);
                controls.set_sensitive(true);
            });
        }
    });
    picker.connect_changed({
        let apply = apply.downgrade();
        move |picker| {
            if let Some(apply) = apply.upgrade() {
                apply.set_sensitive(picker.active_id().is_some());
            }
        }
    });
    reload.connect_clicked({
        let refresh = refresh.clone();
        move |_| refresh()
    });
    group.connect_map({
        let refresh = refresh.clone();
        move |_| refresh()
    });
    apply.connect_clicked({
        let busy = busy.clone();
        let (picker, controls, status, refresh) = (
            picker.downgrade(),
            controls.downgrade(),
            status.downgrade(),
            refresh.clone(),
        );
        move |_| {
            let (Some(picker), Some(controls), Some(status)) =
                (picker.upgrade(), controls.upgrade(), status.upgrade())
            else {
                return;
            };
            let Some(id) = picker.active_id() else {
                return;
            };
            if busy.replace(true) {
                return;
            }
            let id = id.to_string();
            let refresh = refresh.clone();
            let busy = busy.clone();
            controls.set_sensitive(false);
            status.set_text("Saving…");
            glib::spawn_future_local(async move {
                let result = gio::spawn_blocking(move || {
                    save_terminal_preference(&terminal_list_path(), &id)
                })
                .await;
                busy.set(false);
                controls.set_sensitive(true);
                match result {
                    Ok(Ok(())) => refresh(),
                    Ok(Err(error)) => {
                        status.set_text(&format!("Could not save terminal preferences: {error}"))
                    }
                    Err(_) => status.set_text("Could not save terminal preferences."),
                }
            });
        }
    });
    edit.connect_clicked({
        let status = status.downgrade();
        move |button| {
            let (button, status, path) = (button.downgrade(), status.clone(), path.clone());
            if let Some(button) = button.upgrade() {
                button.set_sensitive(false);
            }
            glib::spawn_future_local(async move {
                let result = gio::spawn_blocking(move || {
                    let parent = path
                        .parent()
                        .ok_or("Could not locate the XDG configuration directory.")?;
                    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
                    match std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&path)
                    {
                        Ok(_) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                        Err(error) => return Err(error.to_string()),
                    }
                    super::launch_text_editor(&gio::File::for_path(path), None)
                })
                .await;
                if let Some(button) = button.upgrade() {
                    button.set_sensitive(true);
                }
                if let Some(status) = status.upgrade() {
                    match result {
                        Ok(Ok(())) => status.set_text("Use Reload after saving your changes."),
                        Ok(Err(error)) => status
                            .set_text(&format!("Could not open terminal preferences: {error}")),
                        Err(_) => status.set_text("Could not open terminal preferences."),
                    }
                }
            });
        }
    });
    page.append(&group);
}

fn default_applications(page: &gtk::Box, apps: &[(String, String)]) {
    page.append(&label("XDG Defaults", "prefs-group-title"));
    let xdg = gtk::Box::new(gtk::Orientation::Vertical, 0);
    xdg.add_css_class("prefs-group");
    application_row(
        &xdg,
        "Web Browser · HTTP",
        "x-scheme-handler/http",
        gio::AppInfo::default_for_uri_scheme("http"),
        apps,
    );
    application_row(
        &xdg,
        "Web Browser · HTTPS",
        "x-scheme-handler/https",
        gio::AppInfo::default_for_uri_scheme("https"),
        apps,
    );
    application_row(
        &xdg,
        "Text Editor · text/plain",
        "text/plain",
        gio::AppInfo::default_for_type("text/plain", false),
        apps,
    );
    application_row(
        &xdg,
        "File Manager · inode/directory",
        "inode/directory",
        gio::AppInfo::default_for_type("inode/directory", false),
        apps,
    );
    application_row(
        &xdg,
        "Email · mailto",
        "x-scheme-handler/mailto",
        gio::AppInfo::default_for_uri_scheme("mailto"),
        apps,
    );
    if let Some(row) = xdg.last_child().and_downcast::<gtk::Box>() {
        row.add_css_class("last");
    }
    page.append(&xdg);
    terminal_setting(page);

    page.append(&label("Environment Variables", "prefs-group-title"));
    page.append(&label(
        "Environment variables available to this Palobar process.",
        "prefs-muted",
    ));
    let environment = gtk::Box::new(gtk::Orientation::Vertical, 0);
    environment.add_css_class("prefs-group");
    for (index, name) in ["SHELL", "EDITOR", "TERMINAL", "VISUAL", "BROWSER"]
        .into_iter()
        .enumerate()
    {
        let row = gtk::Box::new(gtk::Orientation::Vertical, 3);
        row.add_css_class("prefs-row");
        if index == 4 {
            row.add_css_class("last");
        }
        row.append(&label(name, "prefs-row-title"));
        let value = std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Not set".to_owned());
        let detail = label(&value, "prefs-muted");
        detail.set_selectable(true);
        row.append(&detail);
        environment.append(&row);
    }
    page.append(&environment);
}

fn portals_page(page: &gtk::Box) {
    let portal_status = status_with(
        page,
        || async {
            let (Ok(running), Ok(activatable)) = (
                session_bus_names("ListNames").await,
                session_bus_names("ListActivatableNames").await,
            ) else {
                return "Could not check desktop portals on the session bus.".into();
            };
            let pid = portal_pid().await;
            gio::spawn_blocking(move || {
                let (preferences, preferred_names) = preferred_portals(pid, &running, &activatable);
                let services = portal_status(&running, &activatable, &preferred_names);
                format!("{preferences}\n\n{services}").trim_end().to_owned()
            })
            .await
            .unwrap_or_else(|_| "Could not read desktop portal preferences.".into())
        },
        gtk::Label::set_markup,
    );
    portal_status.remove_css_class("prefs-muted");
    portal_status.add_css_class("portal-status");
    portal_status.set_selectable(true);
    page.append(&portal_status);
    if matches!(
        crate::compositor::detected_kind(),
        Some(crate::compositor::Kind::Sway)
    ) {
        page.append(&label(
            "Application Activation Environment",
            "prefs-group-title",
        ));
        let activation_status = status(page, activation_environment_status);
        activation_status.remove_css_class("prefs-muted");
        activation_status.add_css_class("portal-status");
        activation_status.set_selectable(true);
        page.append(&activation_status);
    }
}

fn applications_menu_button(stack: &gtk::Stack, menu: &gtk::Box, id: &'static str, title: &str) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.append(&gtk::Image::from_icon_name(
        "application-x-executable-symbolic",
    ));
    let title_label = label(title, "prefs-row-title");
    title_label.set_hexpand(true);
    row.append(&title_label);
    row.append(&gtk::Image::from_icon_name("go-next-symbolic"));
    let button = gtk::Button::builder().child(&row).build();
    button.add_css_class("flat");
    button.add_css_class("prefs-row");
    let stack = stack.downgrade();
    button.connect_clicked(move |_| {
        if let Some(stack) = stack.upgrade() {
            stack.set_visible_child_name(id);
        }
    });
    menu.append(&button);
}

struct AutostartPage {
    list: glib::WeakRef<gtk::Box>,
    controls: glib::WeakRef<gtk::Box>,
    status: glib::WeakRef<gtk::Label>,
    names: BTreeMap<String, String>,
    entries: std::cell::RefCell<Vec<crate::autostart::Entry>>,
}

impl AutostartPage {
    fn update(self: &Rc<Self>, target: crate::autostart::Target, enabled: Option<bool>) {
        if let Some(controls) = self.controls.upgrade() {
            controls.set_sensitive(false);
        }
        let page = self.clone();
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || crate::autostart::save(target, enabled)).await;
            if let Some(status) = page.status.upgrade() {
                match result {
                    Ok(Ok(entries)) => {
                        page.entries.replace(entries);
                        status.set_text("");
                    }
                    Ok(Err(error)) => {
                        status.set_text(&format!("Could not save Autostart. {error}"))
                    }
                    Err(_) => status.set_text("Could not save Autostart."),
                }
            }
            if let Some(list) = page.list.upgrade() {
                render_autostart(&list, &page);
            }
            if let Some(controls) = page.controls.upgrade() {
                controls.set_sensitive(true);
            }
        });
    }
}

fn render_autostart(list: &gtk::Box, page: &Rc<AutostartPage>) {
    use crate::autostart::{Entry, Target};

    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
    let mut entries = page.entries.borrow().clone();
    let cosmic = entries
        .iter()
        .position(|entry| entry.target == Target::CosmicSettings)
        .map(|index| entries.remove(index))
        .unwrap_or(Entry {
            target: Target::CosmicSettings,
            enabled: false,
        });
    entries.insert(0, cosmic);
    let count = entries.len();
    for (index, entry) in entries.into_iter().enumerate() {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.add_css_class("prefs-row");
        if index + 1 == count {
            row.add_css_class("last");
        }
        let title = match &entry.target {
            Target::CosmicSettings => "COSMIC Settings Daemon",
            Target::Application(id) => page.names.get(id).map(String::as_str).unwrap_or(id),
            Target::Command(command) => command,
        };
        let details = gtk::Box::new(gtk::Orientation::Vertical, 3);
        details.set_hexpand(true);
        details.append(&label(title, "prefs-row-title"));
        if entry.target == Target::CosmicSettings {
            details.append(&label(
                "Lets COSMIC apps follow theme changes. Requires cosmic-settings-daemon on PATH.",
                "prefs-muted",
            ));
        }
        row.append(&details);
        let toggle = gtk::Switch::builder()
            .active(entry.enabled)
            .valign(gtk::Align::Center)
            .build();
        toggle.update_property(&[gtk::accessible::Property::Label(title)]);
        let target = entry.target.clone();
        let state = page.clone();
        toggle.connect_active_notify(move |toggle| {
            state.update(target.clone(), Some(toggle.is_active()))
        });
        row.append(&toggle);
        if entry.target != Target::CosmicSettings {
            let remove = gtk::Button::from_icon_name("user-trash-symbolic");
            remove.set_tooltip_text(Some("Remove from Autostart"));
            remove.update_property(&[gtk::accessible::Property::Label("Remove from Autostart")]);
            let state = page.clone();
            remove.connect_clicked(move |_| state.update(entry.target.clone(), None));
            row.append(&remove);
        }
        list.append(&row);
    }
}

fn autostart_page(page: &gtk::Box) {
    use crate::autostart::{self, Target};

    page.append(&label("Enabled entries start with Palobar.", "prefs-muted"));
    let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
    list.add_css_class("prefs-group");
    page.append(&list);

    let picker = gtk::ComboBoxText::new();
    picker.append(None, "Choose an installed application");
    picker.set_active(Some(0));
    picker.set_hexpand(true);
    let add_app = gtk::Button::with_label("Add Application");
    let app_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    app_row.append(&picker);
    app_row.append(&add_app);

    let command = gtk::Entry::builder()
        .placeholder_text("Command and arguments")
        .hexpand(true)
        .build();
    command.update_property(&[gtk::accessible::Property::Label("Startup command")]);
    let add_command = gtk::Button::with_label("Add Command");
    let command_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    command_row.append(&command);
    command_row.append(&add_command);

    let controls = gtk::Box::new(gtk::Orientation::Vertical, 8);
    controls.append(&list);
    controls.append(&app_row);
    controls.append(&command_row);
    controls.set_sensitive(false);
    page.append(&controls);
    let status = label("Loading startup applications…", "prefs-muted");
    page.append(&status);

    page.connect_map({
        let loaded = Cell::new(false);
        move |_| {
            if loaded.replace(true) {
                return;
            }
            let (list, picker, add_app, command, add_command, controls, status) = (
                list.downgrade(),
                picker.downgrade(),
                add_app.downgrade(),
                command.downgrade(),
                add_command.downgrade(),
                controls.downgrade(),
                status.downgrade(),
            );
            glib::spawn_future_local(async move {
                let result = gio::spawn_blocking(|| {
                    autostart::load().map(|entries| (entries, desktop_app_options()))
                })
                .await;
                let (
                    Some(list),
                    Some(picker),
                    Some(add_app),
                    Some(command),
                    Some(add_command),
                    Some(controls),
                    Some(status),
                ) = (
                    list.upgrade(),
                    picker.upgrade(),
                    add_app.upgrade(),
                    command.upgrade(),
                    add_command.upgrade(),
                    controls.upgrade(),
                    status.upgrade(),
                )
                else {
                    return;
                };
                let (entries, apps) = match result {
                    Ok(Ok(data)) => data,
                    Ok(Err(error)) => {
                        status.set_text(&format!("Could not load Autostart. {error}"));
                        return;
                    }
                    Err(_) => {
                        status.set_text("Could not load Autostart.");
                        return;
                    }
                };
                for (id, name) in &apps {
                    picker.append(Some(id), name);
                }
                let state = Rc::new(AutostartPage {
                    list: list.downgrade(),
                    controls: controls.downgrade(),
                    status: status.downgrade(),
                    names: apps.into_iter().collect(),
                    entries: entries.into(),
                });
                render_autostart(&list, &state);
                add_app.connect_clicked({
                    let state = state.clone();
                    move |_| {
                        if let Some(id) = picker.active_id() {
                            state.update(Target::Application(id.to_string()), Some(true));
                        }
                    }
                });
                status.set_text("");
                add_command.connect_clicked(move |_| {
                    let text = command.text();
                    let text = text.trim();
                    if text.is_empty() || glib::shell_parse_argv(text).is_err() {
                        status.set_text("Enter a valid command.");
                        return;
                    }
                    state.update(Target::Command(text.to_owned()), Some(true));
                });
                controls.set_sensitive(true);
            });
        }
    });
}

pub(super) fn applications() -> gtk::Stack {
    let stack = gtk::Stack::builder().vhomogeneous(false).build();
    let home = gtk::Box::new(gtk::Orientation::Vertical, 12);
    home.add_css_class("prefs-page-body");
    let menu = gtk::Box::new(gtk::Orientation::Vertical, 0);
    menu.add_css_class("prefs-group");
    applications_menu_button(&stack, &menu, "defaults", "Default Applications");
    applications_menu_button(&stack, &menu, "portals", "Desktop Portals");
    applications_menu_button(&stack, &menu, "autostart", "Autostart");
    if let Some(row) = menu.last_child().and_downcast::<gtk::Box>() {
        row.add_css_class("last");
    }
    home.append(&menu);
    stack.add_named(&home, Some("home"));

    let defaults = applications_subpage(&stack, "Default Applications");
    let loading = label("Loading installed applications…", "prefs-muted");
    defaults.append(&loading);
    defaults.connect_map({
        let loading = loading.downgrade();
        let started = Cell::new(false);
        move |page| {
            if started.replace(true) {
                return;
            }
            let (page, loading) = (page.downgrade(), loading.clone());
            glib::spawn_future_local(async move {
                let apps = gio::spawn_blocking(desktop_app_options).await;
                if let (Some(page), Some(loading)) = (page.upgrade(), loading.upgrade()) {
                    match apps {
                        Ok(apps) => {
                            page.remove(&loading);
                            default_applications(&page, &apps);
                        }
                        Err(_) => loading.set_text("Could not load installed applications."),
                    }
                }
            });
        }
    });
    stack.add_named(
        &gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&defaults)
            .build(),
        Some("defaults"),
    );

    let portals = applications_subpage(&stack, "Desktop Portals");
    if let Some(title) = portals.last_child().and_downcast::<gtk::Label>() {
        title.set_markup("<u>Desktop Portals</u>");
    }
    portals_page(&portals);
    stack.add_named(
        &gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&portals)
            .build(),
        Some("portals"),
    );
    let autostart = applications_subpage(&stack, "Autostart");
    autostart_page(&autostart);
    stack.add_named(
        &gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&autostart)
            .build(),
        Some("autostart"),
    );
    stack.set_visible_child_name("home");
    stack
}

pub(super) async fn password_keyring_status() -> String {
    const SERVICE: &str = "org.freedesktop.secrets";
    let Ok(running) = session_bus_names("ListNames").await else {
        return "Could not check the password keyring on the session bus.".into();
    };
    if !running.iter().any(|name| name == SERVICE) {
        return match session_bus_names("ListActivatableNames").await {
            Ok(names) if names.iter().any(|name| name == SERVICE) =>
                "Secret Service is available on demand. Launch an app that uses the keyring, then reopen this page to check whether the default keyring is locked.".into(),
            Ok(_) => "No Secret Service provider is running or available on the session bus. On NixOS, enable services.gnome.gnome-keyring.enable or configure another Secret Service provider, then sign in again.".into(),
            Err(_) => "Secret Service is not running. Could not check whether D-Bus can start it on demand.".into(),
        };
    }

    match default_keyring_locked(SERVICE).await {
        Ok(Some(true)) => "Secret Service is running, but the default keyring is locked. Apps such as Chrome may ask you to unlock it. For GNOME Keyring on NixOS, check enableGnomeKeyring on the PAM service used to sign in (for example, security.pam.services.greetd.enableGnomeKeyring). Automatic unlock requires a password-based login and a matching keyring password.".into(),
        Ok(Some(false)) => "Secret Service is running and the default keyring is unlocked.".into(),
        Ok(None) => "Secret Service is running. No default keyring is configured.".into(),
        Err(_) => "Secret Service is running. Could not check whether the default keyring is locked.".into(),
    }
}

async fn default_keyring_locked(service: &str) -> Result<Option<bool>, glib::Error> {
    let bus = gio::bus_get_future(gio::BusType::Session).await?;
    let reply = bus
        .call_future(
            Some(service),
            "/org/freedesktop/secrets",
            "org.freedesktop.Secret.Service",
            "ReadAlias",
            Some(&("default",).to_variant()),
            Some(glib::VariantTy::new("(o)").unwrap()),
            gio::DBusCallFlags::NO_AUTO_START,
            2000,
        )
        .await?;
    let path: glib::variant::ObjectPath = reply.child_get(0);
    if path.as_str() == "/" {
        return Ok(None);
    }

    let reply = bus
        .call_future(
            Some(service),
            path.as_str(),
            "org.freedesktop.DBus.Properties",
            "Get",
            Some(&("org.freedesktop.Secret.Collection", "Locked").to_variant()),
            Some(glib::VariantTy::new("(v)").unwrap()),
            gio::DBusCallFlags::NO_AUTO_START,
            2000,
        )
        .await?;
    let locked: glib::Variant = reply.child_get(0);
    locked.get::<bool>().map(Some).ok_or_else(|| {
        glib::Error::new(gio::IOErrorEnum::InvalidData, "Invalid keyring lock status")
    })
}

async fn activation_environment_status() -> String {
    let Ok(environment) = systemd_user_environment().await else {
        return "Could not read the systemd user activation environment. The session bus does not expose its own activation environment for inspection.".into();
    };

    let mut problems = Vec::new();
    for name in ["WAYLAND_DISPLAY", "XDG_CURRENT_DESKTOP"] {
        let current = std::env::var(name).ok().filter(|value| !value.is_empty());
        let imported = environment
            .iter()
            .filter_map(|entry| entry.split_once('='))
            .find_map(|(key, value)| (key == name).then_some(value))
            .filter(|value| !value.is_empty());
        match (current.as_deref(), imported) {
            (None, _) => problems.push(format!(
                "{name} is missing from the Palobar process environment."
            )),
            (_, None) => problems.push(format!(
                "{name} is missing from the systemd user environment."
            )),
            (Some(current), Some(imported)) if current != imported => {
                problems.push(format!(
                    "{name} differs between this session and the systemd user environment."
                ));
            }
            _ => {}
        }
    }

    if problems.is_empty() {
        return "WAYLAND_DISPLAY and XDG_CURRENT_DESKTOP match this session in the systemd user environment.".into();
    }

    format!(
        "{}\n\nApps started through D-Bus may fail to open. Make sure these variables are set when Sway starts, then add this line to your Sway configuration and log out and back in.\n\nexec dbus-update-activation-environment --systemd WAYLAND_DISPLAY XDG_CURRENT_DESKTOP",
        problems.join("\n"),
    )
}

async fn systemd_user_environment() -> Result<Vec<String>, glib::Error> {
    let bus = gio::bus_get_future(gio::BusType::Session).await?;
    let reply = bus
        .call_future(
            Some("org.freedesktop.systemd1"),
            "/org/freedesktop/systemd1",
            "org.freedesktop.DBus.Properties",
            "Get",
            Some(&("org.freedesktop.systemd1.Manager", "Environment").to_variant()),
            Some(glib::VariantTy::new("(v)").unwrap()),
            gio::DBusCallFlags::NO_AUTO_START,
            2000,
        )
        .await?;
    let environment: glib::Variant = reply.child_get(0);
    environment.get().ok_or_else(|| {
        glib::Error::new(
            gio::IOErrorEnum::InvalidData,
            "Invalid systemd environment reply",
        )
    })
}

async fn portal_pid() -> Option<u32> {
    let bus = gio::bus_get_future(gio::BusType::Session).await.ok()?;
    let reply = bus
        .call_future(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "GetConnectionUnixProcessID",
            Some(&("org.freedesktop.portal.Desktop",).to_variant()),
            Some(glib::VariantTy::new("(u)").unwrap()),
            gio::DBusCallFlags::NO_AUTO_START,
            2000,
        )
        .await
        .ok()?;
    Some(reply.child_get(0))
}

fn preferred_portals(
    pid: Option<u32>,
    running: &[String],
    activatable: &[String],
) -> (String, HashSet<String>) {
    let environment = pid.and_then(|pid| std::fs::read(format!("/proc/{pid}/environ")).ok());
    let var = |key: &str| match &environment {
        Some(bytes) => bytes.split(|byte| *byte == 0).find_map(|entry| {
            let value = entry.strip_prefix(key.as_bytes())?.strip_prefix(b"=")?;
            std::str::from_utf8(value).ok().map(str::to_owned)
        }),
        None => std::env::var(key).ok(),
    };
    let dirs = |key: &str, fallback: &str| {
        std::env::split_paths(
            &var(key)
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| fallback.into()),
        )
        .filter(|path| path.is_absolute())
        .collect::<Vec<_>>()
    };
    let home_dir = |key: &str, suffix: &str| {
        var(key)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| {
                var("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(glib::home_dir)
                    .join(suffix)
            })
    };
    let desktop = var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let filenames: Vec<_> = desktop
        .split(':')
        .filter(|name| !name.is_empty() && !name.contains('/'))
        .map(|name| format!("{}-portals.conf", name.to_ascii_lowercase()))
        .chain(std::iter::once("portals.conf".into()))
        .collect();
    let data_dirs = dirs("XDG_DATA_DIRS", "/usr/local/share:/usr/share");
    let config_dirs = std::iter::once(home_dir("XDG_CONFIG_HOME", ".config"))
        .chain(dirs("XDG_CONFIG_DIRS", "/etc/xdg"))
        .chain([
            PathBuf::from("/etc"),
            home_dir("XDG_DATA_HOME", ".local/share"),
        ])
        .chain(data_dirs.iter().cloned())
        .chain([PathBuf::from("/usr/share")]);
    let source = if environment.is_some() {
        "Desktop Portal service environment"
    } else {
        "Palobar environment (Desktop Portal environment unavailable)"
    };
    let mut entries = vec![format!(
        "<b>Preferred Portals</b>\n<i>Configured preferences · {source}</i>\nDesktop: {}",
        glib::markup_escape_text(if desktop.is_empty() {
            "Not set"
        } else {
            &desktop
        }),
    )];
    let mut preferred_names = HashSet::new();
    let path = config_dirs
        .flat_map(|directory| {
            filenames
                .iter()
                .map(move |name| directory.join("xdg-desktop-portal").join(name))
        })
        .find(|path| path.is_file());
    let Some(path) = path else {
        entries.push("No portal configuration file found.".into());
        return (entries.join("\n\n"), preferred_names);
    };
    entries.push(format!(
        "Configuration: {}",
        glib::markup_escape_text(&path.to_string_lossy())
    ));
    let config = glib::KeyFile::new();
    if let Err(error) = config.load_from_file(&path, glib::KeyFileFlags::NONE) {
        entries.push(format!(
            "Could not read preferences. {}",
            glib::markup_escape_text(&error.to_string())
        ));
        return (entries.join("\n\n"), preferred_names);
    }

    let backend_dirs = match var("XDG_DESKTOP_PORTAL_DIR") {
        Some(value) if !value.is_empty() => dirs("XDG_DESKTOP_PORTAL_DIR", ""),
        _ => data_dirs
            .into_iter()
            .chain([PathBuf::from("/usr/share")])
            .map(|path| path.join("xdg-desktop-portal/portals"))
            .collect(),
    };
    let mut interfaces = BTreeMap::new();
    for key in config.keys("preferred").into_iter().flatten() {
        if key.as_str() == "default" || key.starts_with("org.freedesktop.impl.portal.") {
            if let Ok(backends) = config.string_list("preferred", key.as_str()) {
                interfaces.insert(
                    key.to_string(),
                    backends
                        .iter()
                        .map(|backend| backend.to_string())
                        .collect::<Vec<_>>(),
                );
            }
        }
    }
    if interfaces.is_empty() {
        entries.push("No preferred backends are listed in this file.".into());
    }
    for (interface, backends) in interfaces {
        let title = interface
            .strip_prefix("org.freedesktop.impl.portal.")
            .unwrap_or("Default");
        let mut lines = vec![format!("<b>{}</b>", glib::markup_escape_text(title))];
        for backend in backends
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
        {
            match backend {
                "none" => lines.push("none · Disabled".into()),
                "*" => lines.push("* · First matching backend".into()),
                id => {
                    let descriptor = glib::KeyFile::new();
                    let name = (!id.contains('/'))
                        .then(|| {
                            backend_dirs.iter().find_map(|directory| {
                                descriptor
                                    .load_from_file(
                                        directory.join(format!("{id}.portal")),
                                        glib::KeyFileFlags::NONE,
                                    )
                                    .ok()?;
                                descriptor
                                    .string("portal", "DBusName")
                                    .ok()
                                    .map(|name| name.to_string())
                            })
                        })
                        .flatten();
                    if let Some(name) = name {
                        let state = if running.contains(&name) {
                            "Running"
                        } else if activatable.contains(&name) {
                            "Available; not running"
                        } else {
                            "Not running"
                        };
                        lines.push(format!(
                            "{} → {}",
                            glib::markup_escape_text(id),
                            portal_entry(&name, state)
                        ));
                        preferred_names.insert(name);
                    } else {
                        lines.push(format!(
                            "{} · Backend descriptor unavailable",
                            glib::markup_escape_text(id)
                        ));
                    }
                }
            }
        }
        entries.push(lines.join("\n"));
    }
    (entries.join("\n\n"), preferred_names)
}

fn is_portal_name(name: &str) -> bool {
    name != "org.freedesktop.portal.IBus"
        && (name.starts_with("org.freedesktop.portal.")
            || name.starts_with("org.freedesktop.impl.portal."))
}

fn portal_status(
    running: &[String],
    activatable: &[String],
    preferred: &HashSet<String>,
) -> String {
    let other_portal = |name: &&String| is_portal_name(name) && !preferred.contains(*name);
    let mut running: Vec<_> = running.iter().filter(other_portal).collect();
    let mut available: Vec<_> = activatable
        .iter()
        .filter(other_portal)
        .filter(|name| !running.contains(name))
        .collect();
    running.sort_unstable();
    available.sort_unstable();
    if running.is_empty() && available.is_empty() {
        return if preferred.is_empty() {
            "No desktop portal services are running or available to activate.".into()
        } else {
            String::new()
        };
    }
    let mut sections = Vec::new();
    if !running.is_empty() {
        sections.push(format!(
            "<b>Running Portals</b>\n\n{}",
            running
                .iter()
                .map(|name| portal_entry(name, "Running"))
                .collect::<Vec<_>>()
                .join("\n\n")
        ));
    }
    if !available.is_empty() {
        sections.push(format!(
            "<b>Available to start</b>\n<i>These services are installed and D-Bus can activate them on demand.</i>\n\n{}",
            available
                .iter()
                .map(|name| portal_entry(name, "Available; not running"))
                .collect::<Vec<_>>()
                .join("\n\n")
        ));
    }
    sections.join("\n\n")
}

fn portal_entry(name: &str, state: &str) -> String {
    format!(
        "{} · {state}\n{}\n{}",
        portal_title(name),
        glib::markup_escape_text(name),
        portal_description(name)
    )
}

fn portal_title(name: &str) -> &'static str {
    match name {
        "org.freedesktop.portal.Desktop" => "Desktop Portal",
        "org.freedesktop.portal.Documents" => "Documents Portal",
        "org.freedesktop.impl.portal.desktop.gnome" => "GNOME Portal Backend",
        "org.freedesktop.impl.portal.desktop.gtk" => "GTK Portal Backend",
        "org.freedesktop.impl.portal.desktop.kwallet" => "KDE Wallet Portal Backend",
        "org.freedesktop.impl.portal.PermissionStore" => "Portal Permission Store",
        "org.freedesktop.portal.Tracker" => "Tracker Portal",
        _ => "Desktop Portal Service",
    }
}

fn portal_description(name: &str) -> &'static str {
    match name {
        "org.freedesktop.portal.Desktop" => {
            "Provides sandboxed applications with desktop integration portals."
        }
        "org.freedesktop.portal.Documents" => {
            "Shares selected files and folders with sandboxed applications."
        }
        "org.freedesktop.impl.portal.desktop.gnome" => {
            "GNOME backend for file chooser, settings, screenshots, and other portals."
        }
        "org.freedesktop.impl.portal.desktop.gtk" => {
            "GTK backend, commonly used for file chooser and application dialogs."
        }
        "org.freedesktop.impl.portal.desktop.kwallet" => {
            "KDE Wallet backend for portal-based secret storage."
        }
        "org.freedesktop.impl.portal.PermissionStore" => {
            "Stores per-application portal permissions."
        }
        "org.freedesktop.portal.Tracker" => {
            "Provides Tracker search integration to sandboxed applications."
        }
        _ => "Provides desktop portal functionality over D-Bus.",
    }
}

pub(super) fn notifications() -> gtk::ScrolledWindow {
    eprintln!(
        "[prefs notifications] building page with executable {}",
        std::env::current_exe()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|error| format!("<unknown: {error}>"))
    );
    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body.add_css_class("prefs-page-body");
    body.append(&label("Notification Service", "prefs-group-title"));
    let status = label("Checking notification service…", "prefs-muted");
    status.set_selectable(true);
    body.append(&status);

    let group = gtk::Box::new(gtk::Orientation::Vertical, 0);
    group.add_css_class("prefs-group");
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.add_css_class("prefs-row");
    row.add_css_class("last");
    let info = gtk::Box::new(gtk::Orientation::Vertical, 2);
    info.set_hexpand(true);
    info.append(&label("Palobar Notifications", "prefs-row-title"));
    info.append(&label(
        "Receive notifications in Palobar and show them in Calendar",
        "prefs-muted",
    ));
    row.append(&info);
    let toggle = gtk::Switch::builder()
        .valign(gtk::Align::Center)
        .sensitive(false)
        .build();
    toggle.add_css_class("prefs-notification-switch");
    toggle.update_property(&[gtk::accessible::Property::Label("Palobar Notifications")]);
    row.append(&toggle);
    group.append(&row);
    body.append(&group);

    let controls = Rc::new(NotificationControls {
        status,
        toggle,
        syncing: Cell::new(false),
        busy: Cell::new(false),
    });
    controls.toggle.connect_state_set({
        let controls = Rc::downgrade(&controls);
        move |toggle, enabled| {
            let Some(controls) = controls.upgrade() else {
                return glib::Propagation::Stop;
            };
            if controls.syncing.get() || controls.busy.replace(true) {
                return glib::Propagation::Stop;
            }
            toggle.set_sensitive(false);
            let controls = controls.clone();
            glib::spawn_future_local(async move {
                let result = set_palobar_notifications(enabled).await;
                controls.busy.set(false);
                if let Err(error) = result {
                    controls
                        .status
                        .set_text(&format!("Could not change Palobar notifications. {error}"));
                }
                controls.refresh().await;
            });
            glib::Propagation::Stop
        }
    });
    body.connect_map({
        let controls = controls.clone();
        move |_| {
            eprintln!("[prefs notifications] page mapped");
            let controls = controls.clone();
            glib::spawn_future_local(async move {
                controls.refresh().await;
            });
        }
    });
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&body)
        .build()
}

struct NotificationControls {
    status: gtk::Label,
    toggle: gtk::Switch,
    syncing: Cell<bool>,
    busy: Cell<bool>,
}

impl NotificationControls {
    async fn refresh(&self) {
        eprintln!("[prefs notifications] refresh started");
        let service = notification_service().await;
        eprintln!("[prefs notifications] standard service lookup: {service:?}");
        let palobar = palobar_notification_state().await;
        eprintln!("[prefs notifications] Palobar control lookup: {palobar:?}");
        let (available, enabled) = palobar.as_ref().copied().unwrap_or((false, false));
        let message = if let Err(error) = &palobar {
            format!("Could not read Palobar notification state. {error}")
        } else {
            match (&service, available, enabled) {
                (Ok(Some(owner)), true, true) => {
                    format!("Palobar is the active notification service. {owner}")
                }
                (Ok(Some(owner)), _, _) => format!(
                    "Active service: {owner}. Palobar notifications are inactive because another service owns org.freedesktop.Notifications."
                ),
                (Ok(None), true, false) => {
                    "No notification server is active. Palobar is available and can be enabled here.".into()
                }
                (Ok(None), true, true) => {
                    "Palobar reports notifications enabled, but no server currently owns the notification service name.".into()
                }
                (Ok(None), false, _) => "No notification service is running. Start the Palobar session to enable Palobar notifications.".into(),
                (Err(error), _, _) => format!("Could not identify the notification service. {error}"),
            }
        };
        eprintln!(
            "[prefs notifications] rendering: available={available}, enabled={enabled}, message={message:?}"
        );
        self.status.set_text(&message);
        self.syncing.set(true);
        self.toggle.set_active(enabled);
        self.toggle.set_sensitive(
            !self.busy.get() && available && (enabled || matches!(service, Ok(None))),
        );
        self.syncing.set(false);
    }
}

async fn notification_service() -> Result<Option<String>, String> {
    const SERVICE: &str = "org.freedesktop.Notifications";
    eprintln!("[prefs notifications] connecting to session bus for owner lookup");
    let connection = gio::bus_get_future(gio::BusType::Session)
        .await
        .map_err(|error| error.to_string())?;
    let owner = match connection
        .call_future(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "GetNameOwner",
            Some(&(SERVICE,).to_variant()),
            Some(glib::VariantTy::new("(s)").unwrap()),
            gio::DBusCallFlags::NO_AUTO_START,
            2000,
        )
        .await
    {
        Ok(reply) => reply
            .get::<(String,)>()
            .map(|(owner,)| owner)
            .ok_or_else(|| "The session bus returned an invalid owner name.".to_owned())?,
        Err(error) if error.matches(gio::DBusError::NameHasNoOwner) => {
            eprintln!("[prefs notifications] no owner for {SERVICE}");
            return Ok(None);
        }
        Err(error) => {
            eprintln!("[prefs notifications] GetNameOwner failed: {error}");
            return Err(error.to_string());
        }
    };
    eprintln!("[prefs notifications] {SERVICE} owner is {owner}");
    let reply = connection
        .call_future(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "GetConnectionUnixProcessID",
            Some(&(owner.as_str(),).to_variant()),
            Some(glib::VariantTy::new("(u)").unwrap()),
            gio::DBusCallFlags::NO_AUTO_START,
            2000,
        )
        .await
        .map_err(|error| error.to_string())?;
    let pid = reply
        .get::<(u32,)>()
        .map(|(pid,)| pid)
        .ok_or_else(|| "The session bus returned an invalid process ID.".to_owned())?;
    eprintln!("[prefs notifications] owner PID is {pid}");
    let executable = std::fs::read_link(format!("/proc/{pid}/exe")).ok();
    let process_name = executable
        .as_ref()
        .and_then(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .or_else(|| {
            std::fs::read_to_string(format!("/proc/{pid}/comm"))
                .ok()
                .map(|name| name.trim().to_owned())
        });
    Ok(Some(match process_name {
        Some(name) => format!("{name} (PID {pid}; D-Bus owner {owner})"),
        None => format!("D-Bus owner {owner} (PID {pid})"),
    }))
}

async fn palobar_notification_state() -> Result<(bool, bool), String> {
    eprintln!("[prefs notifications] calling Palobar GetNotificationState");
    let connection = gio::bus_get_future(gio::BusType::Session)
        .await
        .map_err(|error| error.to_string())?;
    let reply = connection
        .call_future(
            Some(crate::bar::APP_ID),
            "/io/Palobar/Control",
            "io.Palobar.Control",
            "GetNotificationState",
            None,
            Some(glib::VariantTy::new("(bb)").unwrap()),
            gio::DBusCallFlags::NO_AUTO_START,
            1000,
        )
        .await
        .map_err(|error| error.to_string())?;
    reply
        .get::<(bool, bool)>()
        .ok_or_else(|| "Palobar returned an invalid notification state.".to_owned())
}

async fn set_palobar_notifications(enabled: bool) -> Result<(), String> {
    let connection = gio::bus_get_future(gio::BusType::Session)
        .await
        .map_err(|error| error.to_string())?;
    let reply = connection
        .call_future(
            Some(crate::bar::APP_ID),
            "/io/Palobar/Control",
            "io.Palobar.Control",
            "SetNotificationsEnabled",
            Some(&(enabled,).to_variant()),
            Some(glib::VariantTy::new("(b)").unwrap()),
            gio::DBusCallFlags::NO_AUTO_START,
            2000,
        )
        .await
        .map_err(|error| error.to_string())?;
    match reply.get::<(bool,)>() {
        Some((actual,)) if actual == enabled => Ok(()),
        _ => Err("Palobar did not confirm the requested state.".into()),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn terminal_preference_preserves_manual_entries_and_comments() {
        let original = "# Preferred terminals\nother.desktop\n/disable_cache\n  test.desktop  \nother.desktop:action\n-blocked.desktop\n\n";
        let updated = super::prioritize_terminal(original, "test.desktop");
        assert_eq!(updated, "test.desktop\n# Preferred terminals\nother.desktop\n/disable_cache\nother.desktop:action\n-blocked.desktop\n\n");
        assert_eq!(super::preferred_terminal(&updated), Some("test.desktop"));
        assert_eq!(
            super::prioritize_terminal(&updated, "test.desktop"),
            updated
        );
        assert_eq!(
            super::preferred_terminal(
                "# Comment\n/disable_cache\n-blocked.desktop\nother.desktop:action\n"
            ),
            Some("other.desktop:action")
        );
    }

    use super::portal_status;

    #[test]
    fn portal_status_separates_running_and_activatable_backends() {
        let running = vec![
            "org.freedesktop.portal.Desktop".to_owned(),
            "org.freedesktop.impl.portal.desktop.gnome".to_owned(),
        ];
        let activatable = vec![
            "org.freedesktop.portal.Desktop".to_owned(),
            "org.freedesktop.impl.portal.desktop.gnome".to_owned(),
            "org.freedesktop.impl.portal.desktop.gtk".to_owned(),
            "org.example.Unrelated".to_owned(),
            "org.freedesktop.portal.IBus".to_owned(),
        ];
        let output = portal_status(&running, &activatable, &Default::default());
        assert!(output.contains("<b>Running Portals</b>\n\n"));
        assert!(output.contains("<b>Available to start</b>"));
        assert!(output.contains("GTK Portal Backend · Available; not running"));
        assert!(output.contains("D-Bus can activate them on demand.</i>"));
        assert!(!output.contains("org.example.Unrelated"));
        assert!(!output.contains("org.freedesktop.portal.IBus"));
        assert_eq!(output.matches("org.freedesktop.portal.Desktop").count(), 1);
    }

    #[test]
    fn portal_status_explains_when_no_portal_is_active_or_activatable() {
        assert_eq!(
            portal_status(&[], &[], &Default::default()),
            "No desktop portal services are running or available to activate."
        );
    }
}
