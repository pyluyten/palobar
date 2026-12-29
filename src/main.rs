mod animation;
mod autostart;
mod background;
mod bar;
mod calendar;
mod clipboard;
mod compositor;
mod config;
mod dock;
mod history;
mod input_region;
mod keyboard_layout;
mod launcher;
mod lockscreen;
mod monitoring;
mod notifications;
mod online_accounts;
mod overview;
mod panel_popup;
mod polkit_agent;
mod preferences;
mod quick_settings;
mod run_command;
mod screenshot;
mod search_provider;
mod session_services;
mod shortcut_portal;
mod style;
mod tray;
mod wayland_workspaces;
mod workspace_dialog;
mod workspace_preview;

use gtk::glib::ExitCode;
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use std::collections::HashMap;
use std::os::unix::process::CommandExt;
use std::process::Command;

const HELP: &str = "Usage: palobar <command>

Commands
  start                                             Start the panel and desktop services
  quit                                              Stop the panel and desktop services
  version                                           Print the Palobar version
  help                                              Show this help
  open <prefs|command|global-shortcuts|workspaces>   Open a window
  open launcher MONITOR [QUERY]                     Open the applications launcher
  open workspaces [MONITOR]                         Open workspaces for a specific monitor
  toggle <dock|launcher|quick-settings|calendar|clipboard>
  close <popup|launcher>                            Close the active panel popup or launcher
  window <prev|next>                                Focus a window across workspaces
  action lock [--no-wait]                           Lock the Wayland session
  action logout                                     Log out of the current session
  action power <on|off>                             Turn the session displays on or off
  screenshot                                        Open the screen capture menu
  search QUERY...                                   Test search providers (see search --help)
  get <active-popup|unread-count|bar-state|compositor>
  service global-shortcuts                          Start the Niri shortcut backend";

