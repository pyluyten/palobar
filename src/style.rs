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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Theme {
    #[default]
    Adwaita,
    Orchis,
    WhiteSur,
    Caelestia,
    Custom,
}

impl Theme {
    pub(crate) const ALL: [Self; 5] = [
        Self::Adwaita,
        Self::Orchis,
        Self::WhiteSur,
        Self::Caelestia,
        Self::Custom,
    ];

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Adwaita => "adwaita",
            Self::Orchis => "orchis",
            Self::WhiteSur => "whitesur",
            Self::Caelestia => "caelestia",
            Self::Custom => "custom",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Adwaita => "Adwaita",
            Self::Orchis => "Orchis",
            Self::WhiteSur => "WhiteSur",
            Self::Caelestia => "Caelestia",
            Self::Custom => "Custom",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|theme| theme.id() == id)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ThemeSettings {
    pub selected: Theme,
    pub base: Theme,
}

impl ThemeSettings {
    fn from_config(config: &serde_json::Value, legacy_custom: bool) -> Self {
        let appearance = &config["appearance"];
        let selected = appearance["theme"]
            .as_str()
            .and_then(Theme::from_id)
            .unwrap_or_else(|| {
                if appearance["theme"].is_null() && legacy_custom {
                    Theme::Custom
                } else {
                    Theme::Adwaita
                }
            });
        let base = if selected == Theme::Custom {
            appearance["customBaseTheme"]
                .as_str()
                .and_then(Theme::from_id)
                .filter(|theme| *theme != Theme::Custom)
                .unwrap_or_default()
        } else {
            selected
        };
        Self { selected, base }
    }
}

struct StyleSource {
    filename: &'static str,
    adwaita: &'static str,
    orchis: &'static str,
    whitesur: &'static str,
    caelestia: &'static str,
}

macro_rules! style_source {
    ($filename:literal) => {
        StyleSource {
            filename: $filename,
            adwaita: include_str!(concat!("css/", $filename)),
            orchis: include_str!(concat!("css/orchis/", $filename)),
            whitesur: include_str!(concat!("css/whitesur/", $filename)),
            caelestia: include_str!(concat!("css/caelestia/", $filename)),
        }
    };
}

const DEFAULT_STYLES: &[StyleSource] = &[
    style_source!("dock.css"),
    style_source!("lockscreen.css"),
    style_source!("overview.css"),
    style_source!("panel.css"),
    style_source!("preferences.css"),
    style_source!("run_command.css"),
    style_source!("workspace_dialog.css"),
];

fn themed_css(theme: Theme, filename: &str, default: &str) -> String {
    let overlay = DEFAULT_STYLES
        .iter()
        .find(|source| source.filename == filename)
        .map(|source| match theme {
            Theme::Adwaita | Theme::Custom => "",
            Theme::Orchis => source.orchis,
            Theme::WhiteSur => source.whitesur,
            Theme::Caelestia => source.caelestia,
        })
        .unwrap_or_default();
    if overlay.is_empty() {
        default.to_owned()
    } else {
        format!("{default}\n{overlay}")
    }
}

struct Style {
    provider: gtk::CssProvider,
    default: String,
    custom: bool,
    displays: Vec<glib::WeakRef<gdk::Display>>,
}

thread_local! {
    static STYLES: RefCell<HashMap<&'static str, Style>> = RefCell::new(HashMap::new());
    static THEME_SETTINGS: Cell<Option<ThemeSettings>> = const { Cell::new(None) };
    static THEME_MONITOR: RefCell<Option<gio::FileMonitor>> = const { RefCell::new(None) };
    static THEME_RELOAD: Cell<u64> = const { Cell::new(0) };
}

pub(crate) fn config_directory() -> std::path::PathBuf {
    glib::user_config_dir().join("palobar")
}

fn config_file() -> gio::File {
    gio::File::for_path(config_directory().join("config.json"))
}

fn legacy_custom_styles() -> bool {
    DEFAULT_STYLES
        .iter()
        .any(|source| config_directory().join(source.filename).is_file())
}

pub(crate) fn read_theme_settings() -> Result<ThemeSettings, String> {
    let (config, _) =
        crate::config::read_config(&config_file()).map_err(|error| error.to_string())?;
    let legacy_custom = config["appearance"]["theme"].is_null() && legacy_custom_styles();
    Ok(ThemeSettings::from_config(&config, legacy_custom))
}

