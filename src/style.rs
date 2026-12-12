use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::Path;

pub(crate) fn set_color_scheme(
    settings: &gio::Settings,
    mode: &str,
) -> Result<(), glib::BoolError> {
    settings.set_string("color-scheme", mode)?;
    let dark = mode == "prefer-dark";
    let (theme, kde_scheme) = if dark {
        ("dark", "BreezeDark")
    } else {
        ("light", "BreezeLight")
    };
    for (program, args) in [
        ("noctalia", &["msg", "theme-mode-set", theme][..]),
        ("dms", &["ipc", "call", "theme", theme][..]),
        ("plasma-apply-colorscheme", &[kde_scheme][..]),
    ] {
        let args = args.to_vec();
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || {
                std::process::Command::new(program).args(args).status()
            })
            .await;
            match result {
                Ok(Ok(status)) if status.success() => {}
                Ok(Ok(status)) => eprintln!("[appearance] {program} exited with {status}"),
                Ok(Err(error)) if error.kind() == ErrorKind::NotFound => {}
                Ok(Err(error)) => eprintln!("[appearance] Could not run {program}: {error}"),
                Err(_) => eprintln!("[appearance] Worker failed for {program}"),
            }
        });
    }
    glib::spawn_future_local(async move {
        let directory = glib::user_config_dir().join("cosmic/com.system76.CosmicTheme.Mode/v1");
        let result = gio::spawn_blocking(move || {
            if !directory.try_exists()? {
                return Ok(());
            }
            let value: &[u8] = if dark { b"true" } else { b"false" };
            gio::File::for_path(directory.join("is_dark")).replace_contents(
                value,
                None,
                false,
                gio::FileCreateFlags::NONE,
                gio::Cancellable::NONE,
            )?;
            Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
        })
        .await;
        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => eprintln!("[appearance] Could not update COSMIC theme: {error}"),
            Err(_) => eprintln!("[appearance] COSMIC theme worker failed"),
        }
    });
    Ok(())
}

struct Style {
    provider: gtk::CssProvider,
    custom: bool,
    displays: Vec<glib::WeakRef<gdk::Display>>,
}

thread_local! {
    static STYLES: RefCell<HashMap<&'static str, Style>> = RefCell::new(HashMap::new());
}

const DEFAULT_STYLES: &[(&str, &str)] = &[
    ("dock.css", include_str!("css/dock.css")),
    ("lockscreen.css", include_str!("css/lockscreen.css")),
    ("overview.css", include_str!("css/overview.css")),
    ("panel.css", include_str!("css/panel.css")),
    ("preferences.css", include_str!("css/preferences.css")),
    ("run_command.css", include_str!("css/run_command.css")),
    (
        "workspace_dialog.css",
        include_str!("css/workspace_dialog.css"),
    ),
];

pub(crate) fn install_panel(display: &gdk::Display) {
    install_accent(display);
    install(display, "panel.css", include_str!("css/panel.css"));
}

pub(crate) fn config_directory() -> std::path::PathBuf {
    glib::user_config_dir().join("palobar")
}

pub(crate) fn copy_default_styles() -> std::io::Result<(usize, usize)> {
    use std::io::Write;

    let directory = config_directory();
    std::fs::create_dir_all(&directory)?;
    let mut copied = 0;
    for (name, css) in DEFAULT_STYLES {
        let path = directory.join(name);
        let mut file = match std::fs::File::create_new(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(std::io::Error::other(format!(
                    "{}: {error}",
                    path.display()
                )))
            }
        };
        if let Err(error) = file.write_all(css.as_bytes()) {
            drop(file);
            let _ = std::fs::remove_file(&path);
            return Err(std::io::Error::other(format!(
                "{}: {error}",
                path.display()
            )));
        }
        copied += 1;
    }
    Ok((copied, DEFAULT_STYLES.len() - copied))
}

fn user_provider(path: &Path) -> Option<gtk::CssProvider> {
    match std::fs::metadata(path) {
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => return None,
        Err(error) => {
            eprintln!(
                "[css] {}: {error}. Using the default style.",
                path.display()
            );
            return None;
        }
    }

    let provider = gtk::CssProvider::new();
    let invalid = std::rc::Rc::new(Cell::new(false));
    let handler = provider.connect_parsing_error({
        let invalid = invalid.clone();
        let path = path.to_owned();
        move |_, section, error| {
            invalid.set(true);
            let location = section.start_location();
            let source = section.file().and_then(|file| file.path());
            eprintln!(
                "[css] {}:{}:{}: {error}",
                source.as_deref().unwrap_or(&path).display(),
                location.lines() + 1,
                location.line_chars() + 1,
            );
        }
    });
    provider.load_from_file(&gio::File::for_path(path));
    provider.disconnect(handler);
    if invalid.get() {
        eprintln!("[css] Using the default style for {}.", path.display());
        None
    } else {
        Some(provider)
    }
}

pub(crate) fn install(display: &gdk::Display, filename: &'static str, default: &str) -> bool {
    STYLES.with_borrow_mut(|styles| {
        let style = styles.entry(filename).or_insert_with(|| {
            let path = config_directory().join(filename);
            let user = user_provider(&path);
            let custom = user.is_some();
            let provider = user.unwrap_or_else(|| {
                let provider = gtk::CssProvider::new();
                provider.load_from_data(default);
                provider
            });
            Style {
                provider,
                custom,
                displays: Vec::new(),
            }
        });
        style.displays.retain(|display| display.upgrade().is_some());
        if style
            .displays
            .iter()
            .any(|reference| reference.upgrade().as_ref() == Some(display))
        {
            return style.custom;
        }
        gtk::style_context_add_provider_for_display(
            display,
            &style.provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        style.displays.push(display.downgrade());
        style.custom
    })
}

pub(crate) fn accent_color(settings: &gio::Settings) -> &'static str {
    match settings.string("accent-color").as_str() {
        "teal" => "#2190a4",
        "green" => "#3a944a",
        "yellow" => "#c88800",
        "orange" => "#ed5b00",
        "red" => "#e62d42",
        "pink" => "#d56199",
        "purple" => "#9141ac",
        "slate" => "#6f8396",
        _ => "#3584e4",
    }
}

pub(crate) fn install_accent(display: &gdk::Display) {
    thread_local! {
        static ACCENTS: RefCell<Vec<(glib::WeakRef<gdk::Display>, gio::Settings)>> =
            const { RefCell::new(Vec::new()) };
    }

    ACCENTS.with_borrow_mut(|accents| {
        accents.retain(|(display, _)| {
            display
                .upgrade()
                .is_some_and(|display| !display.is_closed())
        });
        if accents
            .iter()
            .any(|(reference, _)| reference.upgrade().as_ref() == Some(display))
        {
            return;
        }
        let Some(schema) = gio::SettingsSchemaSource::default()
            .and_then(|source| source.lookup("org.gnome.desktop.interface", true))
            .filter(|schema| schema.has_key("accent-color"))
        else {
            return;
        };
        let settings = gio::Settings::new_full(&schema, gio::SettingsBackend::NONE, None);
        let provider = gtk::CssProvider::new();
        let update = |settings: &gio::Settings, provider: &gtk::CssProvider| {
            let color = accent_color(settings);
            provider.load_from_data(&format!("@define-color palobar_accent {color};"));
        };
        update(&settings, &provider);
        gtk::style_context_add_provider_for_display(
            display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
        );
        settings.connect_changed(Some("accent-color"), move |settings, _| {
            update(settings, &provider);
        });
        accents.push((display.downgrade(), settings));
    });
}
