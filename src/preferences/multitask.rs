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

pub(super) fn build(window: &gtk::ApplicationWindow) -> gtk::Box {
    let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
    page.add_css_class("prefs-page-body");
    dock_setting(&page);
    let panel = gtk::Expander::builder().label("Panel").build();
    panel.add_css_class("prefs-group");
    panel.add_css_class("prefs-keyboard-section");
    let controls = crate::monitoring::controls();
    controls.set_margin_start(16);
    controls.set_margin_end(16);
    controls.set_margin_bottom(12);
    let panel_settings = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let monitoring = label("Monitoring", "prefs-group-title");
    monitoring.set_margin_start(16);
    panel_settings.append(&monitoring);
    panel_settings.append(&controls);
    panel.set_child(Some(&panel_settings));
    page.append(&panel);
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
    page
}
