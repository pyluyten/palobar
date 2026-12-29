#[path = "preferences/appearance.rs"]
mod appearance;
#[path = "preferences/bluetooth.rs"]
mod bluetooth;
#[path = "preferences/desktop_services.rs"]
mod desktop_services;
#[path = "preferences/keyboard.rs"]
pub(crate) mod keyboard;
#[path = "preferences/mouse.rs"]
mod mouse;
#[path = "preferences/multitask.rs"]
mod multitask;
#[path = "preferences/online_accounts.rs"]
mod online_accounts;
#[path = "preferences/power.rs"]
pub(crate) mod power;
#[path = "preferences/printers.rs"]
mod printers;
#[path = "preferences/security.rs"]
mod security;
#[path = "preferences/sound.rs"]
mod sound;
#[path = "preferences/system.rs"]
mod system;

use crate::compositor::{self, Output, OutputMode as Mode, OutputSetting as Setting};
use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::rc::Rc;
use std::time::Duration;

const CONFIRM_SECONDS: i64 = 15;
pub const PREVIEW_COMMAND: &str = "output-preview";

impl Mode {
    fn argument(&self) -> String {
        format!(
            "{}x{}@{:.3}",
            self.width,
            self.height,
            f64::from(self.refresh_rate) / 1000.0
        )
    }

    fn label(&self) -> String {
        format!(
            "{} × {} · {:.3} Hz",
            self.width,
            self.height,
            f64::from(self.refresh_rate) / 1000.0
        )
    }
}

impl Output {
    fn mode(&self) -> Option<&Mode> {
        self.modes.get(self.current_mode?)
    }
}

impl Setting {
    fn argument(self) -> &'static str {
        match self {
            Self::Mode => "mode",
            Self::Scale => "scale",
        }
    }
}

async fn outputs() -> Result<BTreeMap<String, Output>, String> {
    compositor::query(|backend| backend.outputs())
        .await
        .map_err(|error| error.to_string())
}

fn percent(scale: f64) -> String {
    let formatted = format!("{:.2}", scale * 100.0);
    format!("{}%", formatted.trim_end_matches('0').trim_end_matches('.'))
}

fn drawing(output: &Output) -> gtk::DrawingArea {
    let ratio = output
        .logical
        .as_ref()
        .map(|logical| (logical.width, logical.height))
        .or_else(|| output.mode().map(|mode| (mode.width, mode.height)))
        .filter(|(width, height)| *width > 0 && *height > 0)
        .map_or(16.0 / 9.0, |(width, height)| {
            f64::from(width) / f64::from(height)
        });
    let area = gtk::DrawingArea::builder()
        .content_width(112)
        .content_height(76)
        .build();
    area.set_draw_func(move |_, cr, width, height| {
        let width = f64::from(width);
        let height = f64::from(height);
        if width <= 8.0 || height <= 20.0 {
            return;
        }
        let screen = (width - 8.0).min((height - 20.0) * ratio);
        let screen_height = screen / ratio;
        let x = (width - screen) / 2.0;
        let y = (height - screen_height - 14.0) / 2.0;
        cr.set_source_rgba(0.31, 0.56, 0.86, 0.20);
        cr.rectangle(x, y, screen, screen_height);
        let _ = cr.fill_preserve();
        cr.set_source_rgba(0.31, 0.56, 0.86, 0.95);
        cr.set_line_width(2.0);
        let _ = cr.stroke();
        cr.move_to(width / 2.0, y + screen_height);
        cr.line_to(width / 2.0, y + screen_height + 10.0);
        cr.move_to(width / 2.0 - 13.0, y + screen_height + 10.0);
        cr.line_to(width / 2.0 + 13.0, y + screen_height + 10.0);
        let _ = cr.stroke();
    });
    area
}

fn settings_navigation_button(title: &str) -> gtk::Button {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let name = label(title, "prefs-row-title");
    name.set_hexpand(true);
    row.append(&name);
    row.append(&gtk::Image::from_icon_name("go-next-symbolic"));
    let button = gtk::Button::builder().child(&row).build();
    for class in ["flat", "prefs-group", "prefs-row", "last"] {
        button.add_css_class(class);
    }
    button
}

fn settings_subpage(
    stack: &gtk::Stack,
    home: &gtk::Box,
    id: &'static str,
    title: &str,
    back_label: &str,
) -> gtk::Box {
    let button = settings_navigation_button(title);
    let weak = stack.downgrade();
    button.connect_clicked(move |_| {
        if let Some(stack) = weak.upgrade() {
            stack.set_visible_child_name(id);
        }
    });
    home.append(&button);

    let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
    page.add_css_class("prefs-page-body");
    let back = gtk::Button::from_icon_name("go-previous-symbolic");
    back.set_halign(gtk::Align::Start);
    back.set_tooltip_text(Some(back_label));
    back.update_property(&[gtk::accessible::Property::Label(back_label)]);
    let weak = stack.downgrade();
    back.connect_clicked(move |_| {
        if let Some(stack) = weak.upgrade() {
            stack.set_visible_child_name("home");
        }
    });
    page.append(&back);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&page)
        .build();
    stack.add_named(&scroll, Some(id));
    page
}

fn management_switch(page: &gtk::Box, title: &str, section: &'static str) -> gtk::Box {
    let toggle = configured_switch(page, title, section);
    let controls = gtk::Box::new(gtk::Orientation::Vertical, 12);
    page.append(&controls);
    toggle
        .bind_property("active", &controls, "sensitive")
        .sync_create()
        .build();
    controls
}