pub(crate) fn save_theme(theme: Theme) -> Result<ThemeSettings, String> {
    std::fs::create_dir_all(config_directory()).map_err(|error| error.to_string())?;
    let legacy_custom = legacy_custom_styles();
    crate::config::update_config(&config_file(), |config| {
        let previous = ThemeSettings::from_config(config, legacy_custom);
        let appearance = &mut config["appearance"];
        if appearance.is_null() {
            *appearance = serde_json::json!({});
        }
        let appearance = appearance
            .as_object_mut()
            .ok_or("Appearance settings must be an object.")?;
        appearance.insert("theme".into(), theme.id().into());
        let base = if theme == Theme::Custom {
            previous.base
        } else {
            theme
        };
        appearance.insert("customBaseTheme".into(), base.id().into());
        Ok(true)
    })
    .map_err(|error| error.to_string())?;
    read_theme_settings()
}

pub(crate) fn copy_theme_styles(settings: ThemeSettings) -> Result<(usize, usize), String> {
    use std::io::Write;
    let directory = config_directory();
    std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    // On older configurations a CSS file implies Custom. Persist the current selection
    // before exporting templates so copying alone cannot change it on the next launch.
    crate::config::update_config(&config_file(), |config| {
        if !config["appearance"]["theme"].is_null() {
            return Ok(false);
        }
        let appearance = &mut config["appearance"];
        if appearance.is_null() {
            *appearance = serde_json::json!({});
        }
        let appearance = appearance
            .as_object_mut()
            .ok_or("Appearance settings must be an object.")?;
        appearance.insert("theme".into(), settings.selected.id().into());
        appearance.insert("customBaseTheme".into(), settings.base.id().into());
        Ok(true)
    })
    .map_err(|error| error.to_string())?;
    let mut copied = 0;
    for source in DEFAULT_STYLES {
        let css = themed_css(settings.base, source.filename, source.adwaita);
        let path = directory.join(source.filename);
        let mut file = match std::fs::File::create_new(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("{}: {error}", path.display())),
        };
        if let Err(error) = file.write_all(css.as_bytes()) {
            drop(file);
            let _ = std::fs::remove_file(&path);
            return Err(format!("{}: {error}", path.display()));
        }
        copied += 1;
    }
    Ok((copied, DEFAULT_STYLES.len() - copied))
}

// Read once before the GUI starts, then watch only the selection in config.json.
pub(crate) fn prepare() {
    if THEME_SETTINGS.get().is_some() {
        return;
    }
    let settings = read_theme_settings().unwrap_or_else(|error| {
        eprintln!("[css] Could not read theme settings: {error}");
        ThemeSettings::default()
    });
    THEME_SETTINGS.set(Some(settings));
    let directory = config_directory();
    if let Err(error) = std::fs::create_dir_all(&directory) {
        eprintln!("[css] Could not watch theme settings: {error}");
        return;
    }
    let monitor = gio::File::for_path(directory)
        .monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE);
    match monitor {
        Ok(monitor) => {
            monitor.connect_changed(|_, file, other, _| {
                let is_config = |file: &gio::File| {
                    file.basename()
                        .is_some_and(|name| name == Path::new("config.json"))
                };
                if !is_config(file) && !other.is_some_and(is_config) {
                    return;
                }
                let generation = THEME_RELOAD.with(|value| {
                    let next = value.get().wrapping_add(1);
                    value.set(next);
                    next
                });
                glib::spawn_future_local(async move {
                    glib::timeout_future(std::time::Duration::from_millis(100)).await;
                    if THEME_RELOAD.get() != generation {
                        return;
                    }
                    let result = gio::spawn_blocking(read_theme_settings).await;
                    if THEME_RELOAD.get() == generation {
                        if let Ok(Ok(settings)) = result {
                            apply_theme(settings);
                        }
                    }
                });
            });
            THEME_MONITOR.replace(Some(monitor));
        }
        Err(error) => eprintln!("[css] Could not watch theme settings: {error}"),
    }
}

pub(crate) fn install_panel(display: &gdk::Display) {
    install(display, "panel.css", include_str!("css/panel.css"));
}

