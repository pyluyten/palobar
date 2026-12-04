use super::{append_dependency_warning, desktop_services, label};
use crate::config::{read_config, update_config};
use gtk::prelude::*;
use gtk::{gio, glib};
use serde_json::Value;
use std::cell::Cell;
use std::path::Path;

const BLANK_DELAYS: &[(&str, u32)] = &[
    ("1 minute", 1),
    ("2 minutes", 2),
    ("5 minutes", 5),
    ("10 minutes", 10),
    ("15 minutes", 15),
    ("30 minutes", 30),
    ("1 hour", 60),
];
const SUSPEND_DELAYS: &[(&str, u32)] = &[
    ("15 minutes", 15),
    ("30 minutes", 30),
    ("45 minutes", 45),
    ("1 hour", 60),
    ("2 hours", 120),
];

struct Setting {
    title: &'static str,
    description: Option<&'static str>,
    enabled_key: &'static str,
    minutes_key: &'static str,
    default_enabled: bool,
    default_index: u32,
    delays: &'static [(&'static str, u32)],
}

fn save(path: &Path, status: &gtk::Label, key: &str, value: Value) -> bool {
    let result = (|| {
        if let Some(directory) = path.parent() {
            std::fs::create_dir_all(directory)?;
        }
        update_config(&gio::File::for_path(path), |config| {
            let power = &mut config["power"];
            if power.is_null() {
                *power = serde_json::json!({});
            }
            let power = power
                .as_object_mut()
                .ok_or("Power configuration must be a JSON object")?;
            power.insert(key.to_owned(), value.clone());
            Ok(true)
        })
    })();
    match result {
        Ok(()) => {
            status.set_visible(false);
            true
        }
        Err(error) => {
            status.set_text(&format!("Could not save power settings: {error}"));
            status.set_visible(true);
            false
        }
    }
}

fn group(config: &Value, path: &Path, status: &gtk::Label, setting: Setting) -> gtk::Box {
    let enabled = config[setting.enabled_key]
        .as_bool()
        .unwrap_or(setting.default_enabled);
    let selected = setting
        .delays
        .iter()
        .position(|(_, minutes)| config[setting.minutes_key].as_f64() == Some(f64::from(*minutes)))
        .map_or(setting.default_index, |index| index as u32);

    let group = gtk::Box::new(gtk::Orientation::Vertical, 0);
    group.add_css_class("prefs-group");
    let toggle_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    toggle_row.add_css_class("prefs-row");
    let info = gtk::Box::new(gtk::Orientation::Vertical, 2);
    info.set_hexpand(true);
    info.append(&label(setting.title, "prefs-row-title"));
    if let Some(description) = setting.description {
        info.append(&label(description, "prefs-muted"));
    }
    let toggle = gtk::Switch::builder()
        .active(enabled)
        .valign(gtk::Align::Center)
        .build();
    toggle.update_property(&[gtk::accessible::Property::Label(setting.title)]);
    toggle_row.append(&info);
    toggle_row.append(&toggle);
    group.append(&toggle_row);

    let delay_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    delay_row.add_css_class("prefs-row");
    delay_row.add_css_class("last");
    delay_row.set_sensitive(enabled);
    let delay_label = label("Delay", "prefs-row-title");
    delay_label.set_hexpand(true);
    let names: Vec<_> = setting.delays.iter().map(|(name, _)| *name).collect();
    let dropdown = gtk::DropDown::from_strings(&names);
    dropdown.update_property(&[gtk::accessible::Property::Label(&format!(
        "{} Delay",
        setting.title
    ))]);
    dropdown.set_selected(selected);
    delay_row.append(&delay_label);
    delay_row.append(&dropdown);
    group.append(&delay_row);

    toggle.connect_active_notify({
        let path = path.to_owned();
        let status = status.clone();
        let saved = Cell::new(enabled);
        move |toggle| {
            let active = toggle.is_active();
            if active == saved.get() {
                return;
            }
            if save(&path, &status, setting.enabled_key, active.into()) {
                saved.set(active);
                delay_row.set_sensitive(active);
            } else {
                toggle.set_active(saved.get());
            }
        }
    });
    dropdown.connect_selected_notify({
        let path = path.to_owned();
        let status = status.clone();
        let saved = Cell::new(selected);
        move |dropdown| {
            let selected = dropdown.selected();
            if selected == saved.get() {
                return;
            }
            if let Some(&(_, minutes)) = setting.delays.get(selected as usize) {
                if save(&path, &status, setting.minutes_key, minutes.into()) {
                    saved.set(selected);
                    return;
                }
            }
            dropdown.set_selected(saved.get());
        }
    });
    group
}