fn configured_switch(page: &gtk::Box, title: &str, section: &'static str) -> gtk::Switch {
    let (row, toggle) = multitask::panel_switch(title, true);
    row.add_css_class("prefs-group");
    page.append(&row);
    let status = label("", "error");
    status.set_visible(false);
    page.append(&status);
    toggle.set_sensitive(false);
    let directory = glib::user_config_dir().join("palobar");
    let file = directory.join("config.json");
    let loading = std::cell::Cell::new(true);
    toggle.connect_active_notify({
        let file = file.clone();
        let status = status.downgrade();
        move |toggle| {
            if !toggle.is_sensitive() {
                return;
            }
            toggle.set_sensitive(false);
            let active = toggle.is_active();
            let file = file.clone();
            let (toggle, status) = (toggle.downgrade(), status.clone());
            glib::spawn_future_local(async move {
                let result = gio::spawn_blocking(move || -> Result<(), String> {
                    std::fs::create_dir_all(file.parent().expect("configuration directory"))
                        .map_err(|error| error.to_string())?;
                    crate::config::update_config(&gio::File::for_path(file), |config| {
                        if config[section].is_null() {
                            config[section] = serde_json::json!({});
                        }
                        let settings = config[section]
                            .as_object_mut()
                            .ok_or("Settings must be a JSON object.")?;
                        settings.insert("enabled".into(), active.into());
                        Ok(true)
                    })
                    .map_err(|error| error.to_string())
                })
                .await;
                let error = match result {
                    Ok(Ok(())) => None,
                    Ok(Err(error)) => Some(error),
                    Err(_) => Some("Configuration worker stopped unexpectedly.".into()),
                };
                if let Some(toggle) = toggle.upgrade() {
                    if error.is_some() {
                        toggle.set_active(!active);
                    }
                    toggle.set_sensitive(true);
                }
                if let Some(status) = status.upgrade() {
                    status.set_visible(error.is_some());
                    if let Some(error) = error {
                        status.set_text(&format!("Could not save settings. {error}"));
                    }
                }
            });
        }
    });
    row.connect_map({
        let toggle = toggle.downgrade();
        move |_| {
            if !loading.replace(false) {
                return;
            }
            let (toggle, status, file) = (toggle.clone(), status.downgrade(), file.clone());
            glib::spawn_future_local(async move {
                let result = gio::spawn_blocking(move || {
                    crate::config::read_config(&gio::File::for_path(file))
                        .map(|(config, _)| config[section]["enabled"].as_bool().unwrap_or(true))
                        .map_err(|error| error.to_string())
                })
                .await;
                match result {
                    Ok(Ok(active)) => {
                        if let Some(toggle) = toggle.upgrade() {
                            toggle.set_active(active);
                            toggle.set_sensitive(true);
                        }
                    }
                    _ => {
                        if let Some(status) = status.upgrade() {
                            status.set_text("Could not read management settings.");
                            status.set_visible(true);
                        }
                    }
                }
            });
        }
    });
    toggle
}

fn label(text: &str, class: &str) -> gtk::Label {
    let label = gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .build();
    label.add_css_class(class);
    label
}

fn editor_debug(message: std::fmt::Arguments<'_>) {
    if std::env::var_os("PALOBAR_DEBUG_EDITOR").is_some() {
        eprintln!("[palobar editor] {message}");
    }
}

fn launch_text_editor(
    file: &gio::File,
    context: Option<&gio::AppLaunchContext>,
) -> Result<(), String> {
    let desktop_error = match gio::AppInfo::default_for_type("text/plain", false) {
        Some(editor) => {
            editor_debug(format_args!(
                "GIO selected {}, desktop ID {:?}, executable {:?}",
                editor.display_name(),
                editor.id(),
                editor.executable(),
            ));
            match editor.launch(std::slice::from_ref(file), context) {
                Ok(()) => {
                    editor_debug(format_args!("GIO accepted the launch request"));
                    return Ok(());
                }
                Err(error) => format!("Could not launch {}. {error}", editor.display_name()),
            }
        }
        None => "No default application is configured for plain text.".to_owned(),
    };

    editor_debug(format_args!("{desktop_error}"));
    let (variable, command) = ["VISUAL", "EDITOR"]
        .into_iter()
        .find_map(|variable| {
            std::env::var_os(variable)
                .filter(|command| !command.is_empty())
                .map(|command| (variable, command))
        })
        .ok_or(desktop_error)?;
    let editor = glib::shell_parse_argv(&command)
        .map_err(|error| format!("Could not parse the configured editor command. {error}"))?;
    let path = file
        .path()
        .ok_or("The configured editor requires a local file.")?;
    let (terminal, flag) = crate::run_command::find_terminal()
        .ok_or("No terminal emulator was found for the editor configured in VISUAL or EDITOR.")?;
    let mut argv = vec![OsStr::new(&terminal)];
    argv.extend(flag.map(OsStr::new));
    argv.extend(editor.iter().map(OsString::as_os_str));
    argv.push(path.as_os_str());
    editor_debug(format_args!(
        "Launching {variable} editor {:?} via terminal {terminal}",
        editor.first(),
    ));
    let child = gio::Subprocess::newv(&argv, gio::SubprocessFlags::NONE)
        .map_err(|error| format!("Could not launch the configured editor. {error}"))?;
    editor_debug(format_args!(
        "Terminal started, PID {:?}",
        child.identifier()
    ));
    if std::env::var_os("PALOBAR_DEBUG_EDITOR").is_some() {
        child.wait_check_async(gio::Cancellable::NONE, |result| {
            editor_debug(format_args!("Terminal exit: {result:?}"));
        });
    }
    Ok(())
}

