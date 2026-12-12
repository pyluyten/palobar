use crate::config::{read_config, update_config};
use gtk::prelude::*;
use gtk::{gio, glib};
use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::path::Path;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "value", rename_all = "camelCase")]
pub(crate) enum Target {
    CosmicSettings,
    Application(String),
    Command(String),
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Entry {
    pub target: Target,
    pub enabled: bool,
}

fn config_file() -> gio::File {
    gio::File::for_path(glib::user_config_dir().join("palobar/config.json"))
}

fn entries(config: &serde_json::Value) -> Result<Vec<Entry>, serde_json::Error> {
    if config["autostart"].is_null() {
        return Ok(Vec::new());
    }
    serde_json::from_value(config["autostart"].clone())
}

pub(crate) fn load() -> Result<Vec<Entry>, String> {
    let (config, _) = read_config(&config_file()).map_err(|error| error.to_string())?;
    entries(&config).map_err(|error| error.to_string())
}

pub(crate) fn save(target: Target, enabled: Option<bool>) -> Result<Vec<Entry>, String> {
    std::fs::create_dir_all(glib::user_config_dir().join("palobar"))
        .map_err(|error| error.to_string())?;
    update_config(&config_file(), |config| {
        let mut entries = entries(config)?;
        entries.retain(|entry| entry.target != target);
        if let Some(enabled) = enabled {
            entries.push(Entry {
                target: target.clone(),
                enabled,
            });
        }
        config["autostart"] = serde_json::to_value(entries)?;
        Ok(true)
    })
    .map_err(|error| error.to_string())?;
    load()
}

fn program_name(program: &OsStr) -> &OsStr {
    let name = Path::new(program).file_name().unwrap_or(program);
    let bytes = name.as_bytes();
    if let Some(wrapped) = bytes
        .strip_prefix(b".")
        .and_then(|bytes| bytes.strip_suffix(b"-wrapped"))
    {
        return OsStr::from_bytes(wrapped);
    }
    name
}

fn processes() -> Vec<Vec<OsString>> {
    let uid = unsafe { libc::geteuid() };
    let Ok(proc) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    proc.flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.parse::<u32>().is_ok())
        })
        .filter(|entry| entry.metadata().is_ok_and(|metadata| metadata.uid() == uid))
        .filter_map(|entry| std::fs::read(entry.path().join("cmdline")).ok())
        .filter(|bytes| !bytes.is_empty())
        .map(|bytes| {
            bytes
                .strip_suffix(&[0])
                .unwrap_or(&bytes)
                .split(|byte| *byte == 0)
                .map(|arg| OsStr::from_bytes(arg).to_owned())
                .collect()
        })
        .collect()
}

fn running_command(processes: &[Vec<OsString>], executable: &OsStr, args: &[OsString]) -> bool {
    processes.iter().any(|argv| {
        argv.windows(args.len() + 1).take(2).any(|candidate| {
            candidate[1..] == *args
                && argv.ends_with(candidate)
                && program_name(&candidate[0]) == program_name(executable)
        })
    })
}

fn start_entries() -> Result<(), String> {
    let entries: Vec<_> = load()?.into_iter().filter(|entry| entry.enabled).collect();
    if entries.is_empty() {
        return Ok(());
    }
    let windows = if entries
        .iter()
        .any(|entry| matches!(entry.target, Target::Application(_)))
    {
        crate::compositor::active()
            .and_then(|backend| backend.windows())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok();
    for entry in entries {
        let processes = processes();
        if let Err(error) = launch(&entry.target, &processes, &windows, bus.as_ref()) {
            eprintln!("[autostart] {:?}: {error}", entry.target);
        }
    }
    Ok(())
}

fn launch(
    target: &Target,
    processes: &[Vec<OsString>],
    windows: &[crate::compositor::Window],
    bus: Option<&gio::DBusConnection>,
) -> Result<(), String> {
    match target {
        Target::Application(id) => {
            let app_id = id.strip_suffix(".desktop").unwrap_or(id);
            if windows
                .iter()
                .any(|window| window.app_id.as_deref() == Some(app_id))
            {
                return Ok(());
            }
            if gio::dbus_is_name(app_id)
                && bus.is_some_and(|bus| {
                    bus.call_sync(
                        Some("org.freedesktop.DBus"),
                        "/org/freedesktop/DBus",
                        "org.freedesktop.DBus",
                        "NameHasOwner",
                        Some(&(app_id,).to_variant()),
                        Some(glib::VariantTy::new("(b)").unwrap()),
                        gio::DBusCallFlags::NO_AUTO_START,
                        750,
                        gio::Cancellable::NONE,
                    )
                    .is_ok_and(|reply| reply.child_get::<bool>(0))
                })
            {
                return Ok(());
            }
            let app = gio::DesktopAppInfo::new(id).ok_or("Application is no longer installed.")?;
            let executable = app.executable();
            if processes.iter().any(|argv| {
                argv.first().is_some_and(|program| {
                    !matches!(
                        program_name(executable.as_os_str()).to_str(),
                        Some("flatpak" | "env" | "sh" | "bash")
                    ) && program_name(program) == program_name(executable.as_os_str())
                })
            }) {
                return Ok(());
            }
            app.launch(&[], gio::AppLaunchContext::NONE)
                .map_err(|error| error.to_string())
        }
        Target::CosmicSettings | Target::Command(_) => {
            let argv = match target {
                Target::Command(command) => {
                    glib::shell_parse_argv(command).map_err(|error| error.to_string())?
                }
                _ => vec![OsString::from("cosmic-settings-daemon")],
            };
            let (program, args) = argv.split_first().ok_or("Command is empty.")?;
            if !running_command(processes, program, args) {
                let args: Vec<_> = argv.iter().map(OsString::as_os_str).collect();
                gio::Subprocess::newv(&args, gio::SubprocessFlags::NONE)
                    .map_err(|error| error.to_string())?;
            }
            Ok(())
        }
    }
}

pub(crate) fn start() {
    glib::spawn_future_local(async {
        match gio::spawn_blocking(start_entries).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => eprintln!("[autostart] {error}"),
            Err(_) => eprintln!("[autostart] Startup worker failed"),
        }
    });
}