pub(crate) const PROFILES: &[(&str, &str)] = &[
    ("performance", "Performance"),
    ("balanced", "Balanced"),
    ("power-saver", "Power Saver"),
];
pub(crate) async fn power_profiles_state(
) -> Result<(Vec<(&'static str, &'static str)>, String), String> {
    use crate::quick_settings::command;
    if glib::find_program_in_path("powerprofilesctl").is_none() {
        return Err(
            "Install powerprofilesctl and enable a compatible power profiles service.".to_owned(),
        );
    }
    let listed = command(&["powerprofilesctl", "list"]).await?;
    let current = command(&["powerprofilesctl", "get"]).await?;
    let profiles: Vec<_> = PROFILES
        .iter()
        .copied()
        .filter(|(id, _)| {
            listed
                .lines()
                .any(|line| line.trim().trim_start_matches('*').trim() == format!("{id}:"))
        })
        .collect();
    if profiles.is_empty() {
        return Err("The power profiles service reported no supported profiles.".to_owned());
    }
    Ok((profiles, current))
}
const POWER_KEYS: &[(&str, &str)] = &[
    ("poweroff", "Power Off"),
    ("suspend", "Suspend"),
    ("hibernate", "Hibernate"),
    ("lock", "Lock Screen"),
    ("ignore", "Do Nothing"),
];

fn choice_row(title: &str, dropdown: &gtk::DropDown) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    for class in ["prefs-group", "prefs-row", "last"] {
        row.add_css_class(class);
    }
    let title_label = label(title, "prefs-row-title");
    title_label.set_hexpand(true);
    row.append(&title_label);
    dropdown.update_property(&[gtk::accessible::Property::Label(title)]);
    row.append(dropdown);
    row
}

fn power_profiles(content: &gtk::Box) {
    use crate::quick_settings::command;

    content.append(&label("Power Mode", "prefs-group-title"));
    let dropdown = gtk::DropDown::new(None::<gtk::StringList>, None::<gtk::Expression>);
    dropdown.set_sensitive(false);
    let row = choice_row("Power Profile", &dropdown);
    content.append(&row);
    let status = label("", "prefs-muted");
    content.append(&status);
    let available = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let busy = std::rc::Rc::new(Cell::new(false));

    row.connect_map({
        let (dropdown, status) = (dropdown.downgrade(), status.downgrade());
        let (busy, available) = (busy.clone(), available.clone());
        move |_| {
            if busy.replace(true) {
                return;
            }
            let (dropdown, status) = (dropdown.clone(), status.clone());
            let (busy, available) = (busy.clone(), available.clone());
            glib::spawn_future_local(async move {
                let result = power_profiles_state().await;
                if let (Some(dropdown), Some(status)) = (dropdown.upgrade(), status.upgrade()) {
                    match result {
                        Ok((profiles, current)) => {
                            let names: Vec<_> = profiles.iter().map(|(_, name)| *name).collect();
                            let selected = profiles
                                .iter()
                                .position(|(id, _)| *id == current)
                                .map_or(gtk::INVALID_LIST_POSITION, |index| index as u32);
                            available.replace(profiles);
                            dropdown.set_model(Some(&gtk::StringList::new(&names)));
                            dropdown.set_selected(selected);
                            dropdown.set_sensitive(true);
                            status.set_text("");
                        }
                        Err(error) => {
                            dropdown.set_sensitive(false);
                            status.set_text(&error);
                        }
                    }
                }
                busy.set(false);
            });
        }
    });

    dropdown.connect_selected_notify(move |dropdown| {
        if busy.get() {
            return;
        }
        let Some((id, _)) = available
            .borrow()
            .get(dropdown.selected() as usize)
            .copied()
        else {
            return;
        };
        busy.set(true);
        dropdown.set_sensitive(false);
        let (dropdown, status) = (dropdown.downgrade(), status.downgrade());
        let (busy, available) = (busy.clone(), available.clone());
        glib::spawn_future_local(async move {
            let result = command(&["powerprofilesctl", "set", id]).await;
            let current = command(&["powerprofilesctl", "get"]).await;
            if let (Some(dropdown), Some(status)) = (dropdown.upgrade(), status.upgrade()) {
                let selected = current.as_ref().ok().and_then(|current| {
                    available.borrow().iter().position(|(id, _)| id == current)
                });
                dropdown.set_selected(
                    selected.map_or(gtk::INVALID_LIST_POSITION, |index| index as u32),
                );
                dropdown.set_sensitive(true);
                match result.and(current) {
                    Ok(_) => status.set_text(""),
                    Err(error) => status.set_text(&error),
                }
            }
            busy.set(false);
        });
    });
}