fn research_page(window: &gtk::ApplicationWindow) -> gtk::ScrolledWindow {
    let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
    page.add_css_class("prefs-page-body");
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    for class in ["prefs-group", "prefs-row", "last"] {
        row.add_css_class(class);
    }
    let title = label("Run Commands history", "prefs-row-title");
    title.set_hexpand(true);
    row.append(&title);
    let edit = gtk::Button::with_label("Edit");
    edit.add_css_class("prefs-btn");
    edit.update_property(&[gtk::accessible::Property::Label(
        "Edit Run Commands history",
    )]);
    row.append(&edit);
    page.append(&row);

    let status = label("", "error");
    status.set_visible(false);
    page.append(&status);
    let window = window.downgrade();
    edit.connect_clicked(move |_| {
        let result = (|| -> Result<(), String> {
            let path = crate::history::history_path()
                .ok_or("Could not locate the command history file.")?;
            match std::fs::metadata(&path) {
                Ok(metadata) if metadata.is_file() => {}
                Ok(_) => return Err("The command history path is not a file.".into()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return Err("No command history file exists yet.".into());
                }
                Err(error) => return Err(format!("Could not access command history. {error}")),
            }
            let context = window
                .upgrade()
                .map(|window| WidgetExt::display(&window).app_launch_context());
            launch_text_editor(
                &gio::File::for_path(path),
                context.as_ref().map(|context| context.upcast_ref()),
            )
        })();
        status.set_visible(result.is_err());
        if let Err(error) = result {
            status.set_text(&error);
        }
    });
    page.append(&label("Search Providers", "prefs-group-title"));
    page.append(&label("Enabled providers receive your launcher searches and can return results from their applications.", "prefs-muted"));
    let providers = gtk::Box::new(gtk::Orientation::Vertical, 0);
    providers.add_css_class("prefs-group");
    page.append(&providers);
    let provider_status = label("", "prefs-muted");
    page.append(&provider_status);
    page.connect_map({
        let providers = providers.downgrade();
        let status = provider_status.downgrade();
        move |_| {
            let (providers, status) = (providers.clone(), status.clone());
            glib::spawn_future_local(async move {
                let result =
                    gio::spawn_blocking(crate::search_provider::configured_providers).await;
                let (Some(providers), Some(status)) = (providers.upgrade(), status.upgrade())
                else {
                    return;
                };
                while let Some(child) = providers.first_child() {
                    providers.remove(&child);
                }
                let entries = match result {
                    Ok(Ok(entries)) => entries,
                    Ok(Err(error)) => {
                        status.set_text(&format!("Could not load search providers. {error}"));
                        return;
                    }
                    Err(_) => {
                        status.set_text("Could not load search providers.");
                        return;
                    }
                };
                status.set_text(if entries.is_empty() {
                    "No SearchProvider2 providers detected."
                } else {
                    ""
                });
                providers.set_visible(!entries.is_empty());
                let count = entries.len();
                for (index, entry) in entries.into_iter().enumerate() {
                    let provider = entry.provider;
                    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
                    row.add_css_class("prefs-row");
                    if index + 1 == count {
                        row.add_css_class("last");
                    }
                    let icon = provider
                        .icon
                        .as_deref()
                        .and_then(|icon| gio::Icon::for_string(icon).ok())
                        .unwrap_or_else(|| gio::ThemedIcon::new("system-search-symbolic").upcast());
                    let icon = gtk::Image::from_gicon(&icon);
                    icon.set_pixel_size(32);
                    row.append(&icon);
                    let detail = gtk::Box::new(gtk::Orientation::Vertical, 3);
                    detail.set_hexpand(true);
                    detail.append(&label(&provider.name, "prefs-row-title"));
                    let id = label(&provider.desktop_id, "prefs-muted");
                    id.set_wrap_mode(gtk::pango::WrapMode::WordChar);
                    detail.append(&id);
                    row.append(&detail);
                    let toggle = gtk::Switch::builder()
                        .active(entry.enabled)
                        .valign(gtk::Align::Center)
                        .build();
                    toggle.update_property(&[gtk::accessible::Property::Label(&provider.name)]);
                    row.append(&toggle);
                    providers.append(&row);
                    let saved = Rc::new(Cell::new(entry.enabled));
                    let busy = Rc::new(Cell::new(false));
                    let status = status.downgrade();
                    toggle.connect_active_notify(move |toggle| {
                        if busy.get() || toggle.is_active() == saved.get() {
                            return;
                        }
                        let active = toggle.is_active();
                        busy.set(true);
                        toggle.set_sensitive(false);
                        let (saved, busy, toggle, status, id) = (
                            saved.clone(),
                            busy.clone(),
                            toggle.downgrade(),
                            status.clone(),
                            provider.desktop_id.clone(),
                        );
                        glib::spawn_future_local(async move {
                            let result = gio::spawn_blocking(move || {
                                crate::search_provider::set_enabled(&id, active)
                            })
                            .await;
                            let message = match result {
                                Ok(Ok(())) => {
                                    saved.set(active);
                                    String::new()
                                }
                                Ok(Err(error)) => {
                                    format!("Could not save search provider settings. {error}")
                                }
                                Err(_) => "Could not save search provider settings.".into(),
                            };
                            if let Some(toggle) = toggle.upgrade() {
                                toggle.set_active(saved.get());
                                toggle.set_sensitive(true);
                            }
                            busy.set(false);
                            if let Some(status) = status.upgrade() {
                                status.set_text(&message);
                            }
                        });
                    });
                }
            });
        }
    });
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&page)
        .build()
}

