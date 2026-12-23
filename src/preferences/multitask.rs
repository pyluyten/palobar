use super::{editor_debug, label, launch_text_editor};
use crate::compositor;
use crate::config::{read_config, update_config};
use crate::dock::ALWAYS_VISIBLE_KEY;
use gtk::prelude::*;
use gtk::{gio, glib};
use sourceview5::prelude::{BufferExt, ViewExt};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

fn open_editor(window: &gtk::ApplicationWindow, file: &gio::File) {
    editor_debug(format_args!("Opening {}", file.parse_name()));
    let context = WidgetExt::display(window).app_launch_context();
    if let Err(error) = launch_text_editor(file, Some(context.upcast_ref())) {
        editor_debug(format_args!("Launch failed: {error}"));
        let dialog = gtk::MessageDialog::builder()
            .transient_for(window)
            .modal(true)
            .destroy_with_parent(true)
            .buttons(gtk::ButtonsType::Close)
            .text("Could not open the compositor configuration")
            .secondary_text(error)
            .build();
        dialog.connect_response(|dialog, _| dialog.destroy());
        dialog.present();
    }
}

fn dock_setting(page: &gtk::Box) {
    const TITLE: &str = "Keep Dock Visible";
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.add_css_class("prefs-group");
    row.add_css_class("prefs-row");
    row.add_css_class("last");
    let title = label(TITLE, "prefs-row-title");
    title.set_hexpand(true);
    row.append(&title);
    let toggle = gtk::Switch::builder().valign(gtk::Align::Center).build();
    toggle.update_property(&[gtk::accessible::Property::Label(TITLE)]);
    row.append(&toggle);
    page.append(&row);

    let status = label("", "error");
    status.set_visible(false);
    page.append(&status);
    let directory = glib::user_config_dir().join("palobar");
    let config = gio::File::for_path(directory.join("config.json"));
    let saved = Rc::new(Cell::new(false));
    page.connect_map({
        let toggle = toggle.clone();
        let config = config.clone();
        let saved = saved.clone();
        let status = status.clone();
        move |_| match read_config(&config) {
            Ok((value, _)) => {
                let enabled = value[ALWAYS_VISIBLE_KEY].as_bool().unwrap_or(false);
                saved.set(enabled);
                toggle.set_active(enabled);
                toggle.set_sensitive(true);
                status.set_visible(false);
            }
            Err(error) => {
                toggle.set_sensitive(false);
                status.set_text(&format!("Could not read the dock setting. {error}"));
                status.set_visible(true);
            }
        }
    });
    toggle.connect_active_notify(move |toggle| {
        let enabled = toggle.is_active();
        if enabled == saved.get() {
            return;
        }
        let result = (|| {
            std::fs::create_dir_all(&directory)?;
            update_config(&config, |value| {
                if value[ALWAYS_VISIBLE_KEY].as_bool() == Some(enabled) {
                    return Ok(false);
                }
                value[ALWAYS_VISIBLE_KEY] = enabled.into();
                Ok(true)
            })
        })();
        match result {
            Ok(()) => {
                saved.set(enabled);
                status.set_visible(false);
            }
            Err(error) => {
                toggle.set_active(saved.get());
                status.set_text(&format!("Could not save the dock setting. {error}"));
                status.set_visible(true);
            }
        }
    });
}