async fn power_button_status() -> Result<String, glib::Error> {
    const LOGIN: &str = "org.freedesktop.login1";
    const PATH: &str = "/org/freedesktop/login1";
    const MANAGER: &str = "org.freedesktop.login1.Manager";

    let bus = gio::bus_get_future(gio::BusType::System).await?;
    let reply = bus
        .call_future(
            Some(LOGIN),
            PATH,
            MANAGER,
            "ListInhibitors",
            None,
            Some(glib::VariantTy::new("(a(ssssuu))").unwrap()),
            gio::DBusCallFlags::NO_AUTO_START,
            2000,
        )
        .await?;
    let inhibitors: Vec<(String, String, String, String, u32, u32)> = reply.child_get(0);
    let mut handlers: Vec<_> = inhibitors
        .into_iter()
        .filter(|(what, _, _, _, _, _)| what.split(':').any(|key| key == "handle-power-key"))
        .map(|(_, who, _, _, _, pid)| {
            if who.trim().is_empty() {
                format!("PID {pid}")
            } else {
                who
            }
        })
        .collect();
    handlers.sort_unstable();
    handlers.dedup();
    if !handlers.is_empty() {
        return Ok(format!(
            "Power button handling claimed by {}.",
            handlers.join(", ")
        ));
    }

    let reply = bus
        .call_future(
            Some(LOGIN),
            PATH,
            "org.freedesktop.DBus.Properties",
            "Get",
            Some(&(MANAGER, "HandlePowerKey").to_variant()),
            Some(glib::VariantTy::new("(v)").unwrap()),
            gio::DBusCallFlags::NO_AUTO_START,
            2000,
        )
        .await?;
    let value = reply.child_get::<glib::Variant>(0);
    let action = value.str().ok_or_else(|| {
        glib::Error::new(
            gio::IOErrorEnum::InvalidData,
            "Invalid logind power button action",
        )
    })?;
    let title = POWER_KEYS
        .iter()
        .find(|(key, _)| *key == action)
        .map_or(action, |(_, title)| *title);
    Ok(format!("System power button action (logind) · {title}"))
}

fn power_button(content: &gtk::Box) {
    content.append(&label("General", "prefs-group-title"));
    let row = gtk::Box::new(gtk::Orientation::Vertical, 4);
    for class in ["prefs-group", "prefs-row", "last"] {
        row.add_css_class(class);
    }
    row.append(&label("Power Button", "prefs-row-title"));
    row.append(&desktop_services::status(content, || async {
        power_button_status()
            .await
            .unwrap_or_else(|error| format!("Could not check power button handling. {error}"))
    }));
    content.append(&row);
}

pub(super) fn build() -> gtk::ScrolledWindow {
    let path = glib::user_config_dir().join("palobar/config.json");
    let content = gtk::Box::new(gtk::Orientation::Vertical, 14);
    content.add_css_class("prefs-page-body");
    power_profiles(&content);
    power_button(&content);
    content.append(&label("Power Saving", "prefs-group-title"));
    append_dependency_warning(
        &content,
        "swayidle",
        "swayidle was not found in PATH. Automatic screen blanking and suspend require swayidle.",
    );
    let status = label("", "error");
    status.set_visible(false);
    content.append(&status);
    let config = match read_config(&gio::File::for_path(&path)) {
        Ok((config, _)) => config,
        Err(error) => {
            status.set_text(&format!("Could not load power settings: {error}"));
            status.set_visible(true);
            Value::Null
        }
    };
    for setting in [
        Setting {
            title: "Automatic Screen Blank",
            description: Some("Turn off the screen after a period of inactivity"),
            enabled_key: "screenBlankEnabled",
            minutes_key: "screenBlankMinutes",
            default_enabled: true,
            default_index: 3,
            delays: BLANK_DELAYS,
        },
        Setting {
            title: "Automatic Suspend",
            description: None,
            enabled_key: "autoSuspendEnabled",
            minutes_key: "autoSuspendMinutes",
            default_enabled: false,
            default_index: 4,
            delays: SUSPEND_DELAYS,
        },
    ] {
        content.append(&group(&config["power"], &path, &status, setting));
    }
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&content)
        .build()
}