fn append_dependency_warning(page: &gtk::Box, program: &'static str, message: &str) {
    let warning = label(message, "error");
    warning.set_visible(false);
    page.append(&warning);
    page.connect_map({
        let warning = warning.downgrade();
        move |_| {
            if let Some(warning) = warning.upgrade() {
                warning.set_visible(glib::find_program_in_path(program).is_none());
            }
        }
    });
}

fn fallback_page() -> gtk::Box {
    let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
    page.add_css_class("prefs-page-body");
    page.append(&label("Palobar Configuration", "prefs-group-title"));
    let path = glib::user_config_dir().join("palobar/config.json");
    let config_group = gtk::Box::new(gtk::Orientation::Vertical, 0);
    config_group.add_css_class("prefs-group");
    let path_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    path_row.add_css_class("prefs-row");
    let path_label = label(&path.display().to_string(), "prefs-row-title");
    path_label.set_selectable(true);
    path_label.set_hexpand(true);
    path_label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    path_row.append(&path_label);
    let edit = gtk::Button::with_label("Edit");
    edit.add_css_class("prefs-btn");
    path_row.append(&edit);
    config_group.append(&path_row);
    page.append(&config_group);

    let status = label("", "error");
    status.set_visible(false);
    page.append(&status);
    edit.connect_clicked({
        let path = path.clone();
        let status = status.downgrade();
        move |_| {
            let result = (|| -> Result<(), String> {
                let parent = path
                    .parent()
                    .ok_or("Configuration path has no parent directory")?;
                std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
                if !path.exists() {
                    std::fs::write(&path, "{}\n").map_err(|error| error.to_string())?;
                }
                let file = gio::File::for_path(&path);
                launch_text_editor(&file, None)
            })();
            if let Some(status) = status.upgrade() {
                match result {
                    Ok(()) => status.set_visible(false),
                    Err(error) => {
                        status.set_text(&format!("Could not open the configuration file. {error}"));
                        status.set_visible(true);
                    }
                }
            }
        }
    });

    page.append(&label("Other Settings Applications", "prefs-group-title"));
    let buttons = gtk::Box::new(gtk::Orientation::Vertical, 8);
    buttons.set_halign(gtk::Align::Center);
    page.append(&buttons);
    let status = label("", "error");
    status.set_halign(gtk::Align::Center);
    status.set_visible(false);
    page.append(&status);

    for (name, executable) in [
        ("_GNOME Settings", "gnome-control-center"),
        ("_KDE System Settings", "systemsettings"),
        ("_Xfce Settings", "xfce4-settings-manager"),
        ("_COSMIC Settings", "cosmic-settings"),
    ] {
        let button = gtk::Button::with_mnemonic(&format!("Open {name}"));
        button.add_css_class("prefs-btn");
        button.set_sensitive(false);
        page.connect_map({
            let button = button.clone();
            move |_| {
                let available = glib::find_program_in_path(executable).is_some();
                let missing = format!("{executable} was not found in PATH.");
                button.set_sensitive(available);
                button.set_tooltip_text((!available).then_some(missing.as_str()));
            }
        });
        button.connect_clicked({
            let status = status.downgrade();
            move |button| {
                let Some(status_label) = status.upgrade() else {
                    return;
                };
                status_label.set_visible(false);
                let Some(path) = glib::find_program_in_path(executable) else {
                    button.set_sensitive(false);
                    status_label.set_text(&format!("{executable} was not found in PATH."));
                    status_label.set_visible(true);
                    return;
                };
                let launcher = gio::SubprocessLauncher::new(gio::SubprocessFlags::NONE);
                if executable == "gnome-control-center" {
                    launcher.setenv("XDG_CURRENT_DESKTOP", "GNOME", true);
                }
                match launcher.spawn(&[path.as_os_str()]) {
                    Ok(process) => {
                        let status = status.clone();
                        glib::spawn_future_local(async move {
                            if let (Err(error), Some(status)) =
                                (process.wait_check_future().await, status.upgrade())
                            {
                                status.set_text(&format!("Could not open {executable}. {error}"));
                                status.set_visible(true);
                            }
                        });
                    }
                    Err(error) => {
                        status_label.set_text(&format!("Could not open {executable}. {error}"));
                        status_label.set_visible(true);
                    }
                }
            }
        });
        buttons.append(&button);
    }
    page
}