pub(super) fn build(window: &gtk::ApplicationWindow) -> gtk::Stack {
    let stack = gtk::Stack::builder()
        .hhomogeneous(false)
        .vhomogeneous(false)
        .build();
    let menu = gtk::Box::new(gtk::Orientation::Vertical, 0);
    menu.add_css_class("prefs-group");
    let home = gtk::Box::new(gtk::Orientation::Vertical, 12);
    home.add_css_class("prefs-page-body");
    home.append(&menu);
    stack.add_named(&home, Some("home"));

    for (id, title, icon) in [
        ("compositor", "Window Manager", "window-new-symbolic"),
        ("overview", "Overview", "view-grid-symbolic"),
        ("dock", "Dock", "view-restore-symbolic"),
        ("launcher", "Launcher", "view-app-grid-symbolic"),
        ("panel", "Panel", "open-menu-symbolic"),
    ] {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.append(&gtk::Image::from_icon_name(icon));
        let title = label(title, "prefs-row-title");
        title.set_hexpand(true);
        row.append(&title);
        row.append(&gtk::Image::from_icon_name("go-next-symbolic"));
        let button = gtk::Button::builder().child(&row).build();
        button.add_css_class("flat");
        button.add_css_class("prefs-row");
        if id == "panel" {
            button.add_css_class("last");
        }
        let weak = stack.downgrade();
        button.connect_clicked(move |_| {
            if let Some(stack) = weak.upgrade() {
                stack.set_visible_child_name(id);
            }
        });
        menu.append(&button);

        let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
        page.add_css_class("prefs-page-body");
        let back = gtk::Button::from_icon_name("go-previous-symbolic");
        back.set_tooltip_text(Some("Back to Multitask"));
        back.update_property(&[gtk::accessible::Property::Label("Back to Multitask")]);
        back.set_halign(gtk::Align::Start);
        let weak = stack.downgrade();
        back.connect_clicked(move |_| {
            if let Some(stack) = weak.upgrade() {
                stack.set_visible_child_name("home");
            }
        });
        page.append(&back);
        if id == "compositor" {
            compositor_settings(&page, window);
            stack.add_named(&page, Some(id));
        } else {
            match id {
                "overview" => overview_settings(&page),
                "dock" => dock_setting(&page),
                "launcher" => {
                    super::configured_switch(
                        &page,
                        "Workspaces Thumbnails",
                        crate::workspace_preview::SETTINGS_SECTION,
                    );
                }
                _ => panel_settings(&page),
            }
            let scroll = gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .child(&page)
                .build();
            stack.add_named(&scroll, Some(id));
        }
    }
    stack.set_visible_child_name("home");
    stack
}

fn overview_settings(page: &gtk::Box) {
    let (overview_row, overview) = panel_switch("Manage Overview", true);
    overview_row.add_css_class("prefs-group");
    page.append(&overview_row);
    page.append(&label(
        "Shows Palobar’s dock in the Niri overview.",
        "prefs-muted",
    ));

    let (search_row, search) = panel_switch("Show Search Bar", true);
    search_row.add_css_class("prefs-group");
    overview
        .bind_property("active", &search_row, "sensitive")
        .sync_create()
        .build();
    page.append(&search_row);

    let (corner_row, corner) = panel_switch("Hot Corner", true);
    corner_row.add_css_class("prefs-group");
    page.append(&corner_row);
    page.append(&label(
        "On compositors without a built-in hot corner, move the pointer to the top-left corner to toggle the application launcher.",
        "prefs-muted",
    ));
    bind_panel_switches(
        page,
        vec![
            ("overviewEnabled", false, overview),
            (crate::overview::SEARCH_KEY, false, search),
            (crate::bar::HOT_CORNER_KEY, false, corner),
        ],
    );
}

fn panel_settings(page: &gtk::Box) {
    let options = gtk::Box::new(gtk::Orientation::Vertical, 0);
    options.add_css_class("prefs-group");
    let (main_row, main) = panel_switch("Keep Panel Visible", true);
    main_row.add_css_class("prefs-group");
    main_row.set_margin_bottom(4);
    page.append(&main_row);
    let mut switches = vec![("visible", false, main.clone())];
    for (key, title) in crate::bar::PANEL_APPLETS {
        let (row, toggle) = panel_switch(title, false);
        options.append(&row);
        switches.push((key, false, toggle));
    }
    for (index, ((key, _, _), title)) in crate::monitoring::METRICS
        .into_iter()
        .zip([
            "Monitoring: CPU",
            "Monitoring: RAM",
            "Monitoring: Upload",
            "Monitoring: Download",
            "Monitoring: Disk",
        ])
        .enumerate()
    {
        let (row, toggle) = panel_switch(title, index + 1 == crate::monitoring::METRICS.len());
        options.append(&row);
        switches.push((key, true, toggle));
    }
    page.append(&options);
    main.bind_property("active", &options, "sensitive")
        .sync_create()
        .build();
    bind_panel_switches(page, switches);
    system_monitor_setting(page);
}