fn user_provider(path: &Path) -> Option<gtk::CssProvider> {
    match std::fs::metadata(path) {
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => return None,
        Err(error) => {
            eprintln!(
                "[css] {}: {error}. Using the built-in theme style.",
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
        eprintln!(
            "[css] Using the built-in theme style for {}.",
            path.display()
        );
        None
    } else {
        Some(provider)
    }
}

fn theme_provider(
    settings: ThemeSettings,
    filename: &str,
    default: &str,
) -> (gtk::CssProvider, bool) {
    if settings.selected == Theme::Custom {
        if let Some(provider) = user_provider(&config_directory().join(filename)) {
            return (provider, true);
        }
    }
    let provider = gtk::CssProvider::new();
    provider.load_from_data(&themed_css(settings.base, filename, default));
    (provider, false)
}

pub(crate) fn apply_theme(settings: ThemeSettings) {
    if THEME_SETTINGS.replace(Some(settings)) == Some(settings) {
        return;
    }
    STYLES.with_borrow_mut(|styles| {
        for (filename, style) in styles.iter_mut() {
            let (provider, custom) = theme_provider(settings, filename, &style.default);
            style.displays.retain(|reference| {
                let Some(display) = reference.upgrade() else {
                    return false;
                };
                if display.is_closed() {
                    return false;
                }
                gtk::style_context_remove_provider_for_display(&display, &style.provider);
                gtk::style_context_add_provider_for_display(
                    &display,
                    &provider,
                    gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
                );
                true
            });
            style.provider = provider;
            style.custom = custom;
        }
    });
}

pub(crate) fn install(display: &gdk::Display, filename: &'static str, default: &str) -> bool {
    // Most entry points prepare before starting GTK. This also covers late dialogs.
    prepare();
    install_accent(display);
    let settings = THEME_SETTINGS.get().unwrap_or_default();
    STYLES.with_borrow_mut(|styles| {
        let style = styles.entry(filename).or_insert_with(|| {
            let (provider, custom) = theme_provider(settings, filename, default);
            Style {
                provider,
                default: default.to_owned(),
                custom,
                displays: Vec::new(),
            }
        });
        style.displays.retain(|display| display.upgrade().is_some());
        if !style
            .displays
            .iter()
            .any(|reference| reference.upgrade().as_ref() == Some(display))
        {
            gtk::style_context_add_provider_for_display(
                display,
                &style.provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
            style.displays.push(display.downgrade());
        }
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
        static ACCENTS: RefCell<Vec<(glib::WeakRef<gdk::Display>, Option<gio::Settings>)>> =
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
        let settings = gio::SettingsSchemaSource::default()
            .and_then(|source| source.lookup("org.gnome.desktop.interface", true))
            .filter(|schema| schema.has_key("accent-color"))
            .map(|schema| gio::Settings::new_full(&schema, gio::SettingsBackend::NONE, None));
        let provider = gtk::CssProvider::new();
        let update = |color: &str, provider: &gtk::CssProvider| {
            provider.load_from_data(&format!("@define-color palobar_accent {color};"));
        };
        update(
            settings.as_ref().map(accent_color).unwrap_or("#3584e4"),
            &provider,
        );
        gtk::style_context_add_provider_for_display(
            display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
        );
        if let Some(settings) = &settings {
            settings.connect_changed(Some("accent-color"), move |settings, _| {
                update(accent_color(settings), &provider)
            });
        }
        accents.push((display.downgrade(), settings));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn theme_selection_preserves_legacy_css_and_custom_fallback() {
        assert_eq!(
            ThemeSettings::from_config(&json!({}), false),
            ThemeSettings::default()
        );
        assert_eq!(
            ThemeSettings::from_config(&json!({}), true),
            ThemeSettings {
                selected: Theme::Custom,
                base: Theme::Adwaita
            }
        );
        assert_eq!(
            ThemeSettings::from_config(&json!({"appearance": {"theme": "orchis"}}), true),
            ThemeSettings {
                selected: Theme::Orchis,
                base: Theme::Orchis
            }
        );
        assert_eq!(
            ThemeSettings::from_config(
                &json!({"appearance": {"theme": "custom", "customBaseTheme": "caelestia"}}),
                false
            ),
            ThemeSettings {
                selected: Theme::Custom,
                base: Theme::Caelestia
            }
        );
    }

    #[test]
    fn built_in_themes_preserve_base_styles_and_add_overrides() {
        for source in DEFAULT_STYLES {
            assert_eq!(
                themed_css(Theme::Adwaita, source.filename, source.adwaita),
                source.adwaita
            );
            for theme in [Theme::Orchis, Theme::WhiteSur, Theme::Caelestia] {
                let css = themed_css(theme, source.filename, source.adwaita);
                assert!(css.starts_with(source.adwaita));
                assert!(css.len() > source.adwaita.len());
            }
        }
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn built_in_css_parses() {
        gtk::init().expect("GTK display available");
        for source in DEFAULT_STYLES {
            for theme in [
                Theme::Adwaita,
                Theme::Orchis,
                Theme::WhiteSur,
                Theme::Caelestia,
            ] {
                let provider = gtk::CssProvider::new();
                let errors = std::rc::Rc::new(RefCell::new(Vec::new()));
                let collected = errors.clone();
                provider.connect_parsing_error(move |_, section, error| {
                    collected.borrow_mut().push(format!(
                        "{}:{}: {error}",
                        section.start_location().lines() + 1,
                        section.start_location().line_chars() + 1
                    ));
                });
                provider.load_from_data(&themed_css(theme, source.filename, source.adwaita));
                assert!(
                    errors.borrow().is_empty(),
                    "{} {}: {:?}",
                    theme.label(),
                    source.filename,
                    errors.borrow()
                );
            }
        }
    }
}