fn choose_image(
    window: &gtk::ApplicationWindow,
    title: &str,
    on_selected: impl Fn(Result<&str, &str>) + 'static,
) {
    if gio::SettingsSchemaSource::default()
        .and_then(|source| source.lookup("org.gtk.gtk4.Settings.FileChooser", true))
        .is_none()
    {
        on_selected(Err("The GTK file chooser settings schema is missing."));
        return;
    }
    let chooser = gtk::FileChooserDialog::new(
        Some(title),
        Some(window),
        gtk::FileChooserAction::Open,
        &[
            ("Cancel", gtk::ResponseType::Cancel),
            ("Choose", gtk::ResponseType::Accept),
        ],
    );
    chooser.set_modal(true);
    chooser.set_destroy_with_parent(true);
    chooser.set_default_response(gtk::ResponseType::Accept);
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("Images"));
    filter.add_pixbuf_formats();
    chooser.add_filter(&filter);
    chooser.connect_response(move |chooser, response| {
        if response == gtk::ResponseType::Accept {
            let filename = chooser.file().and_then(|file| file.path());
            on_selected(
                filename
                    .as_deref()
                    .and_then(|path| path.to_str())
                    .ok_or("Choose an image with a valid local path."),
            );
        }
        chooser.destroy();
    });
    chooser.present();
}

struct Page {
    window: glib::WeakRef<gtk::ApplicationWindow>,
    cards: gtk::Box,
    busy: Cell<bool>,
    confirmation: RefCell<Option<gio::OutputStream>>,
}

impl Page {
    fn rebuild(self: &Rc<Self>, result: Result<BTreeMap<String, Output>, String>) {
        while let Some(child) = self.cards.first_child() {
            self.cards.remove(&child);
        }
        match result {
            Ok(outputs) if !outputs.is_empty() => {
                for output in outputs.values() {
                    self.cards.append(&self.card(output));
                }
            }
            Ok(_) => self
                .cards
                .append(&label("No connected displays", "prefs-muted")),
            Err(error) => {
                eprintln!("[outputs] {error}");
                self.cards
                    .append(&label("Could not list displays", "prefs-muted"));
            }
        }
    }

    fn card(self: &Rc<Self>, output: &Output) -> gtk::Box {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 0);
        card.add_css_class("prefs-group");
        let active = output.mode().zip(output.logical.as_ref());
        let summary = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        summary.add_css_class("prefs-row");
        if active.is_none() {
            summary.add_css_class("last");
        }
        summary.append(&drawing(output));
        let details = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        let name = output
            .model
            .as_deref()
            .filter(|model| !model.is_empty())
            .map_or_else(
                || output.name.clone(),
                |model| format!("{model} ({})", output.name),
            );
        details.append(&label(&name, "prefs-row-title"));
        let status = active.map_or_else(
            || "Display off".into(),
            |(mode, logical)| {
                format!(
                    "{} × {} · {}",
                    mode.width,
                    mode.height,
                    percent(logical.scale)
                )
            },
        );
        details.append(&label(&status, "prefs-muted"));
        summary.append(&details);
        card.append(&summary);
        if let Some((mode, logical)) = active {
            if !output.is_custom_mode {
                let choices = output
                    .modes
                    .iter()
                    .map(|mode| (mode.label(), mode.argument()))
                    .collect();
                self.setting(
                    &card,
                    &output.name,
                    "Resolution",
                    Setting::Mode,
                    choices,
                    &mode.argument(),
                );
            }
            let mut scales = vec![1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, logical.scale];
            scales.sort_by(f64::total_cmp);
            scales.dedup();
            let choices = scales
                .into_iter()
                .map(|scale| (percent(scale), scale.to_string()))
                .collect();
            self.setting(
                &card,
                &output.name,
                "Scale",
                Setting::Scale,
                choices,
                &logical.scale.to_string(),
            );
        }
        card
    }

    fn setting(
        self: &Rc<Self>,
        parent: &gtk::Box,
        output: &str,
        title: &str,
        setting: Setting,
        choices: Vec<(String, String)>,
        current: &str,
    ) {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.add_css_class("prefs-row");
        if matches!(setting, Setting::Scale) {
            row.add_css_class("last");
        }
        let title = label(title, "prefs-row-title");
        title.set_hexpand(true);
        row.append(&title);
        let labels: Vec<_> = choices.iter().map(|(label, _)| label.as_str()).collect();
        let dropdown = gtk::DropDown::from_strings(&labels);
        let original = choices
            .iter()
            .position(|(_, value)| value == current)
            .map_or(gtk::INVALID_LIST_POSITION, |index| index as u32);
        dropdown.set_selected(original);
        dropdown.set_size_request(145, -1);
        let apply = gtk::Button::with_label("Apply");
        apply.add_css_class("prefs-btn");
        apply.set_sensitive(false);
        let weak = apply.downgrade();
        dropdown.connect_selected_notify(move |dropdown| {
            if let Some(apply) = weak.upgrade() {
                let selected = dropdown.selected();
                apply.set_sensitive(selected != original && selected != gtk::INVALID_LIST_POSITION);
            }
        });
        let weak_selection = dropdown.downgrade();
        let weak_page = Rc::downgrade(self);
        let output = output.to_owned();
        apply.connect_clicked(move |_| {
            if let (Some(page), Some(dropdown)) = (weak_page.upgrade(), weak_selection.upgrade()) {
                if let Some((_, value)) = choices.get(dropdown.selected() as usize) {
                    page.apply(output.clone(), setting, value.clone());
                }
            }
        });
        row.append(&dropdown);
        row.append(&apply);
        parent.append(&row);
    }

    fn apply(self: &Rc<Self>, output: String, setting: Setting, value: String) {
        if self.busy.replace(true) {
            return;
        }
        self.cards.set_sensitive(false);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = preview(&weak, &output, setting, &value).await;
            let snapshot = outputs().await;
            let Some(page) = weak.upgrade() else { return };
            page.busy.set(false);
            page.cards.set_sensitive(true);
            page.rebuild(snapshot);
            if let (Err(error), Some(window)) = (result, page.window.upgrade()) {
                let dialog = gtk::MessageDialog::builder()
                    .transient_for(&window)
                    .modal(true)
                    .destroy_with_parent(true)
                    .buttons(gtk::ButtonsType::Close)
                    .text("Could not change display settings")
                    .secondary_text(error)
                    .build();
                dialog.connect_response(|dialog, _| dialog.destroy());
                dialog.present();
            }
        });
    }
}