fn bind_panel_switches(page: &gtk::Box, switches: Vec<(&'static str, bool, gtk::Switch)>) {
    let status = label("", "error");
    status.set_visible(false);
    page.append(&status);

    let syncing = Rc::new(Cell::new(false));
    let directory = glib::user_config_dir().join("palobar");
    let file = gio::File::for_path(directory.join("config.json"));
    for (key, monitoring, toggle) in &switches {
        let (key, monitoring) = (*key, *monitoring);
        let (directory, file, status, syncing) = (
            directory.clone(),
            file.clone(),
            status.downgrade(),
            syncing.clone(),
        );
        toggle.connect_active_notify(move |toggle| {
            if syncing.get() {
                return;
            }
            let active = toggle.is_active();
            let result = (|| {
                std::fs::create_dir_all(&directory)?;
                update_config(&file, |config| {
                    let panel = &mut config["panel"];
                    if panel.is_null() {
                        *panel = serde_json::json!({});
                    }
                    let panel = panel
                        .as_object_mut()
                        .ok_or("Panel settings must be an object.")?;
                    let target = if monitoring {
                        let group = panel
                            .entry("monitoring")
                            .or_insert_with(|| serde_json::json!({}));
                        group
                            .as_object_mut()
                            .ok_or("Monitoring settings must be an object.")?
                    } else {
                        panel
                    };
                    target.insert(key.into(), active.into());
                    Ok(true)
                })
            })();
            if result.is_err() {
                syncing.set(true);
                toggle.set_active(!active);
                syncing.set(false);
            }
            if let Some(status) = status.upgrade() {
                status.set_visible(result.is_err());
                if let Err(error) = result {
                    status.set_text(&format!("Could not save panel settings. {error}"));
                }
            }
        });
    }
    page.connect_map(move |_| {
        syncing.set(true);
        match read_config(&file) {
            Ok((config, _)) => {
                let panel = &config["panel"];
                for (key, monitoring, toggle) in &switches {
                    let settings = if *monitoring {
                        &panel["monitoring"]
                    } else {
                        panel
                    };
                    toggle.set_active(
                        settings[key]
                            .as_bool()
                            .unwrap_or(*key != crate::bar::HOT_CORNER_KEY),
                    );
                    toggle.set_sensitive(true);
                }
                status.set_visible(false);
            }
            Err(error) => {
                for (_, _, toggle) in &switches {
                    toggle.set_sensitive(false);
                }
                status.set_text(&format!("Could not read panel settings. {error}"));
                status.set_visible(true);
            }
        }
        syncing.set(false);
    });
}

fn system_monitor_setting(page: &gtk::Box) {
    use crate::monitoring::{system_monitor_command, COMMAND_KEY, DEFAULT_COMMAND};

    const TITLE: &str = "System Monitor Command";
    let row = gtk::Box::new(gtk::Orientation::Vertical, 6);
    for class in ["prefs-group", "prefs-row", "last"] {
        row.add_css_class(class);
    }
    row.append(&label(TITLE, "prefs-row-title"));
    let entry = gtk::Entry::builder()
        .placeholder_text(DEFAULT_COMMAND)
        .hexpand(true)
        .build();
    entry.update_property(&[gtk::accessible::Property::Label(TITLE)]);
    let save = gtk::Button::with_label("Save");
    save.add_css_class("prefs-btn");
    let input = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    input.append(&entry);
    input.append(&save);
    row.append(&input);
    let status = label("", "prefs-muted");
    status.set_visible(false);
    row.append(&status);
    page.append(&row);

    let directory = glib::user_config_dir().join("palobar");
    let file = gio::File::for_path(directory.join("config.json"));
    page.connect_map({
        let (entry, status, file) = (entry.clone(), status.clone(), file.clone());
        move |_| match read_config(&file) {
            Ok((config, _)) => {
                entry.set_text(system_monitor_command(&config));
                status.set_visible(false);
            }
            Err(error) => {
                status.set_text(&format!("Could not read the monitor command. {error}"));
                status.set_visible(true);
            }
        }
    });
    let store = {
        let status = status.downgrade();
        move |entry: &gtk::Entry| {
            let text = entry.text();
            let command = text.trim();
            let result = (|| {
                if !command.is_empty() {
                    glib::shell_parse_argv(command)?;
                }
                std::fs::create_dir_all(&directory)?;
                update_config(&file, |config| {
                    let panel = &mut config["panel"];
                    if panel.is_null() {
                        *panel = serde_json::json!({});
                    }
                    let panel = panel
                        .as_object_mut()
                        .ok_or("Panel settings must be an object.")?;
                    if command.is_empty() {
                        return Ok(panel.remove(COMMAND_KEY).is_some());
                    }
                    panel.insert(COMMAND_KEY.into(), command.into());
                    Ok(true)
                })
            })();
            if let Some(status) = status.upgrade() {
                match result {
                    Ok(()) => status.set_text("Saved."),
                    Err(error) => {
                        status.set_text(&format!("Could not save the monitor command. {error}"))
                    }
                }
                status.set_visible(true);
            }
        }
    };
    entry.connect_activate(store.clone());
    let entry = entry.downgrade();
    save.connect_clicked(move |_| {
        if let Some(entry) = entry.upgrade() {
            store(&entry);
        }
    });
}

pub(super) fn panel_switch(title: &str, last: bool) -> (gtk::Box, gtk::Switch) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.add_css_class("prefs-row");
    if last {
        row.add_css_class("last");
    }
    let name = label(title, "prefs-row-title");
    name.set_hexpand(true);
    row.append(&name);
    let toggle = gtk::Switch::builder().valign(gtk::Align::Center).build();
    toggle.update_property(&[gtk::accessible::Property::Label(title)]);
    row.append(&toggle);
    (row, toggle)
}