fn main() -> ExitCode {
    let mut argv = std::env::args_os().skip(1);
    let command = argv.next();
    let args: Vec<_> = argv.collect();
    let mode = command.as_deref().and_then(std::ffi::OsStr::to_str);

    match (mode, args.as_slice()) {
        (Some("open"), [target, monitor, query @ ..])
            if target == "launcher"
                && query.len() <= 1
                && monitor
                    .to_str()
                    .is_some_and(|index| index.parse::<u32>().is_ok()) =>
        {
            let mut launcher_args = vec!["open-launcher".into(), monitor.clone()];
            if let Some(text) = query.first() {
                let mut argument = std::ffi::OsString::from("query=");
                argument.push(text);
                launcher_args.push(argument);
            }
            launcher::run(&launcher_args)
        }
        (Some("close"), [target]) if target == "launcher" => {
            launcher::run(&["close-launcher".into()])
        }
        (Some(preferences::PREVIEW_COMMAND), args) => preferences::run_preview(args),
        (Some("open"), [target, rest @ ..]) if target == "workspaces" => {
            workspace_dialog::run(rest)
        }
        (Some("action"), [target]) if target == "logout" => {
            match compositor::execute(compositor::Action::LogOut) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("[palobar] Could not log out: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        (Some("action"), [target, value]) if target == "power" => {
            let enabled = match value.to_str() {
                Some("on") => true,
                Some("off") => false,
                _ => {
                    eprintln!("Usage: palobar action power <on|off>");
                    return ExitCode::FAILURE;
                }
            };
            match compositor::execute(compositor::Action::SetOutputPower(enabled)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("[palobar] Could not set display power: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        (Some("window"), [direction]) if direction == "prev" || direction == "next" => {
            match compositor::cycle_windows(direction == "next") {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("[palobar] Could not cycle windows: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        (Some("search"), args) => search_provider::run(args),
        (Some("screenshot"), []) => toggle_popup(
            screenshot::ACTION,
            "io.Palobar.Capture",
            style::install_panel,
            screenshot::open_first_monitor,
        ),
        (Some("start"), []) => start_session(),
        (Some("__run"), []) => bar::run(),
        (Some("quit"), []) => panel_popup::control_action("quit"),
        (Some("open"), [target]) if target == "command" => run_command::run(),
        (Some("open"), [target]) if target == "global-shortcuts" => {
            preferences::run_global_shortcuts()
        }
        (Some("open"), [target]) if target == "prefs" => preferences::run(),
        (Some("close"), [target]) if target == "popup" => {
            panel_popup::control_action("close-popups")
        }
        (Some("toggle"), [target]) if target == "dock" => dock::run(),
        (Some("toggle"), [target]) if target == "launcher" => {
            launcher::run(&["toggle-launcher".into()])
        }
        (Some("toggle"), [target]) if target == "quick-settings" => toggle_popup(
            quick_settings::ACTION,
            "io.Palobar.QuickSettings",
            style::install_panel,
            quick_settings::toggle_first_monitor,
        ),
        (Some("toggle"), [target]) if target == "calendar" => toggle_popup(
            calendar::ACTION,
            "io.Palobar.Calendar",
            style::install_panel,
            calendar::toggle_first_monitor,
        ),
        (Some("toggle"), [target]) if target == "clipboard" => toggle_popup(
            clipboard::ACTION,
            "io.Palobar.Clipboard",
            style::install_panel,
            clipboard::toggle_first_monitor,
        ),
        (Some("service"), [target]) if target == "global-shortcuts" => shortcut_portal::run(),
        (Some("action"), [target]) if target == "lock" => lockscreen::run(),
        (Some("action"), [target, flag]) if target == "lock" && flag == "--no-wait" => {
            lockscreen::request_lock()
        }
        (Some("get"), [target]) => match target.to_str() {
            Some("active-popup") => panel_popup::print_state("get-active-popup"),
            Some("unread-count") => panel_popup::print_state("get-unread-count"),
            Some("bar-state") => panel_popup::print_state("get-bar-state"),
            Some("compositor") => match compositor::detected_kind() {
                Some(kind) => {
                    println!("{}", kind.name().to_ascii_lowercase());
                    ExitCode::SUCCESS
                }
                None => {
                    println!("unknown");
                    ExitCode::FAILURE
                }
            },
            _ => invalid_command(),
        },
        (Some("version"), []) => {
            println!("{}", include_str!("../VERSION").trim());
            ExitCode::SUCCESS
        }
        (None, []) if command.is_none() => {
            println!("{HELP}");
            ExitCode::SUCCESS
        }
        (Some("help" | "--help" | "-h"), []) => {
            println!("{HELP}");
            ExitCode::SUCCESS
        }
        _ => invalid_command(),
    }
}

fn invalid_command() -> ExitCode {
    eprintln!("{HELP}");
    ExitCode::FAILURE
}

fn start_session() -> ExitCode {
    let environment_file = glib::home_dir().join(".config/environment.d/envvars.conf");
    if !environment_file.is_file() {
        return bar::run();
    }
    let executable = match std::env::current_exe() {
        Ok(executable) => executable,
        Err(error) => {
            eprintln!("[palobar] Could not locate the session executable: {error}");
            return ExitCode::FAILURE;
        }
    };
    let error = Command::new("/bin/sh")
        .arg("-c")
        .arg("set -a; . \"$1\" || exit $?; set +a; shift; exec \"$@\"")
        .arg("palobar-session")
        .arg(environment_file)
        .arg(executable)
        .arg("__run")
        .exec();
    eprintln!("[palobar] Could not load the session environment: {error}");
    ExitCode::FAILURE
}

fn toggle_popup(
    action: &str,
    application_id: &str,
    install_style: fn(&gdk::Display),
    toggle: fn(&gtk::Application),
) -> glib::ExitCode {
    let panel_id = bar::APP_ID;
    if let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) {
        let path = format!("/{}", panel_id.replace('.', "/"));
        let parameters = (
            action,
            Vec::<glib::Variant>::new(),
            HashMap::<String, glib::Variant>::new(),
        );
        if bus
            .call_sync(
                Some(panel_id),
                &path,
                "org.gtk.Actions",
                "Activate",
                Some(&parameters.to_variant()),
                None,
                gio::DBusCallFlags::NO_AUTO_START,
                1000,
                gio::Cancellable::NONE,
            )
            .is_ok()
        {
            return glib::ExitCode::SUCCESS;
        }
    }
    crate::style::prepare();
    let app = gtk::Application::builder()
        .application_id(application_id)
        .build();
    app.connect_startup(move |_| {
        if let Some(display) = gdk::Display::default() {
            install_style(&display);
        }
    });
    app.connect_activate(toggle);
    app.run_with_args::<&str>(&[])
}