fn confirm(input: &RefCell<Option<gio::OutputStream>>, keep: bool) {
    if let Some(input) = input.take() {
        if keep {
            let _ = input.write_bytes(&glib::Bytes::from_static(b"keep\n"), gio::Cancellable::NONE);
        }
        let _ = input.close(gio::Cancellable::NONE);
    }
}

async fn preview(
    page: &std::rc::Weak<Page>,
    output: &str,
    setting: Setting,
    value: &str,
) -> Result<(), String> {
    let snapshot = outputs().await?;
    let output_state = snapshot
        .get(output)
        .ok_or("The display is no longer active.")?;
    let (mode, logical) = output_state
        .mode()
        .zip(output_state.logical.as_ref())
        .ok_or("The display is no longer active.")?;
    let previous = match setting {
        Setting::Mode => {
            if output_state.is_custom_mode
                || !output_state
                    .modes
                    .iter()
                    .any(|mode| mode.argument() == value)
            {
                return Err("This display mode is no longer available for testing.".into());
            }
            mode.argument()
        }
        Setting::Scale => logical.scale.to_string(),
    };
    if value == previous {
        return Ok(());
    }
    let Some(page_ref) = page.upgrade() else {
        return Ok(());
    };
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let argv = [
        executable.as_os_str(),
        OsStr::new(PREVIEW_COMMAND),
        OsStr::new(output),
        OsStr::new(setting.argument()),
        OsStr::new(value),
        OsStr::new(&previous),
    ];
    let process = gio::Subprocess::newv(
        &argv,
        gio::SubprocessFlags::STDIN_PIPE | gio::SubprocessFlags::STDOUT_PIPE,
    )
    .map_err(|error| error.to_string())?;
    page_ref.confirmation.replace(process.stdin_pipe());
    drop(page_ref);
    let stdout = gio::DataInputStream::new(&process.stdout_pipe().expect("stdout pipe requested"));
    let ready = stdout.read_line_future(glib::Priority::DEFAULT).await;
    let deadline = ready.ok().flatten().and_then(|line| {
        std::str::from_utf8(&line)
            .ok()?
            .strip_prefix("ready ")?
            .parse::<i64>()
            .ok()
    });
    let deadline = deadline.filter(|deadline| *deadline > glib::monotonic_time());
    let mut dialog = None;
    let mut timer = None;
    if let Some(page_ref) = page.upgrade() {
        if let (Some(deadline), Some(window)) = (deadline, page_ref.window.upgrade()) {
            let confirmation = gtk::MessageDialog::builder()
                .transient_for(&window)
                .modal(true)
                .destroy_with_parent(true)
                .text("Keep these display settings?")
                .secondary_text(countdown(deadline))
                .build();
            confirmation.add_button("Revert", gtk::ResponseType::Cancel);
            confirmation.add_button("Keep Changes", gtk::ResponseType::Accept);
            confirmation.set_default_response(gtk::ResponseType::Cancel);
            let owner = Rc::downgrade(&page_ref);
            confirmation.connect_response(move |dialog, response| {
                if let Some(owner) = owner.upgrade() {
                    confirm(&owner.confirmation, response == gtk::ResponseType::Accept);
                }
                dialog.hide();
            });
            let owner = Rc::downgrade(&page_ref);
            confirmation.connect_close_request(move |_| {
                if let Some(owner) = owner.upgrade() {
                    confirm(&owner.confirmation, false);
                }
                glib::Propagation::Proceed
            });
            let weak = confirmation.downgrade();
            timer = Some(glib::timeout_add_local(
                Duration::from_millis(200),
                move || {
                    if let Some(dialog) = weak.upgrade() {
                        dialog.set_secondary_text(Some(&countdown(deadline)));
                    }
                    glib::ControlFlow::Continue
                },
            ));
            confirmation.present();
            dialog = Some(confirmation);
        } else {
            confirm(&page_ref.confirmation, false);
        }
    }
    let waited = process.wait_future().await;
    if let Some(timer) = timer {
        timer.remove();
    }
    if let Some(dialog) = dialog {
        dialog.destroy();
    }
    if let Some(page_ref) = page.upgrade() {
        confirm(&page_ref.confirmation, false);
    }
    waited.map_err(|error| error.to_string())?;
    match process.has_exited().then(|| process.exit_status()) {
        Some(0 | 2) => Ok(()),
        Some(4) => Err("The compositor could not restore the previous display setting.".into()),
        _ => Err("The compositor rejected the requested display setting.".into()),
    }
}

fn countdown(deadline: i64) -> String {
    let seconds = (deadline - glib::monotonic_time()).max(0);
    format!(
        "Previous settings will be restored in {} seconds.",
        (seconds + 999_999) / 1_000_000
    )
}