fn compositor_settings(page: &gtk::Box, window: &gtk::ApplicationWindow) {
    let info = gtk::Box::new(gtk::Orientation::Vertical, 6);
    info.add_css_class("prefs-group");
    info.add_css_class("prefs-row");
    info.add_css_class("last");
    let support = label("", "prefs-row-title");
    let details = label("", "prefs-muted");
    details.set_selectable(true);
    info.append(&support);
    info.append(&details);
    let capabilities = label("", "prefs-muted");
    capabilities.set_max_width_chars(55);
    info.append(&capabilities);
    page.append(&info);
    let checking = Rc::new(Cell::new(false));
    page.connect_map(move |_| {
        if checking.get() {
            return;
        }
        let Some(kind) = compositor::detected_kind() else {
            support.set_text("No supported window manager detected.");
            details.set_text("");
            capabilities.set_text("");
            return;
        };
        let supported = kind.supports(compositor::Capability::Version);
        support.set_text(if supported {
            "Your window manager is supported."
        } else {
            "Window manager detected. Native integration is pending."
        });
        let (available, unavailable): (Vec<_>, Vec<_>) = compositor::Capability::ALL
            .into_iter()
            .partition(|feature| kind.supports(*feature));
        let names = |features: Vec<compositor::Capability>| {
            features
                .into_iter()
                .map(compositor::Capability::label)
                .collect::<Vec<_>>()
                .join(", ")
        };
        let available = names(available);
        let unavailable = names(unavailable);
        capabilities.set_text(&format!(
            "Available through native integration: {}\nUnavailable through native integration: {}",
            if available.is_empty() {
                "None"
            } else {
                &available
            },
            if unavailable.is_empty() {
                "None"
            } else {
                &unavailable
            },
        ));
        details.set_text(kind.name());
        checking.set(true);
        let checking = checking.clone();
        let details = details.downgrade();
        glib::spawn_future_local(async move {
            let version = if supported {
                compositor::query(|backend| backend.version()).await.ok()
            } else {
                None
            };
            checking.set(false);
            if let Some(details) = details.upgrade() {
                let version = version.filter(|version| !version.is_empty());
                details.set_text(&format!(
                    "Compositor    {}\nCompositor Version    {}",
                    kind.name(),
                    version.as_deref().unwrap_or("Unavailable"),
                ));
            }
        });
    });

    let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let title = label("Compositor Configuration", "prefs-group-title");
    title.set_hexpand(true);
    header.append(&title);
    let edit = gtk::Button::with_label("Edit");
    edit.add_css_class("prefs-btn");
    edit.set_sensitive(false);
    header.append(&edit);
    page.append(&header);
    let status = label("", "prefs-muted");
    status.set_visible(false);
    page.append(&status);

    sourceview5::init();
    let languages = sourceview5::LanguageManager::new();
    let language_dir = std::env::var_os("PALOBAR_GTKSOURCE_LANGUAGE_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|executable| executable.parent()?.parent().map(Path::to_path_buf))
                .map(|prefix| prefix.join("share/palobar/language-specs"))
                .filter(|directory| directory.join("kdl.lang").is_file())
        })
        .or_else(|| {
            [
                "/usr/local/share/palobar/language-specs",
                "/usr/share/palobar/language-specs",
            ]
            .into_iter()
            .map(PathBuf::from)
            .find(|directory| directory.join("kdl.lang").is_file())
        })
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    let language_dir = language_dir.to_string_lossy();
    let defaults = languages.search_path();
    let search_path: Vec<&str> = std::iter::once(language_dir.as_ref())
        .chain(defaults.iter().map(|dir| dir.as_str()))
        .collect();
    languages.set_search_path(&search_path);
    let buffer = sourceview5::Buffer::new(None);
    let preview = sourceview5::View::with_buffer(&buffer);
    preview.set_show_line_numbers(true);
    preview.set_editable(false);
    preview.set_cursor_visible(false);
    preview.set_monospace(true);
    preview.set_wrap_mode(gtk::WrapMode::Char);
    preview.set_left_margin(8);
    preview.set_right_margin(8);
    preview.set_top_margin(8);
    page.append(
        &gtk::ScrolledWindow::builder()
            .min_content_height(232)
            .vexpand(true)
            .child(&preview)
            .build(),
    );

    let config = Rc::new(RefCell::new(None));
    edit.connect_clicked({
        let window = window.downgrade();
        let config = config.clone();
        move |_| {
            let window = window.upgrade();
            let config = config.borrow();
            editor_debug(format_args!(
                "Edit clicked, window available: {}, file available: {}",
                window.is_some(),
                config.is_some(),
            ));
            if let (Some(window), Some(file)) = (window, config.as_ref()) {
                open_editor(&window, file);
            }
        }
    });
    let loading = Rc::new(Cell::new(false));
    page.connect_map(move |_| {
        if loading.replace(true) {
            return;
        }
        config.replace(None);
        edit.set_sensitive(false);
        preview.set_tooltip_text(None);
        buffer.set_text("");
        buffer.set_language(None::<&sourceview5::Language>);
        status.set_text("Loading configuration…");
        status.set_visible(true);
        let loading = loading.clone();
        let config = config.clone();
        let languages = languages.clone();
        let (edit, preview, buffer, status) = (
            edit.downgrade(),
            preview.downgrade(),
            buffer.downgrade(),
            status.downgrade(),
        );
        glib::spawn_future_local(async move {
            let result = compositor::query(|backend| backend.configuration()).await;
            loading.set(false);
            let (Some(edit), Some(preview), Some(buffer), Some(status)) = (
                edit.upgrade(),
                preview.upgrade(),
                buffer.upgrade(),
                status.upgrade(),
            ) else {
                return;
            };
            match result {
                Ok(document) => {
                    let language = document
                        .syntax
                        .and_then(|syntax| languages.language(syntax));
                    buffer.set_language(language.as_ref());
                    buffer.set_text(&document.contents);
                    status.set_text("Compositor configuration validation failed.");
                    status.set_visible(document.valid == Some(false));
                    preview.set_tooltip_text(document.path.as_deref().and_then(Path::to_str));
                    editor_debug(format_args!(
                        "Loaded configuration path: {:?}",
                        document.path
                    ));
                    let editable = document.path.is_some();
                    config.replace(document.path.map(gio::File::for_path));
                    edit.set_sensitive(editable);
                    if !editable && document.valid != Some(false) {
                        status
                            .set_text("The compositor did not provide a configuration file path.");
                        status.set_visible(true);
                    }
                }
                Err(error) => {
                    editor_debug(format_args!("Could not load configuration: {error}"));
                    status.set_text(&error.to_string());
                }
            }
        });
    });
}