// This worker owns the deadline independently of the preferences window.
pub fn run_preview(args: &[OsString]) -> glib::ExitCode {
    let [output, setting, value, previous] = args else {
        return glib::ExitCode::FAILURE;
    };
    let setting = match setting.to_str() {
        Some("mode") => Setting::Mode,
        Some("scale") => Setting::Scale,
        _ => return glib::ExitCode::FAILURE,
    };
    unsafe { libc::setpgid(0, 0) };
    let change = |value: &OsStr| {
        compositor::active()
            .and_then(|backend| backend.set_output(output, setting, value))
            .is_ok()
    };
    if !change(value) {
        return if change(previous) {
            glib::ExitCode::new(3)
        } else {
            glib::ExitCode::new(4)
        };
    }
    let deadline = glib::monotonic_time() + CONFIRM_SECONDS * 1_000_000;
    let ready = writeln!(io::stdout(), "ready {deadline}").and_then(|()| io::stdout().flush());
    if ready.is_ok() && keep_before(deadline) {
        return glib::ExitCode::SUCCESS;
    }
    if change(previous) {
        glib::ExitCode::new(2)
    } else {
        glib::ExitCode::new(4)
    }
}

fn keep_before(deadline: i64) -> bool {
    for byte in b"keep\n" {
        let remaining = deadline - glib::monotonic_time();
        if remaining <= 0 {
            return false;
        }
        let timeout = ((remaining + 999) / 1000) as i32;
        let mut fd = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&mut fd, 1, timeout) } <= 0 || glib::monotonic_time() >= deadline {
            return false;
        }
        let mut received = [0_u8];
        if unsafe { libc::read(libc::STDIN_FILENO, received.as_mut_ptr().cast(), 1) } != 1
            || received[0] != *byte
        {
            return false;
        }
    }
    true
}

const PREFERENCES_APP_ID: &str = "io.Palobar.Preferences";

fn build(app: &gtk::Application) {
    if let Some(window) = app
        .windows()
        .into_iter()
        .find(|window| window.has_css_class("prefs-window"))
    {
        window.present();
        glib::spawn_future_local(async {
            let result = crate::compositor::query(|backend| {
                let windows = backend.windows()?;
                let pid = std::process::id();
                if let Some(window) = windows.iter().find(|window| {
                    window.app_id.as_deref() == Some(PREFERENCES_APP_ID)
                        && window.pid.is_none_or(|owner| owner == pid)
                }) {
                    if !window.is_focused {
                        backend.execute(crate::compositor::Action::FocusWindow(window.id))?;
                    }
                }
                Ok(())
            })
            .await;
            if let Err(error) = result {
                editor_debug(format_args!(
                    "Could not focus settings through the compositor: {error}"
                ));
            }
        });
        return;
    }
    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title("Palobar Settings")
        .default_width(740)
        .default_height(540)
        .icon_name("io.Palobar.Preferences")
        .build();
    window.add_css_class("prefs-window");
    let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    let sidebar = gtk::Box::new(gtk::Orientation::Vertical, 4);
    sidebar.add_css_class("prefs-sidebar");
    sidebar.append(&label("Settings", "prefs-sidebar-title"));
    let navigation = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::Browse)
        .build();
    navigation.add_css_class("prefs-navigation");
    let navigation_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_width(true)
        .vexpand(true)
        .child(&navigation)
        .build();
    sidebar.append(&navigation_scroll);
    root.append(&sidebar);

    let pane = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let header = label("Output", "prefs-page-header");
    pane.append(&header);
    let stack = gtk::Stack::builder()
        .hexpand(true)
        .vexpand(true)
        .transition_type(gtk::StackTransitionType::Crossfade)
        .transition_duration(150)
        .build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.add_css_class("prefs-page-body");
    content.append(&label("Temporary settings", "prefs-group-title"));
    let cards = gtk::Box::new(gtk::Orientation::Vertical, 12);
    cards.append(&label("Loading displays…", "prefs-muted"));
    content.append(&cards);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&content)
        .build();
    stack.add_titled(&bluetooth::build(&window), Some("bluetooth"), "Bluetooth");
    stack.add_titled(&scroll, Some("output"), "Output");
    stack.add_titled(&sound::build(app), Some("sound"), "Sound");
    stack.add_titled(&power::build(), Some("power"), "Power");
    stack.add_titled(&multitask::build(&window), Some("multitask"), "Multitask");
    stack.add_titled(
        &appearance::build(&window),
        Some("appearance"),
        "Appearance",
    );
    let applications = desktop_services::applications();
    stack.add_titled(&applications, Some("applications"), "Applications");
    applications.connect_visible_child_name_notify({
        let stack = stack.downgrade();
        let header = header.downgrade();
        move |applications| {
            if let (Some(stack), Some(header)) = (stack.upgrade(), header.upgrade()) {
                if stack.visible_child_name().as_deref() == Some("applications") {
                    header.set_visible(
                        applications.visible_child_name().as_deref() != Some("portals"),
                    );
                }
            }
        }
    });
    stack.add_titled(
        &desktop_services::notifications(),
        Some("notifications"),
        "Notifications",
    );
    stack.add_titled(
        &online_accounts::build(),
        Some("online-accounts"),
        "Online Accounts",
    );
    stack.add_titled(&research_page(&window), Some("research"), "Research");
    stack.add_titled(&mouse::build(), Some("mouse"), "Mouse");
    stack.add_titled(&keyboard::build(&window), Some("keyboard"), "Keyboard");
    stack.add_titled(&printers::build(), Some("printers"), "Printers");
    stack.add_titled(&security::build(&window), Some("security"), "Security");
    stack.add_titled(&system::build(&window), Some("system"), "System");
    stack.add_titled(&fallback_page(), Some("fallback"), "Fallback");
    let pages = [
        ("bluetooth", "Bluetooth", "bluetooth-active-symbolic"),
        ("output", "Output", "video-display-symbolic"),
        ("sound", "Sound", "multimedia-volume-control-symbolic"),
        ("power", "Power", "battery-good-symbolic"),
        ("multitask", "Multitask", "view-grid-symbolic"),
        (
            "appearance",
            "Appearance",
            "preferences-desktop-wallpaper-symbolic",
        ),
        ("applications", "Applications", "view-app-grid-symbolic"),
        (
            "notifications",
            "Notifications",
            "preferences-system-notifications-symbolic",
        ),
        (
            "online-accounts",
            "Online Accounts",
            "avatar-default-symbolic",
        ),
        ("research", "Research", "system-search-symbolic"),
        ("mouse", "Mouse", "input-mouse-symbolic"),
        ("keyboard", "Keyboard", "input-keyboard-symbolic"),
        ("printers", "Printers", "printer-symbolic"),
        ("security", "Security", "system-lock-screen-symbolic"),
        ("system", "System", "computer-symbolic"),
        ("fallback", "Fallback", "preferences-system-symbolic"),
    ];
    for (_, title, icon) in pages {
        let item = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        item.append(&gtk::Image::from_icon_name(icon));
        item.append(&gtk::Label::new(Some(title)));
        navigation.append(&item);
    }
    navigation.connect_row_selected({
        let stack = stack.downgrade();
        let applications = applications.downgrade();
        move |_, row| {
            let (Some(stack), Some(row)) = (stack.upgrade(), row) else {
                return;
            };
            if let Some(&(name, title, _)) = pages.get(row.index() as usize) {
                stack.set_visible_child_name(name);
                header.set_text(title);
                header.set_visible(
                    name != "applications"
                        || applications
                            .upgrade()
                            .and_then(|page| page.visible_child_name())
                            .as_deref()
                            != Some("portals"),
                );
            }
        }
    });
    navigation.select_row(navigation.row_at_index(0).as_ref());
    pane.append(&stack);
    root.append(&pane);
    window.set_child(Some(&root));
    let page = Rc::new(Page {
        window: window.downgrade(),
        cards,
        busy: Cell::default(),
        confirmation: RefCell::default(),
    });
    let weak = Rc::downgrade(&page);
    window.connect_unrealize(move |_| confirm(&page.confirmation, false));
    glib::spawn_future_local(async move {
        let snapshot = outputs().await;
        if let Some(page) = weak.upgrade() {
            page.rebuild(snapshot);
        }
    });
    window.present();
}

fn follow_color_scheme(app: &gtk::Application) {
    let (Some(appearance), Some(theme)) = (
        crate::quick_settings::appearance(),
        gtk::Settings::default(),
    ) else {
        return;
    };
    let update = move |settings: &gio::Settings| {
        theme.set_gtk_application_prefer_dark_theme(
            settings.string("color-scheme") == "prefer-dark",
        );
    };
    let handler = appearance.connect_changed(Some("color-scheme"), {
        let update = update.clone();
        move |settings, _| update(settings)
    });
    update(&appearance);
    let handler = RefCell::new(Some(handler));
    app.connect_shutdown(move |_| {
        if let Some(handler) = handler.take() {
            appearance.disconnect(handler);
        }
    });
}

pub fn run() -> glib::ExitCode {
    crate::style::prepare();
    let app = gtk::Application::builder()
        .application_id(PREFERENCES_APP_ID)
        .build();
    app.connect_startup(|app| {
        follow_color_scheme(app);
        if let Some(display) = gtk::gdk::Display::default() {
            crate::style::install(
                &display,
                "preferences.css",
                include_str!("css/preferences.css"),
            );
        }
    });
    app.connect_activate(build);
    app.run_with_args::<&str>(&[])
}

pub fn run_global_shortcuts() -> glib::ExitCode {
    crate::style::prepare();
    let app = gtk::Application::builder()
        .application_id("io.Palobar.GlobalShortcuts")
        .build();
    app.connect_startup(follow_color_scheme);
    app.connect_activate(|app| {
        if let Some(window) = app.active_window() {
            window.present();
            return;
        }
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .title("Global Shortcuts")
            .default_width(760)
            .default_height(520)
            .build();
        crate::style::install(
            &gtk::prelude::WidgetExt::display(&window),
            "preferences.css",
            include_str!("css/preferences.css"),
        );
        let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
        page.add_css_class("prefs-page-body");
        keyboard::global_shortcuts(&page);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&page)
            .build();
        window.set_child(Some(&scroll));
        window.present();
    });
    app.run_with_args::<&str>(&[])
}

pub fn launch() -> Result<(), String> {
    launch_command("prefs")
}

fn launch_command(command: &str) -> Result<(), String> {
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    gio::Subprocess::newv(
        &[
            executable.as_os_str(),
            OsStr::new("open"),
            OsStr::new(command),
        ],
        gio::SubprocessFlags::NONE,
    )
    .map(drop)
    .map_err(|error| error.to_string())
}
